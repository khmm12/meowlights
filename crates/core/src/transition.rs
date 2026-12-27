use crate::{Layout, guest, lua};
use anyhow::{Context, Result, bail, ensure};
use std::path::Path;

fn is_lua(path: &Path) -> Result<bool> {
    let ext = path.extension().unwrap_or_default();
    if ext.eq_ignore_ascii_case("lua") {
        Ok(true)
    } else if ext.eq_ignore_ascii_case("wasm") {
        Ok(false)
    } else {
        bail!("expected a .lua or .wasm transition")
    }
}

/// Bake the arrival field once in logical site order and expand it to wire order.
pub fn mask(layout: &Layout, path: &Path, code: &[u8]) -> Result<Vec<f32>> {
    if is_lua(path)? {
        let sites = lua::mask(code, layout.sites())?;
        Ok(layout.wire().iter().map(|&i| sites[i]).collect())
    } else {
        guest::arrival(layout, code)
    }
}

enum Backend {
    Lua(lua::Shader),
    Wasm(Box<guest::Shader>),
}

pub struct Shader<'a> {
    layout: &'a Layout,
    guest: Backend,
    addresses: Vec<usize>,
    inputs: Vec<[u8; 8]>,
}

impl<'a> Shader<'a> {
    pub fn open(layout: &'a Layout, path: &Path, code: &[u8]) -> Result<Self> {
        let count = layout.sites().len();
        let guest = if is_lua(path)? {
            Backend::Lua(lua::Shader::open(code, count)?)
        } else {
            Backend::Wasm(Box::new(guest::Shader::open(code, layout.sites())?))
        };
        let mut addresses = vec![0; count];
        for (addr, &site) in layout.wire().iter().enumerate().rev() {
            addresses[site] = addr;
        }
        Ok(Self {
            layout,
            guest,
            addresses,
            inputs: vec![[0; 8]; count],
        })
    }

