mod author;
mod export;
mod library;
mod show;
mod video;
use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};
use meowlights_core::{Layout, Renderer, Timeline};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
const DEMO: &[u8] = include_bytes!("../../../examples/spruce.json");

#[derive(Parser)]
#[command(
    name = "meowlights",
    version,
    about = "Spatial RGBW effects • offline unless --device is explicitly requested"
)]
struct Cli {
    #[arg(
        long,
        global = true,
        help = "Print one machine-readable JSON result on stdout"
    )]
    json: bool,
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Autonomous movies and playlists (plan first, explicit apply only)
    Library {
        #[command(subcommand)]
        command: library::Command,
    },
    /// Create an editable Rust or Lua shader from the SDK template
    New {
        #[command(subcommand)]
        kind: Kind,
    },
    /// Build a reviewed local .rs file to ABI v1 WASM (rustc required)
    Build {
        source: PathBuf,
        /// Validate a spatial transition instead of an effect
        #[arg(long)]
        transition: bool,
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Compile one full playlist cycle offline; optionally save MP4 and/or wire frames
    Show(show::Offline),
    /// Clocked playlist with hot reload. No network without --device
    Serve(show::Serve),
    /// Inspect a saved Twinkly layout (default: simulated spruce)
    Inspect {
        #[arg(long)]
        map: Option<PathBuf>,
    },
    /// Encode a fixed-camera MP4 with FFmpeg
    Preview(Options),
    /// Save a new folder with WRGB, XLED and an integrity manifest
    Export {
        #[command(flatten)]
        options: Options,
        #[arg(
            long,
            help = "Hard frame budget, AFTER subtracting controller overhead"
        )]
        max_frames: Option<u32>,
    },
}
#[derive(Subcommand)]
enum Kind {
    Effect {
        name: PathBuf,
        #[arg(long,value_enum,default_value_t=Language::Rust)]
        lang: Language,
    },
}
#[derive(Clone, Copy, clap::ValueEnum)]
enum Language {
    Rust,
    Lua,
}
#[derive(Args)]
struct Options {
    /// MeowLights ABI v1 .wasm or text .lua
    effect: PathBuf,
    #[arg(long, help = "Saved map JSON; defaults to a simulated spruce")]
    map: Option<PathBuf>,
    #[arg(short, long)]
    out: PathBuf,
    #[arg(long, default_value_t = 10)]
    seconds: u32,
    #[arg(long, default_value_t = 30)]
    fps: u32,
    #[arg(long, default_value_t = 42)]
    seed: u32,
}
fn main() {
    let cli = Cli::try_parse().unwrap_or_else(|e| {
        if e.use_stderr() && std::env::args_os().any(|a| a == "--json") {
            println!("{}", json!({"ok":false,"error":e.to_string()}));
            std::process::exit(2)
        }
        e.exit()
    });
    let result = run(cli.command);
    let failed = result.is_err();
    let info = result.unwrap_or_else(|e| json!({"ok":false,"error":format!("{e:#}")}));
    if cli.json {
        println!("{info}")
    } else if failed {
        eprintln!("meowlights: {}", info["error"].as_str().unwrap_or_default())
    } else {
        println!("{info:#}")
    }
    if failed {
        std::process::exit(1)
    }
}
fn bounded(path: &Path) -> Result<Vec<u8>> {
    const LIMIT: usize = 8 << 20;
    let f = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    ensure!(f.metadata()?.is_file(), "expected a regular file");
    let mut data = Vec::new();
    f.take((LIMIT + 1) as u64).read_to_end(&mut data)?;
    ensure!(data.len() <= LIMIT, "input exceeds 8 MiB");
    Ok(data)
}
fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}
fn save(path: &Path, data: &[u8]) -> Result<()> {
    let mut file = NamedTempFile::new_in(parent(path))?;
    file.write_all(data)?;
    file.persist_noclobber(path)?;
    Ok(())
}
fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn layout(path: Option<&Path>) -> Result<(Layout, Value)> {
    let bytes = match path {
        Some(p) => bounded(p)?,
        None => DEMO.to_vec(),
    };
    let layout = Layout::parse(&bytes)?;
    let report = json!({
        "ok":true, "map_sha256":digest(&bytes),
        "simulated":path.is_none() || bytes==DEMO,
        "surface":if layout.volume(){"3d"}else{"2d"},
        "leds":layout.leds(), "sites":layout.sites().len()
    });
    Ok((layout, report))
}
fn run(cmd: Action) -> Result<Value> {
    match cmd {
        Action::New {
            kind: Kind::Effect { name, lang },
        } => Ok(json!({"ok":true,"source":author::create(&name,lang)?})),
        Action::Library { command } => command.run(),
        Action::Show(o) => show::offline(o),
        Action::Serve(o) => show::serve(o),
        Action::Build {
            source,
            out,
            transition,
        } => {
            let code = author::build(&source, &out, transition)?;
            Ok(
                json!({"ok":true,"abi":1,"transition":transition,"output":out,"wasm_sha256":digest(&code)}),
            )
        }
        Action::Inspect { map } => Ok(layout(map.as_deref())?.1),
        Action::Preview(opts) => render(opts, true, None),
        Action::Export {
            options,
            max_frames,
        } => render(options, false, max_frames),
    }
}
fn render(o: Options, video: bool, budget: Option<u32>) -> Result<Value> {
    ensure!(
        !o.out.try_exists()?,
        "output already exists: {}",
        o.out.display()
    );
    let time = Timeline::new(o.seconds, o.fps)?;
    if let Some(max) = budget {
        ensure!(
            time.frames() <= max,
            "need {} frames; budget {max}",
            time.frames()
        );
    }
    let (layout, mut info) = layout(o.map.as_deref())?;
    let size = layout.leds() * 4;
    let bytes = size * time.frames() as usize;
    ensure!(
        bytes <= 64 << 20 && layout.leds() <= 4096,
        "offline limit: 64 MiB or 4096 LEDs"
    );
    let code = bounded(&o.effect)?;
    let (mut shader, engine) = Renderer::from_asset(&layout, &o.effect, &code)?;
    if engine == "wasm" {
        info["wasm_sha256"] = json!(digest(&code));
    }
    let mut data = Vec::with_capacity(bytes);
    for us in time.timestamps() {
        data.extend_from_slice(shader.sample(us, o.seed)?);
    }
    let mut ds: Vec<_> = data
        .chunks_exact(size)
        .enumerate()
        .map(|(i, f)| {
            let prev = if i == 0 { bytes - size } else { (i - 1) * size };
            f.iter()
                .zip(&data[prev..])
                .map(|(x, y)| x.abs_diff(*y) as u64)
                .sum::<u64>() as f64
                / size as f64
        })
        .collect();
    let seam = ds[0];
    ds.sort_by(f64::total_cmp);
    let median = ds[ds.len() / 2];
    let motion = ds[ds.len() - 1] > 0.;
    let periodic = shader.sample(u64::from(o.seconds) * 1_000_000, o.seed)? == &data[..size];
    let fields = json!({
        "format":"wrgb8", "abi":1, "fps":o.fps, "frames":time.frames(),
        "seconds":o.seconds, "seed":o.seed, "wire_bytes":bytes,
        "effect_sha256":digest(&code), "engine":engine, "wire_sha256":digest(&data), "motion":motion,
        "median_delta":median, "seam_delta":seam, "endpoint_matches":periodic,
        "check_loop":!motion || !periodic || seam>2.0_f64.max(median*4.)
    });
    if let (Value::Object(report), Value::Object(fields)) = (&mut info, fields) {
        report.extend(fields);
    }
    if video {
        video::encode(&layout, &data, o.fps, &o.out)?;
    } else {
        export::write(&o.out, &info, &data, size, o.fps)?;
    }
    info["output"] = json!(o.out);
    Ok(info)
}
