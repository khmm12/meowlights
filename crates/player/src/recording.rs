use anyhow::{Result, ensure};
use meowlights_core::Layout;
use sha2::{Digest, Sha256};

/// SHA-256 of the Go v1 layout JSON (normalized sites and physical wire order).
pub fn layout_fingerprint(map: &Layout) -> String {
    let mut json = br#"{"Sites":["#.to_vec();
    for (i, site) in map.sites().iter().enumerate() {
        if i != 0 {
            json.push(b',');
        }
        json.push(b'{');
        for (j, value) in site.iter().enumerate() {
            if j != 0 {
                json.push(b',');
            }
            json.extend_from_slice(&[b'"', b"XYZU"[j], b'"', b':']);
            // Go emits shortest round-trip float32 decimals, without the .0
            // that serde_json appends to integral values. Never widen to f64.
            serde_json::to_writer(&mut json, value).unwrap();
            if json.ends_with(b".0") {
                json.truncate(json.len() - 2);
            }
        }
        json.push(b'}');
    }
    json.extend_from_slice(br#"],"Wire":"#);
    serde_json::to_writer(&mut json, map.wire()).unwrap();
    json.push(b'}');
    format!("{:x}", Sha256::digest(json))
}

pub(super) struct Recording<'a> {
    raw: &'a [u8],
    fps: u32,
    frame: Vec<u8>,
}
impl<'a> Recording<'a> {
    pub(super) fn new(map: &Layout, raw: &'a [u8], fps: u32) -> Result<Self> {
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
        Ok(Self {
            raw,
            fps,
            frame: vec![0; stride],
        })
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
