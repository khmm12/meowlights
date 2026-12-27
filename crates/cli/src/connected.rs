use crate::{device::fixture_ports, paths};
use anyhow::{Result, ensure};
use clap::Subcommand;
use meowlights_connect::{self as connect, Client, Role, Settings};
use meowlights_studio::{Project, bounded, save};
use meowlights_twinkly::discovery::Options;
use serde_json::{Value, json};
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
};

const LOOPBACK: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 7491);

#[derive(Subcommand)]
pub enum Server {
    /// Browse local mDNS advertisements without pairing or trusting any server
    Discover,
    /// Generate an HTTPS identity for a fixed private IPv4 address
    Init {
        #[arg(long)]
        state: Option<PathBuf>,
        /// HTTPS address (defaults to 127.0.0.1:7491 without --config)
        #[arg(long)]
        listen: Option<SocketAddrV4>,
        /// Use the listen address from this YAML configuration
        #[arg(long, value_name = "PATH", conflicts_with = "listen")]
        config: Option<PathBuf>,
    },
    /// Probe the configured HTTPS server with its pinned certificate
    Health {
        #[arg(long)]
        state: Option<PathBuf>,
    },
    /// Create a private one-use invitation valid for ten minutes
    Invite {
        #[arg(long)]
        state: Option<PathBuf>,
        #[arg(long, default_value = "reader", help = "reader, author or operator")]
        role: Role,
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Permanently disable an invitation or paired profile by grant ID
    Revoke {
        #[arg(long)]
        state: Option<PathBuf>,
        id: String,
    },
    /// Run a private HTTPS library and player. New default state listens on loopback
    Run {
        /// Existing server state (omit to use or initialize the platform default)
        #[arg(long)]
        state: Option<PathBuf>,
        /// Load YAML playlists and assignments. Enroll devices locally with `device add --state` first.
        #[arg(long, value_name = "PATH", conflicts_with_all = ["manage_devices", "rig", "allow", "allow_show", "fps", "metrics_peer", "map", "device", "follow_playlist"])]
        config: Option<PathBuf>,
        /// Block API edits even if YAML allows them
        #[arg(long, requires = "config")]
        read_only: bool,
        /// Announce this server by name via mDNS on its private LAN interface
        #[arg(long, value_name = "NAME")]
        advertise: Option<String>,
        /// Allow paired operators to discover, register and assign controllers
        #[arg(long, conflicts_with_all = ["rig", "map", "device", "allow", "allow_show", "follow_playlist"])]
        manage_devices: bool,
        /// Restrict Twinkly discovery to this local IPv4 interface
        #[arg(long, requires = "manage_devices")]
        discovery_interface: Option<Ipv4Addr>,
        /// Query one private Twinkly IPv4 address instead of broadcasting
        #[arg(long, requires = "manage_devices")]
        discovery_address: Option<Ipv4Addr>,
        #[arg(long, hide = true, requires = "manage_devices", value_parser = fixture_ports)]
        discovery_fixture: Option<(u16, u16, u16)>,
        /// Allow GET /metrics from this exact private IPv4 address only
        #[arg(long)]
        metrics_peer: Option<std::net::Ipv4Addr>,
        /// Atomically refresh meowlights.prom in an existing dedicated directory
        #[arg(long)]
        metrics_dir: Option<PathBuf>,
        /// Local rig manifest defining named outputs and their trust policy
        #[arg(long, conflicts_with_all = ["map", "device", "allow", "allow_show", "follow_playlist"])]
        rig: Option<PathBuf>,
        /// Share geometry only with paired clients, never device credentials
        #[arg(long)]
        map: Option<PathBuf>,
        /// Explicitly allow streaming to this pinned Twinkly controller
        #[arg(long, requires = "map")]
        device: Option<PathBuf>,
        /// Trusted local project to compile and permit for playback; repeat as needed
        #[arg(long)]
        allow: Vec<PathBuf>,
        /// Trusted file score (local assets only); repeat to approve additional shows
        #[arg(long)]
        allow_show: Vec<PathBuf>,
        /// Start one local show on a new off -> stable playlist edge, never at boot
        #[arg(long, requires_all = ["device", "allow_show"], conflicts_with = "allow")]
        follow_playlist: bool,
        #[arg(long,default_value_t=30,value_parser=clap::value_parser!(u32).range(1..=60))]
        fps: u32,
    },
}

fn init_path() -> Result<PathBuf> {
    let path = paths::state()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(path)
}

fn config_listen(config: Option<&Path>) -> Result<SocketAddrV4> {
    config.map_or(Ok(LOOPBACK), connect::config::listen)
}

fn default_server(config: Option<&Path>) -> Result<PathBuf> {
    let path = paths::state()?;
    if !path.try_exists()? {
        let listen = config_listen(config)?;
        connect::init(&init_path()?, listen)?;
    }
    Ok(path)
}

impl Server {
    pub fn run(self) -> Result<Value> {
        match self {
            Self::Discover => connect::bonjour::discover(),
            Self::Health { state } => connect::health(&state.map_or_else(paths::state, Ok)?),
            Self::Init {
                state,
                listen,
                config,
            } => {
                let listen = match listen {
                    Some(listen) => listen,
                    None => config_listen(config.as_deref())?,
                };
                connect::init(&state.map_or_else(init_path, Ok)?, listen)
            }
            Self::Invite { state, role, out } => {
                connect::invite(&state.map_or_else(paths::state, Ok)?, role, &out)
            }
            Self::Revoke { state, id } => {
                connect::revoke(&state.map_or_else(paths::state, Ok)?, &id)
            }
            Self::Run {
                state,
                config,
                read_only,
                advertise,
                manage_devices,
                discovery_interface,
                discovery_address,
                discovery_fixture,
                metrics_peer,
                metrics_dir,
                rig,
                map,
                device,
                allow,
                allow_show,
                follow_playlist,
                fps,
            } => {
                let stop = super::shutdown_flag()?;
                connect::run_with_options(
                    Settings {
                        state: state.map_or_else(|| default_server(config.as_deref()), Ok)?,
                        metrics_peer,
                        metrics_dir,
                        rig,
                        map,
                        device,
                        allow,
                        allow_show,
                        follow_playlist,
                        fps,
                    },
                    stop,
                    connect::ServerOptions {
                        config,
                        read_only,
                        advertise,
                        manage_devices,
                        discovery: Options {
                            interface: discovery_interface,
                            address: discovery_address,
                            fixture: discovery_fixture,
                        },
                    },
                )
            }
        }
    }
}
#[derive(Subcommand)]
pub enum Remote {
    /// Read role, current session, output mode and approved revisions
    Status,
    /// List immutable revisions on the server
    List,
    /// Upload a project to the library without running it
    Push { file: PathBuf },
    /// Download a portable project to a new file
    Pull {
        revision: String,
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Start an approved cycle on the exact server instance returned by status
    Play {
        revision: String,
        #[arg(long)]
        instance: String,
    },
    /// Stop a specific playback session
    Stop { session: String },
}
impl Remote {
    pub fn run(self, profile: &Path, target: Option<&str>) -> Result<Value> {
        ensure!(
            target.is_none()
                || matches!(self, Self::Status | Self::Play { .. } | Self::Stop { .. }),
            "--target is only valid for status, play and stop"
        );
        let c = Client::open(profile)?;
        match self {
            Self::Status => c.status(target),
            Self::List => c.list(),
            Self::Push { file } => c.push(&Project::parse(&bounded(&file)?)?),
            Self::Pull { revision, out } => {
                let project = c.pull(&revision)?;
                save(&out, &project.canonical()?)?;
                Ok(json!({"ok":true,"revision":revision,"project":out}))
            }
            Self::Play { revision, instance } => c.play(target, &revision, &instance),
            Self::Stop { session } => c.stop(target, &session),
        }
    }
}
