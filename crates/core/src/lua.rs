//! One isolated Lua state per asset, shared by its sites and frames.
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

fn sandbox(source: &[u8], kind: &str) -> Result<(Lua, Function)> {
    ensure!(source.len() <= 256 * 1024, "Lua source exceeds 256 KiB");
    let vm = Lua::new_with(StdLib::MATH, LuaOptions::default())?;
    vm.set_memory_limit(8 << 20)?;
    let env = vm.create_table()?;
    let math: Table = vm.globals().get("math")?;
    math.raw_remove("random")?;
    math.raw_remove("randomseed")?;
    env.set("math", math)?;
    reset_budget(&vm)?;
    let sample = vm
        .load(source)
        .set_name(format!("{kind}.lua"))
        .set_mode(ChunkMode::Text)
        .set_environment(env)
        .call::<Function>(())
        .with_context(|| format!("Lua {kind} must return a function"))?;
    Ok((vm, sample))
}

// Test arity in Lua before collecting returns into a host MultiValue. Even a
// guest producing a huge return list cannot allocate a host vector of its size.
fn exact_returns(vm: &Lua, sample: Function, count: u8) -> Result<Function> {
    let select: Function = vm.globals().get("select")?;
    Ok(vm
        .load(
            "local sample, select, count = ...
            local function check(...)
                if select('#', ...) == count then return ... end
            end
            return function(...) return check(sample(...)) end",
        )
        .set_environment(vm.create_table()?)
        .call((sample, select, count))?)
}

fn finite_number(value: Value) -> Option<f64> {
    match value {
        Value::Integer(n) => Some(n as f64),
        Value::Number(v) if v.is_finite() => Some(v),
        _ => None,
    }
}

pub(crate) fn mask(source: &[u8], sites: &[[f32; 4]]) -> Result<Vec<f32>> {
    let (vm, sample) = sandbox(source, "mask")?;
    let sample = exact_returns(&vm, sample, 1)?;
    reset_budget(&vm)?;
    sites
        .iter()
        .enumerate()
        .map(|(i, &[x, y, z, u])| {
            let value = sample
                .call::<Value>((x, y, z, u))
                .with_context(|| format!("Lua mask at site {i}"))?;
            let arrival = finite_number(value)
                .filter(|v| (0.0..=1.0).contains(v))
                .with_context(|| {
                    format!("Lua mask must return one finite number in [0,1] at site {i}")
                })?;
            Ok(arrival as f32)
        })
        .collect()
}

pub(crate) struct Shader {
    sample: Function,
    vm: Lua,
    from: Table,
    to: Table,
    colors: Vec<u8>,
}

impl Shader {
    pub(crate) fn open(source: &[u8], count: usize) -> Result<Self> {
        let (vm, sample) = sandbox(source, "shader")?;
        Ok(Self {
            sample: exact_returns(&vm, sample, 4)?,
            from: vm.create_table_with_capacity(0, 4)?,
            to: vm.create_table_with_capacity(0, 4)?,
            vm,
            colors: vec![0; count * 4],
        })
    }

    pub(crate) fn frame(
        &mut self,
        sites: &[[f32; 4]],
        progress: f32,
        inputs: &[[u8; 8]],
    ) -> Result<&[u8]> {
        reset_budget(&self.vm)?;
        let colors = self.colors.as_chunks_mut::<4>().0;
        for (i, ((&[x, y, z, u], pair), color)) in sites.iter().zip(inputs).zip(colors).enumerate()
        {
            // These inputs are borrowed by the sample: reuse two tables even
            // on large layouts, refreshing their channels on every call.
            for (j, key) in ["r", "g", "b", "w"].into_iter().enumerate() {
                self.from.raw_set(key, pair[j])?;
                self.to.raw_set(key, pair[j + 4])?;
            }
            let values = self
                .sample
                .call::<MultiValue>((x, y, z, u, progress, &self.from, &self.to))
                .with_context(|| format!("Lua shader at site {i}"))?;
            ensure!(
                values.len() == 4,
                "Lua shader must return four channels (r, g, b, w) at site {i}"
            );
            for (dst, value) in color.iter_mut().zip(values) {
                let code = finite_number(value)
                    .filter(|v| (0.0..=255.0).contains(v))
                    .with_context(|| {
                        format!("Lua shader channels must be finite numbers in [0,255] at site {i}")
                    })?;
                *dst = code.round() as u8;
            }
        }
        Ok(&self.colors)
    }
}

pub(crate) struct Effect {
    shade: Function,
    vm: Lua,
    colors: Vec<u8>,
}
impl Effect {
    pub(crate) fn open(source: &[u8], count: usize) -> Result<Self> {
        let (vm, shade) = sandbox(source, "effect")?;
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
                let Some(code) = finite_number(value) else {
                    bail!("expected finite numeric Lua channels at site {i}");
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
