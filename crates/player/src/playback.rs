use super::{Cycle, Snapshot, transition::mix};
use anyhow::{Result, ensure};
use meowlights_core::Layout;
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Default, Debug)]
pub struct Stats {
    pub sent: u64,
    pub skipped: u64,
    pub max_gap_us: u128,
    pub reloads: u64,
}
fn deadline(slot: u64, fps: u64) -> Duration {
    Duration::new(
        slot / fps,
        ((slot % fps) * 1_000_000_000).div_ceil(fps) as u32,
    )
}
fn at(t: Duration, fps: u64) -> u64 {
    t.as_secs() * fps + u64::from(t.subsec_nanos()) * fps / 1_000_000_000
}

/// Loop a frozen, operator-approved cycle without polling the filesystem.
pub fn play_frozen(
    data: &[u8],
    stride: usize,
    fps: u32,
    stop: &AtomicBool,
    mut send: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    play_frozen_observed(data, stride, fps, stop, |frame, _| send(frame))
}

/// The second callback argument is the number of skipped slots before this frame.
pub fn play_frozen_observed(
    data: &[u8],
    stride: usize,
    fps: u32,
    stop: &AtomicBool,
    send: impl FnMut(&[u8], u64) -> Result<()>,
) -> Result<()> {
    FrozenCycle::new(data, stride, fps)?.play_observed(None, stop, send)
}

/// Validated, seekable view of an approved cycle's wire frames.
pub struct FrozenCycle<'a> {
    data: &'a [u8],
    stride: usize,
    fps: u64,
}
impl<'a> FrozenCycle<'a> {
    pub fn new(data: &'a [u8], stride: usize, fps: u32) -> Result<Self> {
        ensure!(
            (1..=60).contains(&fps)
                && stride > 0
                && !data.is_empty()
                && data.len().is_multiple_of(stride),
            "invalid frozen cycle"
        );
        Ok(Self {
            data,
            stride,
            fps: u64::from(fps),
        })
    }

    fn frame(&self, slot: u64) -> &'a [u8] {
        let pos = (slot % (self.data.len() / self.stride) as u64) as usize * self.stride;
        &self.data[pos..pos + self.stride]
    }

    /// Sample the wire frame at this phase of a monotonic timeline.
    pub fn frame_at(&self, elapsed: Duration) -> &'a [u8] {
        self.frame(at(elapsed, self.fps))
    }

    /// With a shared epoch, begin at the current phase without charging prior
    /// slots as skips. Without one, begin on a new local clock at slot zero.
    pub fn play_observed(
        &self,
        epoch: Option<Instant>,
        stop: &AtomicBool,
        mut send: impl FnMut(&[u8], u64) -> Result<()>,
    ) -> Result<()> {
        play_clock(self.fps as u32, epoch, stop, |slot, skipped| {
            send(self.frame(slot), skipped)
        })
    }
}

/// The HTTP bootstrap and UDP pump use the same integer timebase.
pub fn slot_at(elapsed: Duration, fps: u32) -> u64 {
    at(elapsed, u64::from(fps))
}

/// Drive a frame source by absolute slot, dropping missed deadlines rather
/// than sending a burst. Joining a running group isn't a missed deadline.
pub fn play_clock(
    fps: u32,
    epoch: Option<Instant>,
    stop: &AtomicBool,
    mut send: impl FnMut(u64, u64) -> Result<()>,
) -> Result<()> {
    ensure!((1..=60).contains(&fps), "invalid playback fps");
    let mut next = epoch.is_none().then_some(0);
    let start = epoch.unwrap_or_else(Instant::now);
    while !stop.load(Relaxed) {
        match poll_slot(&mut next, start.elapsed(), u64::from(fps)) {
            Ok((slot, skipped)) => send(slot, skipped)?,
            Err(wait) => thread::sleep(wait.min(Duration::from_millis(20))),
        }
    }
    Ok(())
}

// A fresh join has no expected slot until its first frame. Once sending,
// advance from the absolute epoch, not the previous send or sleep time.
fn poll_slot(next: &mut Option<u64>, now: Duration, fps: u64) -> Result<(u64, u64), Duration> {
    let (slot, skipped) = match *next {
        Some(expected) => {
            let due = deadline(expected, fps);
            if now < due {
                return Err(due - now);
            }
            let skipped = at(now, fps).saturating_sub(expected);
            (expected + skipped, skipped)
        }
        None => (at(now, fps), 0),
    };
    *next = Some(slot + 1);
    Ok((slot, skipped))
}

