//! One long-lived controller owner. The server sees only a short-lived snapshot
//! lock; polling, preflight, the playback clock and release run outside it.
use super::{Counters, Deck, Playback, Player};
use anyhow::{Context, Result, ensure};
use meowlights_config::Follow;
use meowlights_twinkly::{Controller, MonitorLost, ReleaseFailed, SessionExpired, Yield};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::Ordering::{Relaxed, Release},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Default)]
enum Gate {
    #[default]
    Idle,
    // Start once per observed RT interval unless the running monitor times out.
    Rt {
        latched: bool,
    },
    Off(Instant),
    Renewing(Instant),
    Rising {
        since: Instant,
        playlist: Option<Instant>,
    },
}
impl Gate {
    fn interrupt(&mut self, expired: bool) {
        // A second client can invalidate our token while turning the lights on.
        // Keep only the last confirmed OFF, never a partial stability interval.
        *self = match *self {
            Self::Rt { latched } => Self::Rt { latched },
            Self::Off(last) if expired => Self::Renewing(last),
            _ => Self::Idle,
        };
    }

    fn observe(&mut self, mode: &str, now: Instant) -> bool {
        if let Self::Rt { latched } = self {
            let start = mode == "rt" && !*latched;
            *latched = mode == "rt";
            return start;
        }
        if mode == "off" {
            *self = Self::Off(now);
            return false;
        }
        // Consume by default, including before a potentially failed preflight.
        let (since, playlist) = match std::mem::take(self) {
            Self::Idle | Self::Rt { .. } => return false,
            Self::Off(_) => (now, None),
            Self::Renewing(last) => {
                if mode != "playlist" || now.duration_since(last) > Duration::from_secs(2) {
                    return false;
                }
                (now, None)
            }
            Self::Rising { since, playlist } => (since, playlist),
        };
        if mode == "rt" || now.duration_since(since) > Duration::from_secs(15) {
            return false;
        }
        // Automation can briefly restore a color before selecting the playlist.
        let playlist = (mode == "playlist").then_some(playlist.unwrap_or(now));
        if playlist.is_some_and(|start| now.duration_since(start) >= Duration::from_secs(3)) {
            return true;
        }
        *self = Self::Rising { since, playlist };
        false
    }
}

#[derive(Default)]
struct State {
    closed: bool,
    draining: bool,
    mode: Option<String>,
    active: Option<Arc<Playback>>,
    // Playback.stop also gets set by the monitor itself. Only an explicit
    // stop must suppress recovery if it races the end of the grace period.
    stop_requested: bool,
    release_error: Option<anyhow::Error>,
}
impl State {
    fn status(&self) -> Value {
        let mut status = match &self.active {
            Some(p) => p.status(),
            None if self.release_error.is_some() => json!({"ok":true,"state":"failed"}),
            None => json!({"ok":true,"state":"idle"}),
        };
        status["following"] = json!(true);
        if status["state"] == "playing" {
            status["controller_mode"] = json!("rt");
        } else if let Some(mode) = &self.mode {
            status["controller_mode"] = json!(mode);
        }
        status
    }
    fn stop(&mut self, id: &str) -> Result<Value> {
        let active = self
            .active
            .as_ref()
            .filter(|p| p.id == id)
            .context("stale session")?;
        self.stop_requested = true;
        active.stop.store(true, Release);
        Ok(self.status())
    }
}

// Replacing a score is not a new external RT selection. Transfer the
// consumed interval with the controller, never with the output name.
pub(crate) struct FollowLease {
    pub controller: Controller,
    pub(super) private_until: Option<Instant>,
    rt_latched: bool,
}
impl From<Controller> for FollowLease {
    fn from(controller: Controller) -> Self {
        Self {
            controller,
            private_until: None,
            rt_latched: false,
        }
    }
}

