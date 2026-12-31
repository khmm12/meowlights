//! Only locally approved sources enter the playback clock. Uploads are inert.
mod audition;
mod buffer;
mod follow;
mod timeline;
use super::auth::random;
use anyhow::{Context, Result, ensure};
pub(crate) use follow::FollowLease;
use meowlights_player::{play_clock, slot_at};
use meowlights_studio::{Prepared, Target};
use meowlights_twinkly::{
    Connection, Controller, RtOwnership, Sender,
    bridge::{Bridge, Command},
};
use serde_json::{Value, json};
use std::{
    cell::{OnceCell, RefCell},
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
pub(crate) use timeline::Timeline;
use tokio::sync::{Mutex, oneshot};

#[derive(Default)]
pub(crate) struct Counters {
    pub frames: AtomicU64,
    pub skipped: AtomicU64,
    pub sessions: AtomicU64,
    pub failures: AtomicU64,
    pub reauthentications: AtomicU64,
    pub fill: AtomicU64,
    pub underruns: AtomicU64,
    pub render_ns: AtomicU64,
    pub render_errors: AtomicU64,
}

/// Control and LED count do not require a renderable surface. Never substitute
/// demo coordinates for a live controller that did not supply a layout.
pub(crate) enum OutputTarget {
    BridgeOnly(usize),
    Mapped { target: Target, geometry: Vec<u8> },
}
impl OutputTarget {
    pub fn leds(&self) -> usize {
        match self {
            Self::BridgeOnly(n) => *n,
            Self::Mapped { target, .. } => target.map.leds(),
        }
    }
    pub fn renderable(&self) -> Result<&Target> {
        match self {
            Self::BridgeOnly(_) => {
                anyhow::bail!("bridge only: capture a layout before assigning playback")
            }
            Self::Mapped { target, .. } => Ok(target),
        }
    }
    pub fn geometry(&self) -> Option<&[u8]> {
        match self {
            Self::BridgeOnly(_) => None,
            Self::Mapped { geometry, .. } => Some(geometry),
        }
    }
    pub fn info(&self) -> Value {
        match self {
            Self::BridgeOnly(n) => json!({"leds":n,"surface":"unmapped","simulated":false}),
            Self::Mapped { target, .. } => target.info.clone(),
        }
    }
}

pub(crate) struct Deck {
    pub target: OutputTarget,
    pub follow: Option<meowlights_config::Follow>,
    pub device: Option<Vec<u8>>,
    pub approved: BTreeMap<String, Prepared>,
    pub instance: String,
    pub sync: Option<Arc<Timeline>>,
}
#[derive(Default)]
struct Playback {
    id: String,
    revision: String,
    stop: AtomicBool,
    frames: AtomicU64,
    audition: audition::Mailbox,
}
fn random_seed() -> Result<u32> {
    getrandom::u32().map_err(|_| anyhow::anyhow!("OS randomness unavailable"))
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
        json!({"ok":true,"state":state,"session":self.id,"revision":self.revision,"frames":frames,"effects_busy":self.audition.busy()})
    }
    fn play(
        &self,
        deck: &Deck,
        totals: &Counters,
        controller: Option<&mut Connection<'_>>,
        bridge: &Arc<Bridge>,
    ) -> Result<()> {
        let program = &deck.approved[&self.revision];
        let map = &deck.target.renderable()?.map;
        let candidate = random_seed()?;
        // Reserve before priming, but do not start a sync epoch before preflight.
        let shared = deck.sync.as_ref().map(|t| t.reserve_seed(candidate));
        let seed = shared.as_deref().copied().unwrap_or(candidate);
        buffer::with_buffer(program, map, totals, seed, |mut frames| {
            // Prepare the local start before acquiring RT. A late join can
            // seek outside the buffer, but only after a successful preflight.
            frames.prime(0, &self.stop)?;
            let member = OnceCell::new();
            let epoch = || {
                deck.sync
                    .as_deref()
                    .map(|timeline| member.get_or_init(|| timeline.join(Instant::now)).epoch)
            };
            // These callbacks run consecutively on this thread. Release the
            // bootstrap borrow before the UDP pump takes over the same reader.
            let frames = RefCell::new(frames);
            let initial = OnceCell::new();
            let first = || -> Result<&[u8]> {
                let slot = slot_at(
                    epoch().map_or(Duration::ZERO, |start| start.elapsed()),
                    program.fps,
                );
                let frame = frames.borrow_mut().prime(slot, &self.stop)?.to_vec();
                Ok(initial.get_or_init(|| frame))
            };
            let pump = |sender: Option<&Sender<'_>>| {
                let mut frames = frames.borrow_mut();
                let start = epoch();
                if sender.is_none()
                    && let Some(start) = start
                {
                    frames.prime(slot_at(start.elapsed(), program.fps), &self.stop)?;
                }
                let mut overlay = self.audition.receiver();
                play_clock(program.fps, start, &self.stop, |slot, skipped| {
                    let frame = overlay.sample(slot, frames.sample(slot)?);
                    totals.skipped.fetch_add(skipped, Relaxed);
                    if let Some(sender) = sender {
                        sender.send(frame)?;
                    } else {
                        std::hint::black_box(frame);
                    }
                    overlay.sent();
                    self.frames.fetch_add(1, Relaxed);
                    totals.frames.fetch_add(1, Relaxed);
                    Ok(())
                })
            };
            let stream = |controller: &mut Connection<'_>| {
                controller.attach(bridge.clone());
                let ownership = if deck.follow == Some(meowlights_config::Follow::Rt) {
                    RtOwnership::External
                } else {
                    RtOwnership::Takeover
                };
                controller.try_stream_sampled(map, first, &self.stop, |s| pump(Some(s)), ownership)
            };
            if let Some(controller) = controller {
                stream(controller)
            } else if let Some(config) = &deck.device {
                stream(
                    &mut Controller::acquire(config, map)?
                        .connect_counted(&totals.reauthentications),
                )
            } else {
                pump(None)
            }
        })
    }
}
struct Session {
    grant: String,
    playback: Arc<Playback>,
    worker: JoinHandle<Result<()>>,
}
#[derive(Default)]
pub(crate) struct Player {
    bridge: Arc<Bridge>,
    manual: Option<Arc<Mutex<Controller>>>,
    xled_attached: bool,
    private_until: Option<Instant>,
    active: Option<Session>,
    following: Option<follow::Follower>,
    failed: bool,
    release_uncertain: bool,
    draining: bool,
    closed: bool,
    pub totals: Arc<Counters>,
}
impl Player {
    pub fn holds_controller(&self) -> bool {
        self.following.is_some() || self.manual.is_some()
    }

