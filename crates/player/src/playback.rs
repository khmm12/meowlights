use super::{Cycle, Snapshot, mix};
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
    mut send: impl FnMut(&[u8], u64) -> Result<()>,
) -> Result<()> {
    ensure!(
        (1..=60).contains(&fps)
            && stride > 0
            && !data.is_empty()
            && data.len().is_multiple_of(stride),
        "invalid frozen cycle"
    );
    let fps = u64::from(fps);
    let start = Instant::now();
    let mut slot = 0;
    while !stop.load(Relaxed) {
        let now = start.elapsed();
        let due = deadline(slot, fps);
        if now < due {
            thread::sleep((due - now).min(Duration::from_millis(20)));
            continue;
        }
        let skipped = at(now, fps).saturating_sub(slot);
        slot += skipped;
        let pos = (slot % (data.len() / stride) as u64) as usize * stride;
        send(&data[pos..pos + stride], skipped)?;
        slot += 1;
    }
    Ok(())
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
