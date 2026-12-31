//! One temporary cut list on an already running session. Neither the controller
//! nor the base program changes owners. Preparation runs on the HTTP worker.
use super::{Playback, Player};
use crate::{Output, auth};
use anyhow::{Context, Result, ensure};
use meowlights_player::Cycle;
use meowlights_protocol::PlayEffects;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc, Mutex, Weak,
        atomic::{
            AtomicBool,
            Ordering::{Acquire, Release},
        },
        mpsc,
    },
    time::{Duration, Instant},
};

// The lease covers preparation, publication and playback. Dropping it on any
// error frees the slot; cancelling the overlay never stops the underlying show.
struct Lease {
    grant: String,
    uid: Option<String>,
    cancelled: AtomicBool,
}
impl Lease {
    fn authorized(&self, state: &Path) -> bool {
        match &self.uid {
            Some(uid) => auth::light_access(state, &self.grant, uid),
            None => auth::active(state, &self.grant),
        }
    }
}
struct Clip {
    lease: Arc<Lease>,
    cycle: Cycle,
    started: Option<mpsc::SyncSender<()>>,
}
#[derive(Default)]
struct Slot {
    closed: bool,
    lease: Weak<Lease>,
    pending: Option<Clip>,
}
#[derive(Default)]
pub(super) struct Mailbox {
    slot: Mutex<Slot>,
    ready: AtomicBool,
}
impl Mailbox {
    fn reserve(&self, grant: String, uid: Option<String>) -> Result<Arc<Lease>> {
        let mut slot = self.slot.lock().unwrap();
        ensure!(
            !slot.closed && slot.lease.upgrade().is_none(),
            "effect list busy or closed"
        );
        let lease = Arc::new(Lease {
            grant,
            uid,
            cancelled: AtomicBool::new(false),
        });
        slot.lease = Arc::downgrade(&lease);
        Ok(lease)
    }
    pub(super) fn busy(&self) -> bool {
        self.slot.lock().unwrap().lease.strong_count() != 0
    }
    pub(super) fn monitor(&self, state: &Path) {
        let lease = self.slot.lock().unwrap().lease.upgrade();
        if let Some(lease) = lease
            && !lease.authorized(state)
        {
            lease.cancelled.store(true, Release);
        }
    }
    fn publish(&self, clip: Clip) -> Result<()> {
        let mut slot = self.slot.lock().unwrap();
        ensure!(!slot.closed, "frame pump exited");
        slot.pending = Some(clip);
        self.ready.store(true, Release);
        Ok(())
    }
    pub(super) fn receiver(&self) -> Receiver<'_> {
        Receiver {
            mailbox: self,
            playing: None,
        }
    }
}

pub(super) struct Receiver<'a> {
    mailbox: &'a Mailbox,
    playing: Option<(u64, Clip)>,
}
impl Drop for Receiver<'_> {
    fn drop(&mut self) {
        let mut slot = self.mailbox.slot.lock().unwrap();
        slot.closed = true;
        slot.pending = None;
        if let Some(lease) = slot.lease.upgrade() {
            lease.cancelled.store(true, Release);
        }
    }
}
impl Receiver<'_> {
    // Confirm only after a successful send, never merely on queue insertion.
    pub(super) fn sent(&mut self) {
        if let Some((_, clip)) = &mut self.playing
            && let Some(tx) = clip.started.take()
        {
            let _ = tx.try_send(());
        }
    }
    pub(super) fn sample<'a>(&'a mut self, slot: u64, base: &'a [u8]) -> &'a [u8] {
        // Never block the frame clock. A contended handoff simply starts later.
        if self.mailbox.ready.load(Acquire)
            && let Ok(mut queue) = self.mailbox.slot.try_lock()
        {
            self.playing = queue.pending.take().map(|clip| (slot, clip));
            self.mailbox.ready.store(false, Release);
        }
        if self.playing.as_ref().is_some_and(|(start, clip)| {
            clip.lease.cancelled.load(Acquire) || slot - start >= clip.cycle.frames() as u64
        }) {
            self.playing = None;
        }
        self.playing
            .as_ref()
            .map_or(base, |(start, clip)| clip.cycle.frame(slot - start))
    }
}

