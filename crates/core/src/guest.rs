use anyhow::{Context, Result, ensure};
use wasmi::{
    Config, Engine, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc,
};

const FUEL: u64 = 20_000_000;

pub struct Effect {
    store: Store<StoreLimits>,
    mem: Memory,
    draw: TypedFunc<(i64, i32), i32>,
    bytes: usize,
}
fn prepare(
    code: &[u8],
    sites: &[[f32; 4]],
) -> Result<(Store<StoreLimits>, Memory, wasmi::Instance)> {
    ensure!(code.len() <= 8 << 20, "module too large");
    let mut cfg = Config::default();
    cfg.consume_fuel(true);
    let engine = Engine::new(&cfg);
    let module = Module::new(&engine, code)?;
    let mut store = Store::new(
        &engine,
        StoreLimitsBuilder::new()
            .memory_size(8 << 20)
            .memories(1)
            .table_elements(65536)
            .tables(1)
            .build(),
    );
    store.limiter(|s| s);
    store.set_fuel(FUEL)?;
    let guest = Linker::new(&engine).instantiate_and_start(&mut store, &module)?;
    let mem = guest
        .get_memory(&store, "memory")
        .context("no guest memory")?;
    let init = guest.get_typed_func::<i32, i32>(&store, "ml_prepare_v1")?;

    let ptr = init.call(&mut store, sites.len() as i32)?;
    ensure!(ptr > 0 && ptr % 4 == 0, "bad sites pointer");
    let data: Vec<_> = sites
        .iter()
        .flatten()
        .flat_map(|x| x.to_le_bytes())
        .collect();
    mem.write(&mut store, ptr as usize, &data)?;
    Ok((store, mem, guest))
}
/// Call `ml_transition_v1` once to compute a static arrival mask, then map each site to its LED addresses.
pub fn arrival(layout: &crate::Layout, code: &[u8]) -> Result<Vec<f32>> {
    let (mut store, mem, guest) = prepare(code, layout.sites())?;
    let mask = guest.get_typed_func::<(), i32>(&store, "ml_transition_v1")?;
    store.set_fuel(FUEL)?;
    let ptr = mask.call(&mut store, ())?;
    ensure!(ptr > 0 && ptr % 4 == 0, "bad arrival pointer");
    let start = ptr as usize;
    let field = mem
        .data(&store)
        .get(start..start + layout.sites().len() * 4)
        .context("arrival outside guest memory")?;
    let field: Vec<_> = field
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    ensure!(
        field.iter().all(|v| (0.0..=1.0).contains(v)),
        "arrival outside [0,1]"
    );
    Ok(layout.wire.iter().map(|&i| field[i]).collect())
}
impl Effect {
    pub fn open(code: &[u8], sites: &[[f32; 4]]) -> Result<Self> {
        let (store, mem, guest) = prepare(code, sites)?;
        let draw = guest.get_typed_func::<(i64, i32), i32>(&store, "ml_frame_v1")?;
        Ok(Self {
            store,
            mem,
            draw,
            bytes: sites.len() * 4,
        })
    }
    pub fn frame(&mut self, us: u64, seed: u32) -> Result<&[u8]> {
        self.store.set_fuel(FUEL)?;
        let ptr = self.draw.call(&mut self.store, (us as i64, seed as i32))?;
        ensure!(ptr > 0, "bad colors pointer");
        let pos = ptr as usize;
        self.mem
            .data(&self.store)
            .get(pos..pos + self.bytes)
            .context("colors outside guest memory")
    }
}

pub(crate) struct Shader {
    store: Store<StoreLimits>,
    mem: Memory,
    shade: TypedFunc<f32, i32>,
    inputs: usize,
    bytes: usize,
}

impl Shader {
    pub(crate) fn open(code: &[u8], sites: &[[f32; 4]]) -> Result<Self> {
        let (mut store, mem, guest) = prepare(code, sites)?;
        let input_buffer = guest.get_typed_func::<(), i32>(&store, "ml_shader_inputs_v1")?;
        let shade = guest.get_typed_func::<f32, i32>(&store, "ml_shader_v1")?;
        let ptr = input_buffer.call(&mut store, ())?;
        ensure!(ptr > 0, "bad shader inputs pointer");
        let inputs = ptr as usize;
        let bytes = sites.len() * 4;
        ensure!(
            inputs + bytes * 2 <= mem.data(&store).len(),
            "shader inputs outside guest memory"
        );
        Ok(Self {
            store,
            mem,
            shade,
            inputs,
            bytes,
        })
    }

    pub(crate) fn frame(&mut self, progress: f32, inputs: &[[u8; 8]]) -> Result<&[u8]> {
        self.mem
            .write(&mut self.store, self.inputs, inputs.as_flattened())?;
        self.store.set_fuel(FUEL)?;
        let ptr = self.shade.call(&mut self.store, progress)?;
        ensure!(ptr > 0, "bad shader colors pointer");
        let start = ptr as usize;
        self.mem
            .data(&self.store)
            .get(start..start + self.bytes)
            .context("shader colors outside guest memory")
    }
}
