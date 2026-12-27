mod author;
mod config;
mod connected;
mod device;
mod export;
mod library;
mod paths;
mod show;
use anyhow::{Result, ensure};
use clap::{Args, Parser, Subcommand};
use meowlights_core::Timeline;
use meowlights_studio::{
    DEMO, Project, Target, Workspace, bounded, digest, layout, parent, save, video,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

// Both the server and standalone player shut down outside the signal handler.
fn shutdown_flag() -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    {
        use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
        for signal in [SIGINT, SIGHUP, SIGTERM] {
            signal_hook::flag::register(signal, stop.clone())?;
        }
    }
    #[cfg(windows)]
    {
        let flag = stop.clone();
        ctrlc::set_handler(move || flag.store(true, std::sync::atomic::Ordering::Release))?;
    }
    Ok(stop)
}

#[derive(Parser)]
#[command(
    name = "meowlights",
    version,
    about = "Spatial RGBW effects • offline by default; private HTTPS is opt-in"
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
    /// Manage a private HTTPS library and its local trust policy
    Server {
        #[command(subcommand)]
        command: connected::Server,
    },
    /// Validate, render or edit declarative YAML configuration
    Config {
        #[command(subcommand)]
        command: config::Action,
    },
    /// Discover and register Twinkly controllers locally or through a paired server
    Device(device::Device),
    /// Exchange a private invitation file for a local profile
    Pair {
        invite: PathBuf,
        #[arg(long)]
        profile: PathBuf,
    },
    /// Access a paired server over private HTTPS
    Remote {
        #[arg(long)]
        profile: PathBuf,
        /// Named rig output for status, play or stop
        #[arg(long)]
        target: Option<String>,
        #[command(subcommand)]
        command: connected::Remote,
    },
    /// Agent Kit over stdio. Offline unless --profile is supplied.
    Mcp {
        /// Local project store (defaults to the platform's user data directory)
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Pair first. Use the paired server geometry instead of a local map.
        #[arg(long, conflicts_with = "map")]
        profile: Option<PathBuf>,
        /// Pin one saved map instead of the simulated spruce
        #[arg(long)]
        map: Option<PathBuf>,
    },
    /// Render a standalone v1 project, or import it into an agent workspace
    Project {
        file: PathBuf,
        #[arg(long)]
        map: Option<PathBuf>,
        #[arg(long, default_value_t = 30)]
        fps: u32,
        /// Render a named asset instead of the complete playlist
        #[arg(long)]
        effect: Option<String>,
        #[arg(long, requires = "effect")]
        seconds: Option<u32>,
        #[arg(long, requires = "effect")]
        seed: Option<u32>,
        #[arg(long)]
        preview: Option<PathBuf>,
        #[arg(long)]
        sheet: Option<PathBuf>,
        #[arg(long)]
        export: Option<PathBuf>,
        /// Save an immutable revision without rendering it
        #[arg(long,conflicts_with_all=["preview","sheet","export","effect"])]
        import_into: Option<PathBuf>,
    },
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
        /// Validate a static mask, or a dynamic shader if source ends in .shader.rs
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
    if let Action::Mcp {
        workspace,
        map,
        profile,
    } = cli.command
    {
        let result = workspace
            .map_or_else(paths::workspace, Ok)
            .and_then(|workspace| {
                if let Some(path) = profile {
                    meowlights_mcp::connected(&workspace, meowlights_connect::Client::open(&path)?)
                } else {
                    let target = Target::open(map.as_deref())?;
                    meowlights_mcp::serve(Workspace::open(&workspace, target)?)
                }
            });
        if let Err(e) = result {
            eprintln!("meowlights: {e:#}");
            std::process::exit(1)
        }
        return;
    }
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
fn run(cmd: Action) -> Result<Value> {
    match cmd {
        Action::Server { command } => command.run(),
        Action::Config { command } => command.run(),
        Action::Device(device) => device.run(),
        Action::Pair { invite, profile } => meowlights_connect::pair(&invite, &profile),
        Action::Remote {
            profile,
            target,
            command,
        } => command.run(&profile, target.as_deref()),
        Action::Mcp { .. } => unreachable!("stdio handled separately"),
        Action::Project {
            file,
            map,
            fps,
            effect,
            seconds,
            seed,
            preview,
            sheet,
            export,
            import_into,
        } => {
            let project = Project::parse(&bounded(&file)?)?;
            let target = Target::open(map.as_deref())?;
            if let Some(dir) = import_into {
                let mut info = Workspace::open(&dir, target)?.store(&project)?;
                info["ok"] = json!(true);
                return Ok(info);
            }
            let mut outputs = std::collections::BTreeSet::new();
            for path in preview.iter().chain(&sheet).chain(&export) {
                ensure!(
                    !path.try_exists()? && outputs.insert(path),
                    "expected separate new output paths"
                );
            }
            let render = project.render(
                &target,
                fps,
                effect
                    .as_deref()
                    .map(|name| (name, seconds.unwrap_or(10), seed.unwrap_or(42))),
            )?;
            if let Some(p) = preview {
                video::encode(&target.map, &render.data, fps, &p)?;
            }
            if let Some(p) = sheet {
                save(&p, &video::sheet(&target.map, &render.data)?)?;
            }
            if let Some(p) = export {
                export::write(&p, &render.info, &render.data, target.map.leds() * 4, fps)?;
            }
            Ok(render.info)
        }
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
        Action::Inspect { map } => {
            let (geometry, mut info) = layout(map.as_deref())?;
            info["layout"] = json!(meowlights_player::layout_fingerprint(&geometry));
            Ok(info)
        }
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
    let target = Target::open(o.map.as_deref())?;
    let result = target.effect(&o.effect, &bounded(&o.effect)?, o.seconds, o.fps, o.seed)?;
    let mut info = result.info;
    if video {
        video::encode(&target.map, &result.data, o.fps, &o.out)?;
    } else {
        export::write(&o.out, &info, &result.data, target.map.leds() * 4, o.fps)?;
    }
    info["output"] = json!(o.out);
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_paths_are_not_required_at_parse_time() {
        for args in [
            &["mcp"][..],
            &["server", "init"],
            &["server", "invite", "-o", "invite"],
            &["server", "revoke", "id"],
            &["server", "health"],
            &["server", "run"],
            &["server", "discover"],
            &["device", "discover"],
            &["device", "--local", "add", "Tree", "--id", "fir"],
            &[
                "device",
                "assign",
                "fir",
                "--show",
                "show.json",
                "--follow-playlist",
            ],
            &["device", "--server", "profile", "assign", "fir", "revision"],
            &["device", "refresh", "fir", "--profile", "profile"],
        ] {
            Cli::try_parse_from(["meowlights"].into_iter().chain(args.iter().copied())).unwrap();
        }
    }

    #[test]
    fn device_flags_require_an_unambiguous_destination() {
        for args in [
            &["server", "run", "--discovery-address", "192.168.1.1"][..],
            &["server", "run", "--discovery-fixture", "2000,3000,4000"],
            &["device", "discover", "--discovery-fixture", "2000,80,4000"],
            &["device", "assign", "fir"],
            &["device", "assign", "fir", "revision", "--show", "file"],
            &["device", "--profile", "p", "list", "--local"],
            &["device", "--state", "s", "discover", "--server", "p"],
            &["device", "--server", "p", "assign", "fir", "--show", "file"],
            &[
                "device",
                "--profile",
                "p",
                "discover",
                "--discovery-fixture",
                "2000,3000,4000",
            ],
            &[
                "device",
                "add",
                "Tree",
                "--id",
                "fir",
                "--profile",
                "p",
                "--address",
                "192.168.1.1",
            ],
            &["device", "assign", "fir", "--show", "file", "--server", "p"],
        ] {
            if let Ok(cli) =
                Cli::try_parse_from(["meowlights"].into_iter().chain(args.iter().copied()))
            {
                assert!(
                    matches!(cli.command, Action::Device(device) if device.validate().is_err()),
                    "accepted {args:?}"
                );
            }
        }
    }

    #[test]
    fn rig_flags_exclude_legacy_output_options() {
        let rig = [
            "meowlights",
            "server",
            "run",
            "--state",
            "state",
            "--rig",
            "rig.json",
        ];
        let server_options = [
            "--fps",
            "24",
            "--metrics-dir",
            "metrics",
            "--metrics-peer",
            "127.0.0.1",
        ];
        assert!(Cli::try_parse_from(rig.into_iter().chain(server_options)).is_ok());
        for conflict in [
            &["--map", "map.json"][..],
            &["--device", "pin.json"],
            &["--allow", "project.json"],
            &["--allow-show", "show.json"],
            &["--follow-playlist"],
            &["--manage-devices"],
        ] {
            let Err(err) = Cli::try_parse_from(rig.into_iter().chain(conflict.iter().copied()))
            else {
                panic!("accepted mutually exclusive flags: {conflict:?}");
            };
            assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn config_server_flags_are_opt_in_and_exclude_other_modes() {
        let run = ["meowlights", "server", "run"];
        let config = ["--config", "meowlights.yaml"];
        assert!(
            Cli::try_parse_from(run.into_iter().chain(config).chain([
                "--read-only",
                "--state",
                "private",
                "--metrics-dir",
                "metrics",
            ]))
            .is_ok()
        );
        assert!(Cli::try_parse_from(run.into_iter().chain(["--read-only"])).is_err());
        for conflict in [
            &["--manage-devices"][..],
            &["--rig", "rig.json"],
            &["--allow", "project.json"],
            &["--allow-show", "show.json"],
            &["--fps", "24"],
            &["--metrics-peer", "127.0.0.1"],
            &["--map", "map.json"],
            &["--device", "pin.json"],
            &["--follow-playlist"],
        ] {
            let Err(err) = Cli::try_parse_from(
                run.into_iter()
                    .chain(config)
                    .chain(conflict.iter().copied()),
            ) else {
                panic!("accepted mutually exclusive flags: {conflict:?}");
            };
            assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
        let init = ["meowlights", "server", "init"];
        assert!(Cli::try_parse_from(init.into_iter().chain(config)).is_ok());
        assert!(
            Cli::try_parse_from(
                init.into_iter()
                    .chain(config)
                    .chain(["--listen", "127.0.0.1:7491"])
            )
            .is_err()
        );
    }

    #[test]
    fn config_commands_require_explicit_edit_fields_and_at_most_one_destination() {
        let base = ["meowlights", "config"];
        for args in [
            &["check"][..],
            &["render", "--playlist", "winter", "--map", "map.json"],
            &["get"],
            &["get", "--config", "meowlights.yaml"],
            &["get", "--profile", "private"],
            &[
                "assign",
                "--id",
                "fir",
                "--playlist",
                "winter",
                "--if-revision",
                "hash",
            ],
            &[
                "set-transition",
                "--playlist",
                "winter",
                "--scene-index",
                "1",
                "--type",
                "cascade",
                "--duration",
                "2s",
                "--feather",
                "0.35",
                "--if-revision",
                "hash",
            ],
        ] {
            Cli::try_parse_from(base.into_iter().chain(args.iter().copied())).unwrap();
        }
        for args in [
            &["get", "--config", "meowlights.yaml", "--profile", "private"][..],
            &["assign", "--id", "fir", "--playlist", "winter"],
            &[
                "set-transition",
                "--playlist",
                "winter",
                "--scene-index",
                "-1",
                "--type",
                "cascade",
                "--if-revision",
                "hash",
            ],
        ] {
            assert!(Cli::try_parse_from(base.into_iter().chain(args.iter().copied())).is_err());
        }
    }

    #[test]
    fn remote_target_stays_exact() {
        let cli = Cli::try_parse_from([
            "meowlights",
            "remote",
            "--profile",
            "profile",
            "--target",
            "fir-west",
            "status",
        ])
        .unwrap();
        assert!(
            matches!(cli.command, Action::Remote { target: Some(id), command: connected::Remote::Status, .. } if id == "fir-west")
        );
    }
}
