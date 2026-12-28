use super::{Fade, Snapshot, Source, check_format, frame_ns};
use anyhow::{Context, Result, ensure};
use meowlights_core::Layout;
use std::{collections::BTreeSet, path::Path};

/// Incremental wire renderer. Absolute slots wrap at the cycle length.
/// Contiguous slots carry guest state through the dwell and outgoing fade.
/// Joining or seeking starts fresh guests at the requested time without replay.
pub struct Cursor<'a> {
    snapshot: &'a Snapshot,
    map: &'a Layout,
    fps: u32,
    layout: Option<String>,
    checked_recordings: BTreeSet<&'a Path>,
    state: Option<State<'a>>,
}

struct State<'a> {
    start: u64,
    next: Option<u64>,
    cut: bool,
    incoming: Source<'a>,
    fade: Option<Fade<'a>>,
}

struct Position {
    scene: usize,
    local: u64,
    remaining: u64,
}

impl Snapshot {
    pub fn cursor<'a>(&'a self, map: &'a Layout, fps: u32) -> Result<Cursor<'a>> {
        check_format(map, fps)?;
        ensure!(self.seconds() <= 3600, "cycle exceeds 1 hour");
        Ok(Cursor {
            snapshot: self,
            map,
            fps,
            layout: None,
            checked_recordings: BTreeSet::new(),
            state: None,
        })
    }

    /// Probe entry, an interior transition sample, midpoint and last frame.
    /// Recording validation still covers the entire source clip.
    pub fn smoke_test(&self, map: &Layout, fps: u32) -> Result<()> {
        let mut cursor = self.cursor(map, fps)?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut frame = vec![0; map.leds() * 4];
        let mut start = 0;
        for (i, &end) in self.data.scene_ends.iter().enumerate() {
            let end = end * u64::from(fps);
            let mut probe = || -> Result<()> {
                let mut last = None;
                for slot in [start, start + 1, start + (end - start) / 2, end - 1] {
                    if slot < end && last.is_none_or(|k| slot > k) {
                        ensure!(std::time::Instant::now() < deadline, "smoke test timed out");
                        cursor.render_into(slot, &mut frame)?;
                        last = Some(slot);
                    }
                }
                Ok(())
            };
            probe().with_context(|| format!("scenes[{i}] smoke test"))?;
            start = end;
        }
        Ok(())
    }

    /// Find the next scene boundary after `slot`, in absolute frame slots.
    /// Expects a nonzero frame rate. Saturates if the boundary cannot fit.
    pub fn next_scene_slot(&self, slot: u64, fps: u32) -> u64 {
        assert!(fps > 0, "expected positive fps");
        slot.saturating_add(self.position(slot, fps).remaining)
    }

    fn position(&self, slot: u64, fps: u32) -> Position {
        let fps = u64::from(fps);
        let phase = slot % (self.seconds() * fps);
        let seconds = phase / fps;
        let ends = &self.data.scene_ends;
        let scene = ends.partition_point(|&end| end <= seconds);
        let start = if scene == 0 { 0 } else { ends[scene - 1] };
        Position {
            scene,
            local: phase - start * fps,
            remaining: ends[scene] * fps - phase,
        }
    }
}

impl<'a> Cursor<'a> {
    /// Only a slot inside an incoming transition can benefit from a cut retry.
    pub fn in_transition(&self, slot: u64) -> bool {
        let pos = self.snapshot.position(slot, self.fps);
        frame_ns(pos.local, self.fps) < self.snapshot.fade_ns(pos.scene)
    }

    /// Write one WRGB frame. The destination length must match the layout.
    pub fn render_into(&mut self, slot: u64, dst: &mut [u8]) -> Result<()> {
        self.render(slot, dst, false)
    }

    /// Enter without an incoming fade, including subsequent frames of this dwell.
    pub fn render_cut_into(&mut self, slot: u64, dst: &mut [u8]) -> Result<()> {
        self.render(slot, dst, true)
    }

