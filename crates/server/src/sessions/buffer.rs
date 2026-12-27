//! A session owns all frame storage. Only the producer touches effect VMs;
//! only the sender touches the clock and controller. Boxes circulate through
//! two single-producer/single-consumer queues, never a shared frame lock.
use super::Counters;
use anyhow::{Context, Result, ensure};
use meowlights_core::Layout;
use meowlights_studio::Prepared;
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    thread::{self, Thread},
    time::{Duration, Instant},
};

type Pixels = Box<[u8]>;
struct Frame {
    slot: u64,
    pixels: Pixels,
}

struct Writer {
    free: Consumer<Pixels>,
    ready: Producer<Frame>,
}

pub(super) struct Reader<'a> {
    ready: Consumer<Frame>,
    free: Producer<Pixels>,
    last: Option<Frame>,
    requested: &'a AtomicU64,
    fps: u32,
    worker: &'a Thread,
    totals: &'a Counters,
}

pub(super) fn with_buffer(
    program: &Prepared,
    map: &Layout,
    totals: &Counters,
    run: impl FnOnce(Reader<'_>) -> Result<()>,
) -> Result<()> {
    let capacity = program.prefetch_frames;
    let (publish, ready) = RingBuffer::new(capacity);
    let (mut free, recycle) = RingBuffer::new(capacity + 1);
    // One extra frame belongs to the reader for underruns.
    for _ in 0..=capacity {
        free.push(vec![0; map.leds() * 4].into_boxed_slice())
            .unwrap();
    }
    let writer = Writer {
        free: recycle,
        ready: publish,
    };
    let requested = AtomicU64::new(0);
    thread::scope(|scope| {
        let worker = thread::Builder::new()
            .name("meowlights-render".into())
            .spawn_scoped(scope, || writer.produce(program, map, totals, &requested))?;
        let reader = Reader {
            ready,
            free,
            last: None,
            requested: &requested,
            fps: program.fps,
            worker: worker.thread(),
            totals,
        };
        let result = run(reader);
        // Dropping the reader also terminates a full producer on early return
        // or unwind, even when no controller ever acknowledged the first frame.
        worker.thread().unpark();
        let rendered = worker
            .join()
            .map_err(|_| anyhow::anyhow!("renderer panicked"));
        totals.fill.store(0, Relaxed);
        result.and(rendered)
    })
}

impl Writer {
    fn produce(
        mut self,
        program: &Prepared,
        map: &Layout,
        totals: &Counters,
        requested: &AtomicU64,
    ) {
        let source = &program.snapshot;
        let fps = program.fps;
        let mut cursor = match source.cursor(map, fps) {
            Ok(c) => c,
            Err(e) => {
                totals.render_errors.fetch_add(1, Relaxed);
                eprintln!("renderer initialization failed: {e:#}");
                return;
            }
        };
        let cycle = program.frames as u64;
        let mut failed = Vec::with_capacity(source.scene_count());
        let mut slot = 0;
        let mut fallback = None;
        let mut cut_until = 0;
        // The reader owns cancellation. Keep producing until it drops, so
        // a closed queue while sampling always indicates a renderer failure.
        while !self.ready.is_abandoned() {
            if self.ready.is_full() {
                thread::park_timeout(Duration::from_millis(100));
                continue;
            }
            let Ok(mut pixels) = self.free.pop() else {
                thread::park_timeout(Duration::from_millis(100));
                continue;
            };
            slot = slot.max(requested.load(Relaxed));
            let start = Instant::now();
            // A broken scene borrows the next healthy scene until the original
            // boundary. Don't shift the clock of the rest of a synchronized show.
            let boundary = source.next_scene_slot(slot, fps);
            if fallback.is_some_and(|(until, _)| slot >= until) {
                cut_until = boundary;
                fallback = None;
            }
            let mut sample = slot;
            loop {
                if self.ready.is_abandoned() {
                    return;
                }
                let end = source.next_scene_slot(sample, fps);
                if failed.contains(&(end % cycle)) {
                    let (_, since) = *fallback.get_or_insert((boundary, slot));
                    let next_end = source.next_scene_slot(end, fps);
                    sample = end + (slot - since) % (next_end - end);
                    continue;
                }
                let cut = sample != slot || slot < cut_until;
                let result = if cut {
                    cursor.render_cut_into(sample, &mut pixels)
                } else {
                    cursor.render_into(sample, &mut pixels)
                };
                match result {
                    Ok(()) => break,
                    Err(e) => {
                        totals.render_errors.fetch_add(1, Relaxed);
                        eprintln!("scene render failed at slot {sample}: {e:#}");
                        // A broken shader or outgoing tail need not silence
                        // a healthy incoming scene. Retry this slot once.
                        if !cut
                            && cursor.in_transition(sample)
                            && cursor.render_cut_into(sample, &mut pixels).is_ok()
                        {
                            cut_until = boundary;
                            break;
                        }
                        failed.push(end % cycle);
                        if failed.len() == source.scene_count() {
                            return;
                        }
                    }
                }
            }
            totals
                .render_ns
                .store(start.elapsed().as_nanos() as u64, Relaxed);
            self.ready
                .push(Frame { slot, pixels })
                .unwrap_or_else(|_| unreachable!("sole producer"));
            let capacity = self.ready.buffer().capacity();
            let fill = (capacity - self.ready.slots()) as f64 / capacity as f64;
            totals.fill.store(fill.to_bits(), Relaxed);
            slot += 1;
        }
    }
}

impl Reader<'_> {
    /// Drain obsolete slots, never consuming a future frame or waiting for the producer.
    fn take(&mut self, slot: u64) -> bool {
        self.requested.fetch_max(slot, Relaxed);
        let mut consumed = false;
        for _ in 0..self.ready.slots() {
            if self.ready.peek().is_ok_and(|f| f.slot > slot) {
                break;
            }
            let frame = self.ready.pop().expect("sole reader");
            consumed = true;
            let recycle = if frame.slot == slot {
                self.last.replace(frame)
            } else {
                Some(frame)
            };
            if let Some(old) = recycle {
                self.free.push(old.pixels).expect("fixed frame pool");
            }
        }
        if consumed {
            self.worker.unpark();
        }
        let ratio = self.ready.slots() as f64 / self.ready.buffer().capacity() as f64;
        self.totals.fill.store(ratio.to_bits(), Relaxed);
        self.last.as_ref().is_some_and(|f| f.slot == slot)
    }

    /// The only wait is before the first frame. A late join can be further
    /// ahead than the entire queue, in which case seek directly to its slot.
    pub(super) fn prime(&mut self, slot: u64, stop: &AtomicBool) -> Result<&[u8]> {
        loop {
            if stop.load(Relaxed) {
                return Err(meowlights_twinkly::Yield::Cancelled.into());
            }
            if self.take(slot) {
                break;
            }
            ensure!(
                !self.ready.is_abandoned() || !self.ready.is_empty(),
                "renderer stopped before first frame"
            );
            ensure!(
                self.ready.peek().ok().is_none_or(|f| f.slot <= slot),
                "missed bootstrap slot"
            );
            thread::sleep(Duration::from_millis(1));
        }
        Ok(&self.last.as_ref().unwrap().pixels)
    }

    pub(super) fn sample(&mut self, slot: u64) -> Result<&[u8]> {
        if !self.take(slot) {
            ensure!(
                !self.ready.is_abandoned() || !self.ready.is_empty(),
                "no playable scenes remain"
            );
            self.totals.underruns.fetch_add(1, Relaxed);
            // If one render takes several periods, always requesting the very
            // next slot would leave *every* result stale and freeze playback.
            let ns = self.totals.render_ns.load(Relaxed);
            let lead = meowlights_player::slot_at(Duration::from_nanos(ns), self.fps);
            self.requested
                .fetch_max(slot + 1 + lead.min(u64::from(self.fps)), Relaxed);
        }
        Ok(&self
            .last
            .as_ref()
            .context("missing bootstrap frame")?
            .pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn underrun_holds_last_frame_and_never_plays_a_stale_or_future_slot() -> Result<()> {
        let totals = Counters::default();
        let requested = AtomicU64::default();
        let (mut publish, ready) = RingBuffer::new(3);
        let (free, mut recycled) = RingBuffer::new(4);
        let worker = thread::current();
        let mut reader = Reader {
            ready,
            free,
            last: None,
            requested: &requested,
            fps: 30,
            worker: &worker,
            totals: &totals,
        };
        let frame = |slot| Frame {
            slot,
            pixels: Box::new([slot as u8]),
        };
        assert!(publish.push(frame(0)).is_ok());
        assert_eq!(reader.prime(0, &AtomicBool::new(false))?, &[0]);
        assert_eq!(reader.sample(0)?, &[0]);
        assert_eq!(reader.sample(1)?, &[0]);
        assert_eq!(requested.load(Relaxed), 2);
        assert!(publish.push(frame(1)).is_ok());
        assert!(publish.push(frame(3)).is_ok());
        assert_eq!(reader.sample(2)?, &[0]);
        assert_eq!(recycled.pop().unwrap().as_ref(), &[1]);
        assert_eq!(reader.sample(3)?, &[3]);
        assert_eq!(recycled.pop().unwrap().as_ref(), &[0]);
        assert_eq!(totals.underruns.load(Relaxed), 2);
        totals.render_ns.store(80_000_000, Relaxed);
        assert_eq!(reader.sample(4)?, &[3]);
        assert_eq!(requested.load(Relaxed), 7);
        drop(publish);
        assert!(reader.sample(5).is_err());
        Ok(())
    }

    #[test]
    fn priming_cancels_and_detects_a_dead_producer() {
        let (publish, ready) = RingBuffer::new(2);
        let (free, _recycled) = RingBuffer::new(3);
        let mut reader = Reader {
            ready,
            free,
            last: None,
            requested: &AtomicU64::default(),
            fps: 30,
            worker: &thread::current(),
            totals: &Counters::default(),
        };
        let cancelled = reader.prime(0, &AtomicBool::new(true)).unwrap_err();
        assert!(matches!(
            cancelled.downcast_ref(),
            Some(meowlights_twinkly::Yield::Cancelled)
        ));
        drop(publish);
        let dead = reader.prime(0, &AtomicBool::new(false)).unwrap_err();
        assert!(!dead.is::<meowlights_twinkly::Yield>());
    }
}