    pub fn adopt(&mut self, owner: FollowLease) {
        self.private_until = owner.private_until;
        self.manual = Some(Arc::new(Mutex::new(owner.controller)));
    }

    fn reap_manual(&mut self) {
        if self.active.as_ref().is_some_and(|s| s.worker.is_finished()) {
            self.finish();
        }
    }

    pub fn disable_bridge(&mut self) {
        self.xled_attached = false;
        self.release_unused();
    }

    fn release_unused(&mut self) {
        self.reap_manual();
        if self.active.is_some() {
            return;
        }
        if self
            .private_until
            .is_some_and(|until| Instant::now() >= until)
        {
            self.private_until = None;
        }
        if !self.xled_attached && self.private_until.is_none() {
            self.manual = None;
        }
    }

    pub fn enable_bridge(&mut self, deck: &Deck) -> Result<()> {
        self.ensure_owner(deck)?;
        self.xled_attached = true;
        Ok(())
    }

    // A coordinator polling without an XLED endpoint shares the same controller.
    // Release idle manual ownership after polling stops, never during a stream.
    pub fn touch_light(&mut self, deck: &Deck) -> Result<()> {
        // A retiring session still needs its existing control path for OFF.
        // Never acquire a new controller or prolong a lease on its behalf.
        if self.draining {
            ensure!(
                !self.closed && (self.holds_controller() || self.active.is_some()),
                "output is retiring"
            );
            return Ok(());
        }
        self.ensure_owner(deck)?;
        self.private_until = Some(Instant::now() + Duration::from_secs(60));
        Ok(())
    }

    fn ensure_owner(&mut self, deck: &Deck) -> Result<()> {
        ensure!(!self.closed, "closed player");
        self.reap_manual();
        if !self.holds_controller() && self.active.is_none() {
            self.adopt(
                Controller::acquire_count(
                    deck.device.as_deref().context("missing pin")?,
                    deck.target.leds(),
                )?
                .into(),
            );
        }
        Ok(())
    }

