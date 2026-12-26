use anyhow::{Result, ensure};
use clap::Subcommand;
use meowlights_connect::{self as connect, Client, Role, Settings};
use meowlights_studio::{Project, bounded, save};
use serde_json::{Value, json};
use std::{
    net::SocketAddrV4,
    path::{Path, PathBuf},
};

#[derive(Subcommand)]
pub enum Server {
    /// Generate an HTTPS identity for a fixed private IPv4 address
    Init {
        #[arg(long)]
        state: PathBuf,
        #[arg(long, default_value = "127.0.0.1:7491")]
        listen: SocketAddrV4,
    },
    /// Probe the configured HTTPS server with its pinned certificate
    Health {
        #[arg(long)]
        state: PathBuf,
    },
    /// Create a private one-use invitation valid for ten minutes
    Invite {
        #[arg(long)]
        state: PathBuf,
        #[arg(long, default_value = "reader", help = "reader, author or operator")]
        role: Role,
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Permanently disable an invitation or paired profile by grant ID
    Revoke {
        #[arg(long)]
        state: PathBuf,
        id: String,
    },
    /// Run a private HTTPS library and player. Simulated playback unless --device is set
    Run {
        #[arg(long)]
        state: PathBuf,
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
impl Server {
    pub fn run(self) -> Result<Value> {
        match self {
            Self::Health { state } => connect::health(&state),
            Self::Init { state, listen } => connect::init(&state, listen),
            Self::Invite { state, role, out } => connect::invite(&state, role, &out),
            Self::Revoke { state, id } => connect::revoke(&state, &id),
            Self::Run {
                state,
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
                connect::run(
                    Settings {
                        state,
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
