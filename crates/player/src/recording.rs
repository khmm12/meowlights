use anyhow::{Result, ensure};
use meowlights_core::Layout;
use sha2::{Digest, Sha256};

/// Bind all four coordinates seen by effects and masks, including U, which
/// is computed before XYZ is narrowed to f32. Layout indices fit in u32.
pub fn layout_fingerprint(map: &Layout) -> String {
    let mut hash = Sha256::new();
    hash.update(b"meowlights/layout\0\x01");
    hash.update([if map.volume() { 3 } else { 2 }]);
    hash.update((map.sites().len() as u32).to_le_bytes());
    hash.update((map.leds() as u32).to_le_bytes());
    for site in map.sites() {
        for &coord in site {
            let canonical = if coord == 0. { 0. } else { coord };
            hash.update(canonical.to_le_bytes());
        }
    }
    for &site in map.wire() {
        hash.update((site as u32).to_le_bytes());
    }
    format!("{:x}", hash.finalize())
}

pub(super) struct Recording<'a> {
    raw: &'a [u8],
    fps: u32,
    frame: Vec<u8>,
}
impl<'a> Recording<'a> {
    pub(super) fn validate(map: &Layout, raw: &[u8]) -> Result<()> {
        let stride = map.leds() * 4;
        ensure!(
            !raw.is_empty() && raw.len().is_multiple_of(stride),
            "expected whole WRGB frames"
        );
        // Unlike effects, recordings are already in wire order. Validate
        // coincident sites once, then interpolate directly in that order.
        if map.sites().len() < map.leds() {
            let mut first = vec![None; map.sites().len()];
            for (i, &id) in map.wire().iter().enumerate() {
                if let Some(j) = first[id] {
                    let pixels = raw.as_chunks::<4>().0;
                    ensure!(
                        pixels
                            .chunks_exact(map.leds())
                            .all(|frame| frame[i] == frame[j]),
                        "conflicting recorded colors at coincident sites"
                    );
                } else {
                    first[id] = Some(i);
                }
            }
        }
        Ok(())
    }

    pub(super) fn from_validated(map: &Layout, raw: &'a [u8], fps: u32) -> Self {
        Self {
            raw,
            fps,
            frame: vec![0; map.leds() * 4],
        }
    }

    pub(super) fn sample(&mut self, ns: u64) -> &[u8] {
        let ticks = ns * u64::from(self.fps);
        let stride = self.frame.len();
        let frames = self.raw.len() / stride;
        let index = (ticks / 1_000_000_000) as usize % frames;
        let a = index * stride;
        let fraction = ticks % 1_000_000_000;
        if fraction == 0 || frames == 1 {
            return &self.raw[a..a + stride];
        }
        let b = (index + 1) % frames * stride;
        let f = fraction as f64 / 1_000_000_000.;
        for (i, dst) in self.frame.iter_mut().enumerate() {
            *dst = ((1. - f) * f64::from(self.raw[a + i]) + f * f64::from(self.raw[b + i]) + 0.5)
                as u8;
        }
        &self.frame
    }
}
