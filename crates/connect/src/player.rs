//! Only locally approved frames enter the playback clock. Uploads are inert.
use super::auth::random;
use anyhow::{Context, Result, ensure};
use meowlights_player::play_frozen_observed;
use meowlights_studio::{Render, Workspace};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
};

#[derive(Default)]
pub(crate) struct Counters {
    pub frames: AtomicU64,
    pub skipped: AtomicU64,
    pub sessions: AtomicU64,
    pub failures: AtomicU64,
}

pub(crate) struct Deck {
    pub library: Workspace,
    pub device: Option<Vec<u8>>,
    pub approved: BTreeMap<String, Render>,
    pub instance: String,
}
struct Session {
    grant: String,
    id: String,
    revision: String,
    stop: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
    worker: JoinHandle<Result<()>>,
}
#[derive(Default)]
pub(crate) struct Player {
    active: Option<Session>,
    failed: bool,
    closed: bool,
    pub totals: Arc<Counters>,
}
impl Player {
    fn finish(&mut self) {
        if let Some(s) = self.active.take() {
            s.stop.store(true, Relaxed);
            self.failed = match s.worker.join() {
                Ok(Ok(())) => false,
                Ok(Err(e)) => {
                    eprintln!("playback failed: {e:#}");
                    true
                }
                Err(_) => {
                    eprintln!("playback worker panicked");
                    true
                }
            };
            if self.failed {
                self.totals.failures.fetch_add(1, Relaxed);
            }
        }
    }
    pub fn monitor(&mut self, state: &std::path::Path, shutdown: bool) {
        self.closed |= shutdown;
        if let Some(s) = &self.active
            && (self.closed || !super::auth::active(state, &s.grant))
        {
            s.stop.store(true, Relaxed);
        }
    }
    pub fn close(&mut self) -> Result<()> {
        self.closed = true;
        self.finish();
        ensure!(
            !self.failed,
            "last playback failed; verify controller state"
        );
        Ok(())
    }
    pub fn status(&mut self) -> Value {
        if self.active.as_ref().is_some_and(|s| s.worker.is_finished()) {
            self.finish();
        }
        if let Some(s) = &self.active {
            let frames = s.frames.load(Relaxed);
            let state = if s.stop.load(Relaxed) {
                "stopping"
            } else if frames == 0 {
                "starting"
            } else {
                "playing"
            };
            json!({"ok":true,"state":state,"session":s.id,"revision":s.revision,"frames":frames})
        } else {
            json!({"ok":true,"state":if self.failed{"failed"}else{"idle"}})
        }
    }
    pub fn stop(&mut self, id: &str) -> Result<Value> {
        ensure!(
            self.active.as_ref().is_some_and(|s| s.id == id),
            "stale session"
        );
        self.finish();
        ensure!(!self.failed, "could not confirm release");
        Ok(self.status())
    }
    pub fn start(
        &mut self,
        deck: Arc<Deck>,
        revision: String,
        instance: &str,
        grant: String,
    ) -> Result<Value> {
        self.status();
        ensure!(
            !self.closed && self.active.is_none() && deck.instance == instance,
            "busy or stale player"
        );
        ensure!(deck.approved.contains_key(&revision), "not approved");
        let frames = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let id = random()?;
        let worker = {
            let frames = frames.clone();
            let totals = self.totals.clone();
            let stop = stop.clone();
            let revision = revision.clone();
            thread::Builder::new()
                .name("meowlights-playback".into())
                .spawn(move || {
                    let render = &deck.approved[&revision];
                    let map = &deck.library.target.map;
                    let stride = map.leds() * 4;
                    let pump = |sender: Option<&meowlights_twinkly::Sender<'_>>| {
                        play_frozen_observed(
                            &render.data,
                            stride,
                            render.fps,
                            &stop,
                            |frame, skipped| {
                                totals.skipped.fetch_add(skipped, Relaxed);
                                if let Some(sender) = sender {
                                    sender.send(frame)?;
                                } else {
                                    std::hint::black_box(frame);
                                }
                                frames.fetch_add(1, Relaxed);
                                totals.frames.fetch_add(1, Relaxed);
                                Ok(())
                            },
                        )
                    };
                    if let Some(config) = &deck.device {
                        meowlights_twinkly::stream(
                            config,
                            map,
                            &render.data[..stride],
                            &stop,
                            |s| pump(Some(s)),
                        )
                    } else {
                        pump(None)
                    }
                })
                .context("start worker")?
        };
        self.totals.sessions.fetch_add(1, Relaxed);
        self.active = Some(Session {
            grant,
            id: id.clone(),
            revision: revision.clone(),
            stop,
            frames,
            worker,
        });
        Ok(json!({"ok":true,"session":id,"revision":revision,"state":"starting"}))
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_reports_failed_release_even_after_reaping() {
        let mut player = Player {
            active: Some(Session {
                grant: String::new(),
                id: String::new(),
                revision: String::new(),
                stop: Arc::default(),
                frames: Arc::default(),
                worker: thread::spawn(|| anyhow::bail!("restore failed")),
            }),
            totals: Arc::default(),
            ..Default::default()
        };
        assert!(player.close().is_err());
        assert_eq!(player.status()["state"], "failed");
        assert!(player.close().is_err());
    }
}