    // Only an unsubmitted command may be retried during an owner handoff.
    pub(crate) fn submit(
        &mut self,
        command: Command,
        deadline: Instant,
        begin: impl FnOnce() -> bool + Send + 'static,
        tx: oneshot::Sender<Result<Value>>,
    ) -> Option<Command> {
        self.reap_manual();
        if self.active.is_none()
            && !self.closed
            && let Some(owner) = &self.manual
        {
            let Ok(mut controller) = owner.clone().try_lock_owned() else {
                return Some(command);
            };
            let totals = self.totals.clone();
            tokio::task::spawn_blocking(move || {
                if !tx.is_closed() && Instant::now() < deadline && begin() {
                    let result = controller
                        .connect_counted(&totals.reauthentications)
                        .execute(command);
                    drop(controller);
                    let _ = tx.send(result);
                }
            });
            None
        } else {
            self.bridge.submit(
                command,
                deadline,
                tx,
                move |tx| !tx.is_closed() && begin(),
                |tx, result| {
                    let _ = tx.send(result);
                },
            )
        }
    }

    fn finish(&mut self) {
        if let Some(s) = self.active.take() {
            s.playback.stop.store(true, Relaxed);
            self.failed = match s.worker.join() {
                Ok(Ok(())) => {
                    self.release_uncertain = false;
                    false
                }
                Ok(Err(e))
                    if matches!(e.downcast_ref(), Some(meowlights_twinkly::Yield::Cancelled))
                        && !e.is::<meowlights_twinkly::ReleaseFailed>() =>
                {
                    self.release_uncertain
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
        if self.private_until.is_some() {
            self.release_unused();
        }
        if let Some(p) = self.current() {
            p.audition.monitor(state);
        }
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
    pub(crate) fn draining(&self) -> bool {
        self.draining
    }
    pub(crate) fn drain(&mut self, draining: bool) {
        self.draining = draining;
        if let Some(follower) = &self.following {
            follower.drain(draining);
        }
    }
    pub(crate) fn seal_group(players: &mut [std::sync::MutexGuard<'_, Player>]) -> bool {
        for p in players.iter_mut() {
            p.reap_manual();
            if p.active.is_some()
                || p.release_uncertain
                || p.manual
                    .as_ref()
                    .is_some_and(|owner| Arc::strong_count(owner) != 1)
            {
                return false;
            }
        }
        follow::seal_idle(players.iter().filter_map(|p| p.following.as_ref()))
    }
    // Called under the same mutex as start. Old snapshots cannot start again.
    pub(crate) fn retire_if_idle(&mut self, owner: &mut Option<FollowLease>) -> Result<bool> {
        self.reap_manual();
        if self.active.is_some()
            || self.release_uncertain
            || self
                .manual
                .as_ref()
                .is_some_and(|owner| Arc::strong_count(owner) != 1)
            || self.following.as_ref().is_some_and(|f| !f.retire_if_idle())
        {
            return Ok(false);
        }
        self.closed = true;
        if let Some(manual) = self.manual.take() {
            *owner = Some(
                Arc::try_unwrap(manual)
                    .map_err(|_| anyhow::anyhow!("controller busy"))?
                    .into_inner()
                    .into(),
            );
        }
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
        if let Some(held) = owner {
            // Same-UID handoff must survive reconciliation without an XLED listener.
            held.private_until = self.private_until.take();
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
        self.reap_manual();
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
            let bridge = self.bridge.clone();
            let manual = self.manual.clone();
            thread::Builder::new()
                .name("meowlights-playback".into())
                .spawn(move || {
                    if let Some(owner) = manual {
                        let mut owner = owner.blocking_lock();
                        let mut connection = owner.connect_counted(&totals.reauthentications);
                        playback.play(&deck, &totals, Some(&mut connection), &bridge)
                    } else {
                        playback.play(&deck, &totals, None, &bridge)
                    }
                })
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
    fn stopping_during_bootstrap_is_not_a_playback_failure() {
        let mut player = Player {
            active: Some(Session {
                grant: String::new(),
                playback: Arc::default(),
                worker: thread::spawn(|| Err(meowlights_twinkly::Yield::Cancelled.into())),
            }),
            following: None,
            totals: Arc::default(),
            bridge: Arc::default(),
            manual: None,
            ..Default::default()
        };
        player.finish();
        assert_eq!(player.status()["state"], "idle");
        assert_eq!(player.totals.failures.load(Relaxed), 0);
    }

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
                bridge: Arc::default(),
                manual: None,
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
            bridge: Arc::default(),
            manual: None,
            ..Default::default()
        };
        assert!(player.close().is_err());
        assert_eq!(player.status()["state"], "failed");
        assert!(player.close().is_err());
    }
}
