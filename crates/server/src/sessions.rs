//! Only locally approved frames enter the playback clock. Uploads are inert.
mod follow;
mod timeline;
use super::auth::random;
use anyhow::{Context, Result, ensure};
pub(crate) use follow::FollowLease;
use meowlights_player::FrozenCycle;
use meowlights_studio::{Render, Workspace};
use meowlights_twinkly::{Connection, Controller, Sender};
use serde_json::{Value, json};
use std::{
    cell::OnceCell,
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
pub(crate) use timeline::Timeline;

#[derive(Default)]
pub(crate) struct Counters {
    pub frames: AtomicU64,
    pub skipped: AtomicU64,
    pub sessions: AtomicU64,
    pub failures: AtomicU64,
    pub reauthentications: AtomicU64,
}

pub(crate) struct Deck {
    pub library: Workspace,
    pub follow: Option<meowlights_config::Follow>,
    pub device: Option<Vec<u8>>,
    pub approved: BTreeMap<String, Render>,
    pub instance: String,
    pub sync: Option<Arc<Timeline>>,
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
        controller: Option<&mut Connection<'_>>,
    ) -> Result<()> {
        let render = &deck.approved[&self.revision];
        let map = &deck.library.target.map;
        let cycle = FrozenCycle::new(&render.data, map.leds() * 4, render.fps)?;
        // Preflight may take time or fail without ever sending a frame. Join
        // only at the first-frame sample (or pump entry for simulated output).
        let member = OnceCell::new();
        let epoch = || {
            deck.sync
                .as_deref()
                .map(|timeline| member.get_or_init(|| timeline.join(Instant::now)).epoch)
        };
        let first = || cycle.frame_at(epoch().map_or(Duration::ZERO, |start| start.elapsed()));
        let pump = |sender: Option<&Sender<'_>>| {
            cycle.play_observed(epoch(), &self.stop, |frame, skipped| {
                totals.skipped.fetch_add(skipped, Relaxed);
                if let Some(sender) = sender {
                    sender.send(frame)?;
                } else {
                    std::hint::black_box(frame);
                }
                self.frames.fetch_add(1, Relaxed);
                totals.frames.fetch_add(1, Relaxed);
                Ok(())
            })
        };
        let stream = |controller: &mut Connection<'_>| {
            if deck.follow == Some(meowlights_config::Follow::Rt) {
                controller.follow_rt_sampled(map, first, &self.stop, |s| pump(Some(s)))
            } else if deck.sync.is_some() {
                controller.stream_sampled(map, first, &self.stop, |s| pump(Some(s)))
            } else {
                controller.stream(map, first(), &self.stop, |s| pump(Some(s)))
            }
        };
        if let Some(controller) = controller {
            stream(controller)
        } else if let Some(config) = &deck.device {
            stream(
                &mut Controller::acquire(config, map)?.connect_counted(&totals.reauthentications),
            )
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
    release_uncertain: bool,
    draining: bool,
    closed: bool,
    pub totals: Arc<Counters>,
}
impl Player {
    fn finish(&mut self) {
        if let Some(s) = self.active.take() {
            s.playback.stop.store(true, Relaxed);
            self.failed = match s.worker.join() {
                Ok(Ok(())) => {
                    self.release_uncertain = false;
                    false
                }
                Ok(Err(e)) => {
                    self.release_uncertain |= e.is::<meowlights_twinkly::ReleaseFailed>();
                    eprintln!("playback failed: {e:#}");
                    true
                }
                Err(_) => {
                    self.release_uncertain = true;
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
    // Unlike shutdown, withdrawing an approval must not interrupt a session.
    pub(crate) fn drain(&mut self, draining: bool) {
        self.draining = draining;
        if let Some(follower) = &self.following {
            follower.drain(draining);
        }
    }
    pub(crate) fn seal_group(players: &mut [std::sync::MutexGuard<'_, Player>]) -> bool {
        for p in players.iter_mut() {
            if p.active.as_ref().is_some_and(|s| s.worker.is_finished()) {
                p.finish();
            }
            if p.active.is_some() || p.release_uncertain {
                return false;
            }
        }
        follow::seal_idle(players.iter().filter_map(|p| p.following.as_ref()))
    }
    // Called under the same mutex as start. Old snapshots cannot start again.
    pub(crate) fn retire_if_idle(&mut self, owner: &mut Option<FollowLease>) -> Result<bool> {
        if self.active.as_ref().is_some_and(|s| s.worker.is_finished()) {
            self.finish();
        }
        if self.active.is_some()
            || self.release_uncertain
            || self.following.as_ref().is_some_and(|f| !f.retire_if_idle())
        {
            return Ok(false);
        }
        self.closed = true;
        if let Some(follower) = self.following.take() {
            match follower.close() {
                Ok(held) => *owner = held,
                Err(e) => {
                    self.failed = true;
                    self.release_uncertain = true;
                    return Err(e);
                }
            }
        }
        Ok(true)
    }
    pub fn close(&mut self) -> Result<()> {
        self.closed = true;
        if let Some(follower) = self.following.take()
            && let Err(e) = follower.close()
        {
            eprintln!("controller follower failed: {e:#}");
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
                && !self.draining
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
    fn failed_preflight_allows_reconfiguration_but_failed_release_does_not() {
        for uncertain in [false, true] {
            let mut player = Player {
                active: Some(Session {
                    grant: String::new(),
                    playback: Arc::default(),
                    worker: thread::spawn(move || {
                        let e = anyhow::anyhow!("controller unreachable");
                        Err(if uncertain {
                            e.context(meowlights_twinkly::ReleaseFailed)
                        } else {
                            e
                        })
                    }),
                }),
                following: None,
                totals: Arc::default(),
                ..Default::default()
            };
            player.finish();
            assert_eq!(player.status()["state"], "failed");
            assert_eq!(player.retire_if_idle(&mut None).unwrap(), !uncertain);
        }
    }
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
