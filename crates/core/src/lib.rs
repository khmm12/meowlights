//! Hardware-independent sampling of MeowLights ABI v1. No device I/O.
mod geometry;
mod guest;
mod lua;
mod transition;
use anyhow::{Result, ensure};
pub use geometry::Layout;
pub use guest::arrival;
pub use transition::{Shader, mask};

impl Layout {
    pub fn leds(&self) -> usize {
        self.wire.len()
    }
    pub fn sites(&self) -> &[[f32; 4]] {
        &self.sites
    }
    /// Logical site index for each physical address, including duplicates.
    pub fn wire(&self) -> &[usize] {
        &self.wire
    }
    pub fn volume(&self) -> bool {
        self.surface == geometry::Surface::Volume
    }
    pub fn physical_points(&self) -> impl Iterator<Item = [f32; 4]> + '_ {
        self.wire.iter().map(|&id| self.sites[id])
    }
}

enum Backend {
    Wasm(Box<guest::Effect>),
    Lua(lua::Effect),
}

pub struct Renderer<'a> {
    layout: &'a Layout,
    guest: Backend,
    frame: Vec<u8>,
}
impl<'a> Renderer<'a> {
    pub fn from_asset(
        map: &'a Layout,
        path: &std::path::Path,
        code: &[u8],
    ) -> Result<(Self, &'static str)> {
        if code.starts_with(b"\0asm") {
            Ok((Self::new(map, code)?, "wasm"))
        } else if path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("lua"))
        {
            Ok((Self::lua(map, code)?, "lua54"))
        } else {
            anyhow::bail!("expected .lua or WASM effect")
        }
    }
    pub fn new(map: &'a Layout, wasm: &[u8]) -> Result<Self> {
        let guest = Backend::Wasm(Box::new(guest::Effect::open(wasm, map.sites())?));
        Ok(Self {
            layout: map,
            guest,
            frame: vec![0; 4 * map.leds()],
        })
    }
    pub fn lua(map: &'a Layout, source: &[u8]) -> Result<Self> {
        let guest = Backend::Lua(lua::Effect::open(source, map.sites().len())?);
        Ok(Self {
            layout: map,
            guest,
            frame: vec![0; 4 * map.leds()],
        })
    }
    /// A frame borrows the renderer until the next sample. No guest pointers escape.
    pub fn sample(&mut self, micros: u64, seed: u32) -> Result<&[u8]> {
        let rgbw = match &mut self.guest {
            Backend::Wasm(wasm) => wasm.frame(micros, seed)?,
            Backend::Lua(lua) => lua.frame(self.layout.sites(), micros, seed)?,
        };
        self.layout.pack(rgbw, &mut self.frame);
        Ok(&self.frame)
    }
}

#[derive(Clone, Copy)]
pub struct Timeline {
    fps: u32,
    frames: u32,
}
impl Timeline {
    pub fn new(seconds: u32, fps: u32) -> Result<Self> {
        ensure!(
            (1..=60).contains(&seconds) && (1..=60).contains(&fps),
            "seconds and fps must each be 1..60"
        );
        Ok(Self {
            fps,
            frames: fps * seconds,
        })
    }
    pub fn frames(self) -> u32 {
        self.frames
    }
    pub fn timestamps(self) -> impl Iterator<Item = u64> {
        (0..self.frames).map(move |k| u64::from(k) * 1_000_000 / u64::from(self.fps))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_drift_or_duplicated_endpoint() {
        let t = Timeline::new(10, 30).unwrap();
        assert_eq!(t.frames(), 300);
        assert_eq!(t.timestamps().nth(30), Some(1_000_000));
        assert_eq!(t.timestamps().last(), Some(9_966_666));
    }
    #[test]
    fn renderer_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<Renderer<'static>>();
    }
    #[test]
    fn bounds() {
        assert!(Timeline::new(0, 30).is_err());
        assert!(Timeline::new(10, u32::MAX).is_err());
    }
    #[test]
    fn missing_abi() {
        let layout = Layout::parse(include_bytes!("../../../examples/spruce.json")).unwrap();
        assert!(Renderer::new(&layout, b"\0asm\x01\0\0\0").is_err());
    }
}
