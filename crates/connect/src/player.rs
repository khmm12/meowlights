//! Only locally approved frames enter the playback clock. Uploads are inert.
mod follow;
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
#[derive(Default)]
struct Playback {
    id: String,
    revision: String,
    stop: AtomicBool,
    frames: AtomicU64,
}
impl Playback {
    fn new(revision: String) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            id: random()?,
            revision,
            ..Default::default()
        }))
    }
    fn status(&self) -> Value {
        let frames = self.frames.load(Relaxed);
        let state = if self.stop.load(Relaxed) {
            "stopping"
        } else if frames == 0 {
            "starting"
        } else {
            "playing"
        };
        json!({"ok":true,"state":state,"session":self.id,"revision":self.revision,"frames":frames})
    }
    fn play(
        &self,
        deck: &Deck,
        totals: &Counters,
        controller: Option<&mut meowlights_twinkly::Connection<'_>>,
    ) -> Result<()> {
        let render = &deck.approved[&self.revision];
        let map = &deck.library.target.map;
        let stride = map.leds() * 4;
        let pump = |sender: Option<&meowlights_twinkly::Sender<'_>>| {
            play_frozen_observed(
                &render.data,
                stride,
                render.fps,
                &self.stop,
                |frame, skipped| {
                    totals.skipped.fetch_add(skipped, Relaxed);
                    if let Some(sender) = sender {
                        sender.send(frame)?;
                    } else {
                        std::hint::black_box(frame);
                    }
                    self.frames.fetch_add(1, Relaxed);
                    totals.frames.fetch_add(1, Relaxed);
                    Ok(())
                },
            )
        };
        if let Some(controller) = controller {
            controller.stream(map, &render.data[..stride], &self.stop, |s| pump(Some(s)))
        } else if let Some(config) = &deck.device {
            meowlights_twinkly::stream(config, map, &render.data[..stride], &self.stop, |s| {
                pump(Some(s))
            })
        } else {
            pump(None)
        }
    }
}
struct Session {
    grant: String,
    playback: Arc<Playback>,
    worker: JoinHandle<Result<()>>,
}
#[derive(Default)]
pub(crate) struct Player {
    active: Option<Session>,
    following: Option<follow::Follower>,
    failed: bool,
    closed: bool,
    pub totals: Arc<Counters>,
}
impl Player {
    fn finish(&mut self) {
        if let Some(s) = self.active.take() {
            s.playback.stop.store(true, Relaxed);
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
        if self.closed
            && let Some(follower) = &self.following
        {
            follower.shutdown();
        }
        if let Some(s) = &self.active
            && (self.closed || !super::auth::active(state, &s.grant))
        {
            s.playback.stop.store(true, Relaxed);
        }
    }
    pub fn close(&mut self) -> Result<()> {
        self.closed = true;
        if let Some(follower) = self.following.take()
            && let Err(e) = follower.close()
        {
            eprintln!("playlist follower failed: {e:#}");
            self.failed = true;
        }
        self.finish();
        ensure!(
            !self.failed,
            "last playback failed; verify controller state"
        );
        Ok(())
    }
    pub fn status(&mut self) -> Value {
        if let Some(follower) = &self.following {
            return follower.status();
        }
        if self.active.as_ref().is_some_and(|s| s.worker.is_finished()) {
            self.finish();
        }
        let mut status = if let Some(s) = &self.active {
            s.playback.status()
        } else {
            json!({"ok":true,"state":if self.failed{"failed"}else{"idle"}})
        };
        status["following"] = json!(false);
        status
    }
    pub fn stop(&mut self, id: &str) -> Result<Value> {
        if let Some(follower) = &self.following {
            return follower.stop(id);
        }
        ensure!(
            self.active.as_ref().is_some_and(|s| s.playback.id == id),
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
            !self.closed
                && self.active.is_none()
                && self.following.is_none()
                && deck.instance == instance,
            "busy or stale player"
        );
        ensure!(deck.approved.contains_key(&revision), "not approved");
        let playback = Playback::new(revision)?;
        let worker = {
            let playback = playback.clone();
            let totals = self.totals.clone();
            thread::Builder::new()
                .name("meowlights-playback".into())
                .spawn(move || playback.play(&deck, &totals, None))
                .context("start worker")?
        };
        self.totals.sessions.fetch_add(1, Relaxed);
        let started = json!({"ok":true,"session":playback.id,"revision":playback.revision,"state":"starting"});
        self.active = Some(Session {
            grant,
            playback,
            worker,
        });
        Ok(started)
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
                playback: Arc::default(),
                worker: thread::spawn(|| anyhow::bail!("restore failed")),
            }),
            following: None,
            totals: Arc::default(),
            ..Default::default()
        };
        assert!(player.close().is_err());
        assert_eq!(player.status()["state"], "failed");
        assert!(player.close().is_err());
    }
}
