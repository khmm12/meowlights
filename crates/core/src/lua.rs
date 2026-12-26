//! One isolated Lua state per effect, shared by all sites and frames of that effect.
use anyhow::{Context, Result, bail, ensure};
use mlua::{
    Function, HookTriggers, Lua, LuaOptions, MultiValue, StdLib, Table, Value, chunk::ChunkMode,
};
// Reinstall the count hook at each boundary. No partially used interval
// carries over from loading the effect or sampling a prior frame.
fn reset_budget(vm: &Lua) -> Result<()> {
    vm.set_hook(
        HookTriggers::new().every_nth_instruction(2_000_000),
        |_, _| Err(mlua::Error::runtime("Lua instruction budget exhausted")),
    )?;
    Ok(())
}
pub(crate) struct Effect {
    shade: Function,
    vm: Lua,
    colors: Vec<u8>,
}
impl Effect {
    pub(crate) fn open(source: &[u8], count: usize) -> Result<Self> {
        ensure!(source.len() <= 256 * 1024, "Lua source exceeds 256 KiB");
        let vm = Lua::new_with(StdLib::MATH, LuaOptions::default())?;
        vm.set_memory_limit(8 << 20)?;
        let env = vm.create_table()?;
        let math: Table = vm.globals().get("math")?;
        math.raw_remove("random")?;
        math.raw_remove("randomseed")?;
        env.set("math", math)?;
        reset_budget(&vm)?;
        let shade = vm
            .load(source)
            .set_name("effect.lua")
            .set_mode(ChunkMode::Text)
            .set_environment(env)
            .call::<Function>(())
            .context("Lua effect must return a function")?;
        Ok(Self {
            shade,
            vm,
            colors: vec![0; count * 4],
        })
    }
    pub(crate) fn frame(&mut self, sites: &[[f32; 4]], us: u64, seed: u32) -> Result<&[u8]> {
        reset_budget(&self.vm)?;
        let t = us as f64 / 1e6;
        for (i, (&[x, y, z, u], color)) in sites
            .iter()
            .zip(self.colors.as_chunks_mut::<4>().0.iter_mut())
            .enumerate()
        {
            let values = self
                .shade
                .call::<MultiValue>((x, y, z, u, t, seed))
                .with_context(|| format!("Lua at {us} us, site {i}"))?;
            ensure!(
                values.len() == 4,
                "Lua must return four channels (r, g, b, w)"
            );
            for (dst, value) in color.iter_mut().zip(values) {
                let code = match value {
                    Value::Integer(n) => n as f64,
                    Value::Number(v) if v.is_finite() => v,
                    _ => bail!("expected finite numeric Lua channels at site {i}"),
                };
                *dst = code.round() as u8;
            }
        }
        Ok(&self.colors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Layout, Renderer};
    const POINTS: &[[f32; 4]] = &[[0., 0., 0., 0.]];
    #[test]
    fn address_order_and_clock() {
        let map=Layout::parse(br#"{"source":"2d","synthesized":false,"coordinates":[{"x":2,"y":1},{"x":0,"y":0},{"x":2,"y":1}]}"#).unwrap();
        let mut r = Renderer::lua(
            &map,
            b"return function(x,y,z,u,t,seed) return 300*u, -1, seed, t*10 end",
        )
        .unwrap();
        assert_eq!(
            r.sample(1_250_000, 42).unwrap(),
            [13, 255, 0, 42, 13, 0, 0, 42, 13, 255, 0, 42]
        );
    }
    #[test]
    fn restricted_environment() {
        let src=b"return function() if os or io or load or dofile or _G or require or debug or pcall or package or math.random or string or print then return 0 end return math.sqrt(4),1,0,0 end";
        assert_eq!(
            Effect::open(src, 1).unwrap().frame(POINTS, 0, 0).unwrap(),
            [2, 1, 0, 0]
        );
    }
    #[test]
    fn rejects_bad_inputs() {
        for s in ["return 10", "return function(", "\x1bLua"] {
            assert!(Effect::open(s.as_bytes(), 1).is_err());
        }
        for expr in ["1,2,3", "0,1,2,3,4", "1,2,3,0/0", "1,2,3,'4'", "1,2,3,1/0"] {
            let source = format!("return function() return {expr} end");
            assert!(
                Effect::open(source.as_bytes(), 1)
                    .unwrap()
                    .frame(POINTS, 0, 0)
                    .is_err()
            );
        }
    }
    #[test]
    fn stops_runaway_code() {
        assert!(Effect::open(b"while true do end", 1).is_err());
        let mut fx = Effect::open(b"return function() while true do end end", 1).unwrap();
        assert!(
            format!("{:#}", fx.frame(POINTS, 0, 0).unwrap_err()).contains("instruction budget")
        );
    }
    #[test]
    fn budget_renews_per_frame() {
        let mut fx = Effect::open(
            b"return function() local v=0; for i=1,400000 do v=v+i end return v,0,0,0 end",
            1,
        )
        .unwrap();
        for _ in 0..5 {
            assert_eq!(fx.frame(POINTS, 0, 0).unwrap(), [255, 0, 0, 0]);
        }
    }
    #[test]
    fn limits_memory() {
        let mut fx = Effect::open(
            b"return function() local s='x'; for i=1,25 do s=s..s end return #s,0,0,0 end",
            1,
        )
        .unwrap();
        assert!(fx.frame(POINTS, 0, 0).is_err());
    }
}