#[test]
fn no_success_until_a_frame_was_sent() -> Result<()> {
    use meowlights_core::Layout;
    use meowlights_player::Snapshot;

    let map = Layout::parse(include_bytes!("../../../../examples/spruce.json"))?;
    let show = Snapshot::from_local_assets(
        br#"{"scenes":[{"file":"light.lua","seconds":1}]}"#,
        &[(
            "light.lua".into(),
            b"return function() return 55,0,0,0 end".to_vec(),
        )]
        .into(),
    )?;
    for stage in 0..=2 {
        let mailbox = Mailbox::default();
        let mut pump = mailbox.receiver();
        let (tx, rx) = mpsc::sync_channel(1);
        let lease = mailbox.reserve("test".into(), None)?;
        mailbox.publish(Clip {
            lease,
            cycle: show.compile(&map, 4)?,
            started: Some(tx),
        })?;
        if stage >= 1 {
            assert_eq!(pump.sample(100, &[])[1], 55);
        }
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty));
        if stage == 2 {
            pump.sent();
            rx.try_recv()?;
            assert_eq!(pump.sample(104, &[42]), &[42]);
        }
        drop(pump);
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        assert!(mailbox.reserve("late".into(), None).is_err());
    }
    Ok(())
}

impl Player {
    pub(super) fn current(&self) -> Option<Arc<Playback>> {
        if let Some(follower) = &self.following {
            return follower.playback();
        }
        self.active
            .as_ref()
            .filter(|s| !s.worker.is_finished())
            .map(|s| s.playback.clone())
    }
    fn playing(&self, session: &str) -> Result<Arc<Playback>> {
        ensure!(!self.closed && !self.draining, "output is retiring");
        self.current()
            .filter(|p| p.id == session && !p.stop.load(Acquire) && p.frames.load(Acquire) > 0)
            .context("not playing or stale session")
    }
}

impl Output {
    pub(crate) fn play_effects(
        &self,
        mut request: PlayEffects,
        grant: String,
        uid: Option<String>,
        state: &Path,
        shutdown: &AtomicBool,
    ) -> Result<Value> {
        ensure!(
            !shutdown.load(Acquire) && self.deck.instance == request.instance,
            "stale instance"
        );
        ensure!(
            (1..=16).contains(&request.effects.len()),
            "expected 1..16 effects"
        );
        let mut cues = Vec::with_capacity(request.effects.len());
        let mut seconds = 0;
        for cue in &mut request.effects {
            ensure!((1..=120).contains(&cue.seconds), "invalid length");
            seconds += cue.seconds;
            ensure!(seconds <= 120, "effect list exceeds two minutes");
            let seed = match cue.seed {
                Some(n) => n,
                None => super::random_seed()?,
            };
            cue.seed = Some(seed);
            cues.push((cue.effect.as_str(), cue.seconds, seed));
        }
        let playback = self.player.lock().unwrap().playing(&request.session)?;
        let lease = playback.audition.reserve(grant, uid)?;
        let program = &self.deck.approved[&playback.revision];
        let map = &self.deck.target.renderable()?.map;
        let bytes = u64::from(seconds) * u64::from(program.fps) * map.leds() as u64 * 4;
        ensure!(bytes <= 24 << 20, "effect list exceeds 24 MiB");
        // Validate and render the entire list before changing a single frame.
        // No player, monitor or device lock is held during effect execution.
        let deadline = Instant::now() + Duration::from_secs(8);
        let snapshot = program.snapshot.audition(&cues)?;
        let cycle = snapshot.render(map, program.fps, || {
            playback.stop.load(Acquire)
                || lease.cancelled.load(Acquire)
                || shutdown.load(Acquire)
                || Instant::now() >= deadline
        })?;
        let player = self.player.lock().unwrap();
        ensure!(
            !shutdown.load(Acquire)
                && !lease.cancelled.load(Acquire)
                && Arc::ptr_eq(&playback, &player.playing(&request.session)?),
            "session ended"
        );
        let (tx, rx) = mpsc::sync_channel(1);
        ensure!(lease.authorized(state), "cue grant revoked or out of scope");
        playback.audition.publish(Clip {
            lease: lease.clone(),
            cycle,
            started: Some(tx),
        })?;
        drop(player);
        if rx.recv_timeout(Duration::from_secs(3)).is_err() {
            lease.cancelled.store(true, Release);
            anyhow::bail!("first frame not confirmed");
        }
        Ok(
            json!({"ok":true, "session":request.session, "seconds":seconds, "effects":request.effects}),
        )
    }
}