pub(super) struct Follower {
    state: Arc<Mutex<State>>,
    worker: JoinHandle<Result<Option<FollowLease>>>,
}
impl Player {
    pub(crate) fn follow(
        &mut self,
        deck: Arc<Deck>,
        revision: String,
        mut lease: FollowLease,
    ) -> Result<()> {
        ensure!(
            !self.closed && self.active.is_none() && self.following.is_none(),
            "busy or closed player"
        );
        ensure!(
            deck.approved.len() == 1 && deck.approved.contains_key(&revision),
            "expected one approved show"
        );
        self.private_until = lease.private_until.take();
        let state = Arc::new(Mutex::new(State::default()));
        let worker = {
            let state = state.clone();
            let totals = self.totals.clone();
            let bridge = self.bridge.clone();
            thread::Builder::new()
                .name("meowlights-follow".into())
                .spawn(move || {
                    watch(&mut lease, &deck, &revision, &totals, &state, &bridge)?;
                    Ok(Some(lease))
                })
                .context("start controller follower")?
        };
        self.following = Some(Follower { state, worker });
        Ok(())
    }
}
/// Called with all player mutexes held. Seal the entire group at the same
/// boundary used by the workers to publish their next session, or none of it.
pub(super) fn seal_idle<'a>(followers: impl Iterator<Item = &'a Follower>) -> bool {
    let mut states: Vec<_> = followers.map(|f| f.state.lock().unwrap()).collect();
    if states
        .iter()
        .any(|s| s.active.is_some() || s.release_error.is_some())
    {
        return false;
    }
    for state in &mut states {
        state.closed = true;
    }
    true
}
impl Follower {
    pub(super) fn drain(&self, draining: bool) {
        self.state.lock().unwrap().draining = draining;
    }
    pub(super) fn status(&self) -> Value {
        let state = self.state.lock().unwrap();
        if !state.closed && self.worker.is_finished() {
            return json!({"ok":true,"state":"failed","following":false});
        }
        state.status()
    }
    pub(super) fn playback(&self) -> Option<Arc<Playback>> {
        let state = self.state.lock().unwrap();
        if state.closed || self.worker.is_finished() {
            return None;
        }
        state.active.clone()
    }
    pub(super) fn stop(&self, id: &str) -> Result<Value> {
        self.state.lock().unwrap().stop(id)
    }
    // Linearize retirement with the worker publishing an automatic session.
    pub(super) fn retire_if_idle(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.active.is_some() || state.release_error.is_some() {
            return false;
        }
        state.closed = true;
        self.worker.thread().unpark();
        true
    }
    pub(super) fn shutdown(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        if let Some(p) = &state.active {
            p.stop.store(true, Release);
        }
        self.worker.thread().unpark();
    }
    pub(super) fn close(self) -> Result<Option<FollowLease>> {
        self.shutdown();
        self.worker
            .join()
            .map_err(|_| anyhow::anyhow!("follower panicked"))?
    }
}

