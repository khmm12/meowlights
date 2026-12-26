use anyhow::{Context, Result, ensure};
use wasmi::{
    Config, Engine, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc,
};

pub struct Effect {
    store: Store<StoreLimits>,
    mem: Memory,
    draw: TypedFunc<(i64, i32), i32>,
    bytes: usize,
}
impl Effect {
    pub fn open(code: &[u8], sites: &[[f32; 4]]) -> Result<Self> {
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
        store.set_fuel(20_000_000)?;
        let guest = Linker::new(&engine).instantiate_and_start(&mut store, &module)?;
        let mem = guest
            .get_memory(&store, "memory")
            .context("no guest memory")?;
        let init = guest.get_typed_func::<i32, i32>(&store, "ml_prepare_v1")?;
        let draw = guest.get_typed_func::<(i64, i32), i32>(&store, "ml_frame_v1")?;
        let ptr = init.call(&mut store, sites.len() as i32)?;
        ensure!(ptr > 0 && ptr % 4 == 0, "bad sites pointer");
        let data: Vec<_> = sites
            .iter()
            .flatten()
            .flat_map(|x| x.to_le_bytes())
            .collect();
        mem.write(&mut store, ptr as usize, &data)?;
        Ok(Self {
            store,
            mem,
            draw,
            bytes: sites.len() * 4,
        })
    }
    pub fn frame(&mut self, us: u64, seed: u32) -> Result<&[u8]> {
        self.store.set_fuel(20_000_000)?;
        let ptr = self.draw.call(&mut self.store, (us as i64, seed as i32))?;
        ensure!(ptr > 0, "bad colors pointer");
        let pos = ptr as usize;
        self.mem
            .data(&self.store)
            .get(pos..pos + self.bytes)
            .context("colors outside guest memory")
    }
}