    fn open(&mut self, i: usize) -> Result<Source<'a>> {
        let scene = &self.snapshot.data.score.scenes[i];
        let file = scene.file.as_path();
        let source = self.snapshot.open_source(
            self.map,
            i,
            &mut self.layout,
            self.checked_recordings.contains(file),
        )?;
        if scene.fps.is_some() {
            self.checked_recordings.insert(file);
        }
        Ok(source)
    }

    fn render(&mut self, slot: u64, dst: &mut [u8], cut: bool) -> Result<()> {
        ensure!(dst.len() == self.map.leds() * 4, "wrong wire frame length");
        let Position { scene, local, .. } = self.snapshot.position(slot, self.fps);
        let start = slot - local;
        let previous = self.state.take();
        let cut = cut || previous.as_ref().is_some_and(|s| s.start == start && s.cut);
        let (mut incoming, mut fade, old) = match previous.filter(|s| s.next == Some(slot)) {
            Some(s) if s.start == start => (s.incoming, s.fade, None),
            Some(s) => {
                drop(s.fade);
                (self.open(scene)?, None, Some(s.incoming))
            }
            None => (self.open(scene)?, None, None),
        };

        let ns = frame_ns(local, self.fps);
        let seed = self.snapshot.data.score.scenes[scene].seed;
        dst.copy_from_slice(
            incoming
                .sample(ns, seed)
                .with_context(|| format!("scenes[{scene}] frame {local}"))?,
        );
        if !cut && ns < self.snapshot.fade_ns(scene) {
            let mut active = match fade {
                Some(active) => active,
                None => {
                    let outgoing = match old {
                        Some(source) => source,
                        None => self.open(self.snapshot.previous_scene(scene))?,
                    };
                    self.snapshot.open_fade(self.map, scene, outgoing)?
                }
            };
            active.apply(local, ns, dst)?;
            fade = Some(active);
        } else {
            fade = None;
        }
        self.state = Some(State {
            start,
            next: slot.checked_add(1),
            cut,
            incoming,
            fade,
        });
        Ok(())
    }
}

/// Live playback can skip broken scenes. Offline rendering and smoke tests
/// use the strict cursor and still fail on the first error.
pub struct StreamingCursor<'a> {
    cursor: Cursor<'a>,
    failed: Vec<bool>,
    fallback: Option<(u64, u64)>,
    cut_until: u64,
}

impl<'a> Cursor<'a> {
    pub fn streaming(self) -> StreamingCursor<'a> {
        StreamingCursor {
            failed: vec![false; self.snapshot.scene_count()],
            cursor: self,
            fallback: None,
            cut_until: 0,
        }
    }
}

impl StreamingCursor<'_> {
    /// Render increasing absolute slots. Report each failed render before
    /// attempting recovery; the caller can abort recovery by returning an error.
    pub fn render_into(
        &mut self,
        slot: u64,
        dst: &mut [u8],
        mut on_error: impl FnMut(u64, &anyhow::Error) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            dst.len() == self.cursor.map.leds() * 4,
            "wrong wire frame length"
        );
        let source = self.cursor.snapshot;
        let fps = self.cursor.fps;
        let mut pos = source.position(slot, fps);
        let boundary = slot.saturating_add(pos.remaining);
        if self.fallback.is_some_and(|(until, _)| slot >= until) {
            self.cut_until = boundary;
            self.fallback = None;
        }
        let mut sample = slot;
        // Visit each scene at most once, even when every scene fails.
        for _ in 0..self.failed.len() {
            if !self.failed[pos.scene] {
                let cut = sample != slot || slot < self.cut_until;
                let Err(error) = self.cursor.render(sample, dst, cut) else {
                    return Ok(());
                };
                on_error(sample, &error)?;
                // A failed outgoing tail or shader can leave a healthy incoming scene.
                if !cut
                    && self.cursor.in_transition(sample)
                    && self.cursor.render_cut_into(sample, dst).is_ok()
                {
                    self.cut_until = boundary;
                    return Ok(());
                }
                self.failed[pos.scene] = true;
            }
            // Borrow the next healthy scene only until the original boundary.
            // Never move the shared playback clock.
            let (_, since) = *self.fallback.get_or_insert((boundary, slot));
            let end = sample
                .checked_add(pos.remaining)
                .context("scene slot overflow")?;
            pos = source.position(end, fps);
            let offset = slot
                .checked_sub(since)
                .context("out-of-order streaming slot")?
                % pos.remaining;
            sample = end.checked_add(offset).context("scene slot overflow")?;
            pos.remaining -= offset;
        }
        anyhow::bail!("no playable scenes remain")
    }
}