fn watch(
    lease: &mut FollowLease,
    deck: &Deck,
    revision: &str,
    totals: &Counters,
    state: &Mutex<State>,
    bridge: &Arc<super::Bridge>,
) -> Result<()> {
    let mut connection = lease.controller.connect_counted(&totals.reauthentications);
    connection.attach(bridge.clone());
    let mut observed = false;
    let mut gate = match deck.follow.context("missing follow policy")? {
        Follow::Playlist => Gate::Idle,
        Follow::Rt => Gate::Rt {
            latched: lease.rt_latched,
        },
    };
    let mut serving = Some(bridge.serving());
    let mut offline = false;
    while !state.lock().unwrap().closed {
        if state.lock().unwrap().draining {
            gate.interrupt(false);
            // Serve reads and explicit OFF (including read-back) but never
            // sample another start edge while the old output is retiring.
            connection.wait(Duration::from_millis(500));
            continue;
        }
        let mode = match connection.mode() {
            Ok(m) => m,
            Err(e) => {
                let expired = e.is::<SessionExpired>();
                // A single invalidated token after a good idle poll is normal.
                // Still surface a failed renewal or an interrupted rising edge.
                let rotation = observed && expired && !matches!(gate, Gate::Rising { .. });
                observed = false;
                gate.interrupt(expired);
                state.lock().unwrap().mode = None;
                if rotation {
                    thread::park_timeout(Duration::from_millis(500));
                    continue;
                }
                if !offline {
                    eprintln!("waiting for controller: {e:#}");
                }
                offline = true;
                thread::park_timeout(Duration::from_secs(1));
                continue;
            }
        };
        offline = false;
        let playback = {
            let mut s = state.lock().unwrap();
            if s.closed {
                break;
            }
            if s.draining {
                continue;
            }
            if !gate.observe(&mode, Instant::now()) {
                observed = true;
                s.mode = Some(mode);
                drop(s);
                connection.wait(Duration::from_millis(500));
                continue;
            }
            // Preflight can invalidate the session before the next idle poll.
            observed = false;
            let playback = Playback::new(revision.to_owned())?;
            s.mode = None;
            s.active = Some(playback.clone());
            playback
        };
        drop(serving.take());
        totals.sessions.fetch_add(1, Relaxed);
        let result = playback.play(deck, totals, Some(&mut connection), bridge);
        serving = Some(bridge.serving());
        if let Err(e) = &result
            && !e.is::<Yield>()
        {
            totals.failures.fetch_add(1, Relaxed);
            eprintln!("automatic playback failed: {e:#}");
        }
        let mut s = state.lock().unwrap();
        s.active = None;
        let stopped = std::mem::take(&mut s.stop_requested);
        if !stopped
            && !s.closed
            && result.as_ref().is_err_and(|e| e.is::<MonitorLost>())
            && let Gate::Rt { latched } = &mut gate
        {
            // No blind replay: observe RT again, then run all pin/map checks.
            *latched = false;
        }
        // A later poll can confirm the mode, not the playlist selection. Only
        // a verified release or a new, running session supersedes that error.
        if result.is_ok() || playback.frames.load(Relaxed) > 0 {
            s.release_error = None;
        }
        s.mode = match result {
            Ok(()) if deck.follow == Some(Follow::Rt) => None,
            Ok(()) => Some("playlist".to_owned()),
            Err(e) => match e.downcast::<Yield>() {
                Ok(Yield::Override(mode)) => {
                    gate.observe(&mode, Instant::now());
                    Some(mode)
                }
                Ok(Yield::Cancelled) => None,
                Err(e) => {
                    if e.is::<ReleaseFailed>() {
                        s.release_error = Some(e);
                    }
                    None
                }
            },
        };
    }
    lease.rt_latched = matches!(gate, Gate::Rt { latched: true });
    // Other errors (including failed preflight) were logged and counted but
    // are not evidence of an unresolved release. Keep the lease transferable.
    state
        .lock()
        .unwrap()
        .release_error
        .take()
        .map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_is_nonblocking_and_scoped_to_the_published_session() {
        let playback = Playback::new("approved".into()).unwrap();
        let mut state = State {
            active: Some(playback.clone()),
            ..Default::default()
        };
        assert_eq!(state.status()["state"], "starting");
        playback.frames.store(42, Relaxed);
        let status = state.status();
        assert_eq!(status["controller_mode"], "rt");
        assert_eq!(status["revision"], "approved");
        assert_eq!(status["frames"], 42);
        assert!(state.stop("stale").is_err());
        assert!(!playback.stop.load(Relaxed));
        assert_eq!(state.stop(&playback.id).unwrap()["state"], "stopping");
        assert!(playback.stop.load(Relaxed));
        assert!(!state.closed);
        state.active = None;
        assert!(state.stop(&playback.id).is_err());
        assert_eq!(
            state.status(),
            json!({"ok":true, "state":"idle", "following":true})
        );
    }

    #[test]
    fn shutdown_cancels_playback_and_joins_the_owner() {
        let playback = Playback::new("approved".into()).unwrap();
        let state = Arc::new(Mutex::new(State {
            active: Some(playback.clone()),
            ..Default::default()
        }));
        let worker = thread::spawn(move || {
            while !playback.stop.load(Relaxed) {
                thread::park_timeout(Duration::from_secs(1));
            }
            Ok(None)
        });
        let mut player = Player {
            following: Some(Follower {
                state: state.clone(),
                worker,
            }),
            active: None,
            totals: Arc::default(),
            bridge: Arc::default(),
            manual: None,
            ..Default::default()
        };
        player.monitor(std::path::Path::new(""), true);
        assert!(state.lock().unwrap().closed);
        player.close().unwrap();
        assert!(player.following.is_none());
        player.close().unwrap();
    }

    fn triggers(samples: &[(u64, &str)]) -> Vec<u64> {
        let mut gate = Gate::default();
        let epoch = Instant::now();
        samples
            .iter()
            .filter_map(|&(secs, mode)| {
                gate.observe(mode, epoch + Duration::from_secs(secs))
                    .then_some(secs)
            })
            .collect()
    }

    #[test]
    fn external_rt_latches_until_a_confirmed_exit() {
        let mut gate = Gate::Rt { latched: false };
        let now = Instant::now();
        assert!(gate.observe("rt", now));
        for expired in [true, false] {
            gate.interrupt(expired);
            assert!(!gate.observe("rt", now));
        }
        for mode in ["off", "playlist", "movie", "color", "effect"] {
            assert!(!gate.observe(mode, now));
            assert!(gate.observe("rt", now));
            assert!(!gate.observe("rt", now));
        }
    }

    #[test]
    fn boot_playlist_and_manual_rt_never_arm() {
        assert!(
            triggers(&[
                (0, "playlist"),
                (4, "playlist"),
                (5, "off"),
                (6, "rt"),
                (7, "playlist"),
                (11, "playlist")
            ])
            .is_empty()
        );
    }

    #[test]
    fn needs_a_stable_edge_each_time() {
        assert_eq!(
            triggers(&[
                (0, "off"),
                (12, "off"),
                (24, "color"),
                (25, "playlist"),
                (27, "playlist"),
                (28, "color"),
                (29, "playlist"),
                (32, "playlist"),
                (35, "playlist"),
                (40, "off"),
                (41, "playlist"),
                (44, "playlist")
            ]),
            [32, 44]
        );
    }

    #[test]
    fn grace_starts_at_first_non_off_not_first_playlist() {
        assert_eq!(
            triggers(&[
                (0, "off"),
                (1, "color"),
                (14, "playlist"),
                (17, "playlist"),
                (18, "off"),
                (19, "color"),
                (31, "playlist"),
                (34, "playlist")
            ]),
            [34]
        );
    }

    #[test]
    fn renewal_needs_a_recent_off_and_a_full_new_stability_interval() {
        let mut gate = Gate::default();
        let now = Instant::now();
        assert!(!gate.observe("off", now));
        gate.interrupt(true);
        let resumed = now + Duration::from_secs(2);
        assert!(!gate.observe("playlist", resumed));
        assert!(!gate.observe("playlist", resumed + Duration::from_millis(2999)));
        assert!(gate.observe("playlist", resumed + Duration::from_secs(3)));
        assert!(!gate.observe("playlist", resumed + Duration::from_secs(6)));
    }

    #[test]
    fn renewal_cannot_bridge_a_long_gap_or_another_mode() {
        let now = Instant::now();
        for (ms, mode) in [(2001, "playlist"), (500, "movie"), (500, "rt")] {
            let mut gate = Gate::default();
            assert!(!gate.observe("off", now));
            gate.interrupt(true);
            let resumed = now + Duration::from_millis(ms);
            assert!(!gate.observe(mode, resumed));
            assert!(!gate.observe("playlist", resumed + Duration::from_secs(1)));
            assert!(!gate.observe("playlist", resumed + Duration::from_secs(4)));
        }
    }

    #[test]
    fn expiry_during_stabilization_discards_the_edge() {
        let mut gate = Gate::default();
        let now = Instant::now();
        assert!(!gate.observe("off", now));
        assert!(!gate.observe("playlist", now));
        gate.interrupt(true);
        assert!(!gate.observe("playlist", now + Duration::from_secs(3)));
        assert!(!gate.observe("playlist", now + Duration::from_secs(6)));
    }
}