    /// Blend two WRGB8 wire frames into `to`. Coincident LEDs use the same
    /// sample, with inputs taken from their first address. On error `to` is unchanged.
    /// Both shader backends receive the same binary32 progress.
    pub fn blend(&mut self, progress: f64, from: &[u8], to: &mut [u8]) -> Result<()> {
        ensure!(
            (0.0..=1.0).contains(&progress),
            "shader progress must be finite and in [0,1]"
        );
        let bytes = self.layout.leds() * 4;
        ensure!(
            from.len() == bytes && to.len() == bytes,
            "wrong shader frame length"
        );
        for (&addr, pair) in self.addresses.iter().zip(&mut self.inputs) {
            let i = addr * 4;
            pair[..4].copy_from_slice(&[from[i + 1], from[i + 2], from[i + 3], from[i]]);
            pair[4..].copy_from_slice(&[to[i + 1], to[i + 2], to[i + 3], to[i]]);
        }
        // Rounding a late interior frame must not expose an endpoint to the guest.
        let progress = if progress > 0. && progress < 1. {
            (progress as f32).clamp(0.0_f32.next_up(), 1.0_f32.next_down())
        } else {
            progress as f32
        };
        let colors = match &mut self.guest {
            Backend::Lua(lua) => lua.frame(self.layout.sites(), progress, &self.inputs),
            Backend::Wasm(wasm) => wasm.frame(progress, &self.inputs),
        }
        .context("transition shader failed")?;
        self.layout.pack(colors, to);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Layout {
        Layout::parse(br#"{"source":"2d","synthesized":false,"coordinates":[{"x":2,"y":1},{"x":0,"y":0},{"x":2,"y":1}]}"#).unwrap()
    }

    #[test]
    fn mask_samples_each_unique_site_once_and_expands_in_wire_order() {
        let code = b"local n=0; return function(x,y,z,u) n=n+1; return (n+y+u+z)/4 end";
        assert_eq!(
            mask(&layout(), Path::new("rise.lua"), code).unwrap(),
            [1.0, 0.25, 1.0],
        );
    }

    #[test]
    fn mask_rejects_bad_arity_type_range_and_budget() {
        for body in [
            "return",
            "return 0,nil",
            "return '0'",
            "return 0/0",
            "return 1/0",
            "return -0.01",
            "return 1.01",
            "while true do end",
        ] {
            let code = format!("return function() {body} end");
            assert!(
                mask(&layout(), Path::new("rise.lua"), code.as_bytes()).is_err(),
                "{body}"
            );
        }
    }

    #[test]
    fn late_interior_frame_does_not_round_to_one() {
        let map = layout();
        let code = b"return function(x,y,z,u,p) if p >= 1 then return nil end return 1,2,3,4 end";
        let mut shader = Shader::open(&map, Path::new("fade.shader.lua"), code).unwrap();
        let p = 1.0 - 16_950.0 / 600_339_000_000.0;
        assert_eq!(p as f32, 1.0);
        shader.blend(p, &[0; 12], &mut [0; 12]).unwrap();
    }

    #[test]
    fn shader_maps_both_inputs_and_expands_coincident_sites() {
        fn assert_send<T: Send>() {}
        assert_send::<Shader<'static>>();
        let layout = layout();
        let code = b"local n=0; return function(x,y,z,u,p,from,to)
            n=n+1
            return from.r+to.b, from.g+to.w, from.b+x+y+z+u, to.r+from.w+n+p*4
        end";
        let mut shader = Shader::open(&layout, Path::new("a.shader.lua"), code).unwrap();
        let from = [10, 11, 12, 13, 30, 31, 32, 33, 99, 99, 99, 99];
        let mut to = [20, 21, 22, 23, 40, 41, 42, 43, 55, 55, 55, 55];
        shader.blend(0.25, &from, &mut to).unwrap();
        assert_eq!(to, [34, 34, 32, 16, 73, 74, 72, 32, 34, 34, 32, 16]);
    }

    #[test]
    fn shader_rejects_bad_inputs_and_unbounded_code_without_touching_output() {
        let layout = layout();
        let path = Path::new("a.shader.lua");
        let mut shader =
            Shader::open(&layout, path, b"return function() return 0,0,0,0 end").unwrap();
        let mut to = [42; 12];
        for p in [f64::NAN, f64::INFINITY, -0.1, 1.1] {
            assert!(shader.blend(p, &[0; 12], &mut to).is_err());
        }
        assert!(shader.blend(0.5, &[0; 11], &mut to).is_err());
        assert!(shader.blend(0.5, &[0; 12], &mut to[..11]).is_err());
        for body in [
            "return 0,0,0",
            "return 0,0,0,0,nil",
            "return '0',0,0,0",
            "return 0,0/0,0,0",
            "return 0,0,1/0,0",
            "return -1,0,0,0",
            "return 0,0,0,256",
            "while true do end",
        ] {
            let code = format!("return function() {body} end");
            let mut shader = Shader::open(&layout, path, code.as_bytes()).unwrap();
            assert!(shader.blend(0.5, &[0; 12], &mut to).is_err(), "{body}");
        }
        assert_eq!(to, [42; 12]);
    }

    // Minimal WASM fixture: one memory page, sites at 4, parameterized bodies
    // for the input buffer and shader exports. No WASM toolchain required.
    fn wasm_shader(inputs: &[u8], shade: &[u8]) -> Vec<u8> {
        fn section(module: &mut Vec<u8>, id: u8, data: &[u8]) {
            assert!(data.len() < 128);
            module.extend([id, data.len() as u8]);
            module.extend(data);
        }
        let mut code = b"\0asm\x01\0\0\0".to_vec();
        section(
            &mut code,
            1,
            &[
                3, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 1, 0x7f, 0x60, 1, 0x7d, 1, 0x7f,
            ],
        );
        section(&mut code, 3, &[3, 0, 1, 2]);
        section(&mut code, 5, &[1, 0, 1]);
        let mut exports = vec![4];
        for (name, kind, index) in [
            ("memory", 2, 0),
            ("ml_prepare_v1", 0, 0),
            ("ml_shader_inputs_v1", 0, 1),
            ("ml_shader_v1", 0, 2),
        ] {
            exports.push(name.len() as u8);
            exports.extend(name.bytes());
            exports.extend([kind, index]);
        }
        section(&mut code, 7, &exports);
        let mut bodies = vec![3];
        for body in [&[0x41, 4], inputs, shade] {
            bodies.extend([body.len() as u8 + 2, 0]);
            bodies.extend(body);
            bodies.push(0x0b);
        }
        section(&mut code, 10, &bodies);
        code
    }

    #[test]
    fn wasm_shader_guest_buffers_and_fuel_are_bounded() {
        let layout = layout();
        let path = Path::new("a.shader.wasm");
        let address = [0x41, 40]; // i32.const 40
        let past_end = [0x41, 0xff, 0xff, 0x03]; // i32.const 65535
        let loop_forever = [0x03, 0x40, 0x0c, 0, 0x0b, 0x00]; // loop { br 0 }; unreachable
        assert!(Shader::open(&layout, path, &wasm_shader(&past_end, &address)).is_err());
        assert!(Shader::open(&layout, path, &wasm_shader(&loop_forever, &address)).is_err());

        let from = [10, 11, 12, 13, 30, 31, 32, 33, 99, 99, 99, 99];
        let original = [20, 21, 22, 23, 40, 41, 42, 43, 55, 55, 55, 55];
        let mut to = original;
        for bad in [&past_end[..], &loop_forever] {
            let mut shader = Shader::open(&layout, path, &wasm_shader(&address, bad)).unwrap();
            assert!(shader.blend(0.5, &from, &mut to).is_err());
            assert_eq!(to, original);
        }

        // Return the first input pair as two output colors, exposing their
        // wire swizzle and the relative order of outgoing and incoming colors.
        let mut shader = Shader::open(&layout, path, &wasm_shader(&address, &address)).unwrap();
        shader.blend(0.5, &from, &mut to).unwrap();
        assert_eq!(to, [40, 41, 42, 43, 30, 31, 32, 33, 40, 41, 42, 43]);
    }
}