/// The producer must reclaim the previous allocation before staging another.
/// No shader invocation, file reads, HTTP or cycle deallocation in the pump.
pub fn play(
    path: &Path,
    map: &Layout,
    initial: Cycle,
    stop: &AtomicBool,
    limit: Option<Duration>,
    mut send: impl FnMut(&[u8]) -> Result<()>,
) -> Result<Stats> {
    let fps = u64::from(initial.fps);
    let mut id = initial.id;
    ensure!(initial.stride == map.leds() * 4, "cycle size mismatch");
    let (publish, ready) = mpsc::sync_channel(1);
    let (retire, retired) = mpsc::sync_channel::<Cycle>(1);
    let done = AtomicBool::new(false);
    let cancelled = || done.load(Relaxed) || stop.load(Relaxed);
    thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let mut error = None;
            while !cancelled() {
                thread::park_timeout(Duration::from_millis(400));
                if cancelled() {
                    break;
                }
                let update = (|| -> Result<Option<Cycle>> {
                    let source = Snapshot::load(path)?;
                    if source.id == id {
                        return Ok(None);
                    }
                    let cycle = source.render(map, fps as u32, cancelled)?;
                    ensure!(
                        Snapshot::load(path)?.id == source.id,
                        "inputs changed during render"
                    );
                    Ok(Some(cycle))
                })();
                match update {
                    Ok(Some(c)) => {
                        id = c.id;
                        if publish.send(c).is_err() {
                            break;
                        }
                        loop {
                            match retired.recv_timeout(Duration::from_millis(100)) {
                                Ok(previous) => {
                                    drop(previous);
                                    break;
                                }
                                Err(mpsc::RecvTimeoutError::Timeout) if !cancelled() => continue,
                                _ => return,
                            }
                        }
                        error = None;
                    }
                    Ok(None) => error = None,
                    Err(e) => {
                        let msg = format!("{e:#}");
                        if !cancelled() && error.as_ref() != Some(&msg) {
                            eprintln!("reload rejected: {msg}");
                            error = Some(msg);
                        }
                    }
                }
            }
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Stats> {
            let mut current = initial;
            let mut previous = None;
            let mut buffer = vec![0; current.stride];
            let mut stats = Stats::default();
            let mut slot = 0;
            let mut origin = 0;
            let mut last = None;
            let start = Instant::now();
            while !cancelled() {
                let due = deadline(slot, fps);
                let now = start.elapsed();
                if limit.is_some_and(|end| now >= end) {
                    break;
                }
                if now < due {
                    thread::sleep((due - now).min(Duration::from_millis(20)));
                    continue;
                }
                let actual = at(now, fps).max(slot);
                stats.skipped += actual - slot;
                slot = actual;
                if previous.is_none()
                    && let Ok(new) = ready.try_recv()
                {
                    previous = Some((std::mem::replace(&mut current, new), origin));
                    origin = slot;
                    stats.reloads += 1;
                }
                let age = slot - origin;
                let frame = current.frame(age);
                if let Some((old, offset)) = &previous
                    && age * 2 < fps
                {
                    buffer.copy_from_slice(frame);
                    mix(
                        &mut buffer,
                        old.frame(slot - offset),
                        age as f64 * 2. / fps as f64,
                    );
                    send(&buffer)?;
                } else {
                    if let Some((old, _)) = previous.take() {
                        ensure!(retire.try_send(old).is_ok(), "reload worker stopped");
                    }
                    send(frame)?;
                }
                let sent = start.elapsed();
                if let Some(before) = last {
                    stats.max_gap_us = stats
                        .max_gap_us
                        .max(sent.saturating_sub(before).as_micros());
                }
                last = Some(sent);
                stats.sent += 1;
                slot += 1;
            }
            Ok(stats)
        }));
        done.store(true, Relaxed);
        worker.thread().unpark();
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("reload worker failed"))?;
        result.map_err(|_| anyhow::anyhow!("frame pump panicked"))?
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panicking_sink_stops_worker() {
        let map = Layout::parse(include_bytes!("../../../examples/spruce.json")).unwrap();
        let c = Cycle {
            data: vec![0; map.leds() * 4],
            stride: map.leds() * 4,
            fps: 30,
            id: [0; 32],
        };
        let err = play(
            Path::new("unused"),
            &map,
            c,
            &AtomicBool::new(false),
            None,
            |_| panic!("sink"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("panicked"));
    }
    #[test]
    fn synchronized_frames_wrap_and_only_count_skips_after_start() {
        let cycle = FrozenCycle::new(&[10, 11, 20, 21, 30, 31, 40, 41], 2, 4).unwrap();
        let mut next = None;
        let ms = Duration::from_millis;

        // The member sampled its HTTP frame late in the cycle. Starting the UDP
        // pump at a later slot must not report the startup delay as missed frames.
        assert_eq!(cycle.frame_at(ms(800)), &[40, 41]);
        assert_eq!(cycle.frame_at(ms(1000)), &[10, 11]);
        assert_eq!(poll_slot(&mut next, ms(1310), 4), Ok((5, 0)));
        assert_eq!(cycle.frame_at(ms(1310)), &[20, 21]);
        assert_eq!(poll_slot(&mut next, ms(1490), 4), Err(ms(10)));
        assert_eq!(poll_slot(&mut next, ms(1500), 4), Ok((6, 0)));
        assert_eq!(poll_slot(&mut next, ms(2280), 4), Ok((9, 2)));
        assert_eq!(cycle.frame_at(ms(2280)), &[20, 21]);
    }

    #[test]
    fn no_drift_or_early_slots() {
        for fps in 1..=60 {
            for k in [1, 2, 3, 100, 86400 * fps + 7] {
                let d = deadline(k, fps);
                assert_eq!(at(d, fps), k);
                assert_eq!(at(d - Duration::from_nanos(1), fps), k - 1);
            }
        }
    }
}
