use crate::{device::fixture_ports, paths};
use anyhow::{Result, ensure};
use clap::Subcommand;
use meowlights_protocol::Role;
use meowlights_server::{self as server, Settings};
use meowlights_twinkly::discovery::Options;
use serde_json::Value;
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
};

const LOOPBACK: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 7491);

#[derive(Subcommand)]
pub enum Server {
    /// Browse local mDNS advertisements without pairing or trusting any server
    Discover,
    /// Initialize an HTTP server for a trusted network, or use --tls
    Init {
        #[arg(long)]
        state: Option<PathBuf>,
        /// IPv4 bind address (defaults to 127.0.0.1:7491 without --config)
        #[arg(long)]
        listen: Option<SocketAddrV4>,
        /// Concrete address for invitations and health (wildcard defaults to loopback)
        #[arg(long)]
        endpoint: Option<SocketAddrV4>,
        /// Use pinned HTTPS. Without this flag HTTP transmits tokens in cleartext
        #[arg(long)]
        tls: bool,
        /// Use the listen address from this YAML configuration
        #[arg(long, value_name = "PATH", conflicts_with = "listen")]
        config: Option<PathBuf>,
    },
    /// Probe the configured client endpoint
    Health {
        #[arg(long)]
        state: Option<PathBuf>,
    },
    /// Create a private one-use invitation valid for ten minutes
    Invite {
        #[arg(long)]
        state: Option<PathBuf>,
        #[arg(
            long,
            default_value = "reader",
            help = "reader, author, operator or lights"
        )]
        role: Role,
        /// Exact Twinkly UID (not a target name); repeat for each light. Requires TLS and --role lights.
        #[arg(long, value_name = "UID", required_if_eq("role", "lights"))]
        uid: Vec<String>,
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Permanently disable an invitation or paired profile by grant ID
    Revoke {
        #[arg(long)]
        state: Option<PathBuf>,
        id: String,
    },
    /// Run a private HTTP(S) library and player. New default state listens on loopback
    Run {
        /// Existing server state (omit to use or initialize the platform default)
        #[arg(long)]
        state: Option<PathBuf>,
        /// Load YAML playlists and assignments. Enroll devices locally with `device add --state` first.
        #[arg(long, value_name = "PATH", conflicts_with_all = ["manage_devices", "rig", "allow", "allow_show", "fps", "metrics", "map", "device", "follow_playlist"])]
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
        /// Expose unauthenticated GET /metrics on the server socket
        #[arg(long)]
        metrics: bool,
        /// Local rig manifest defining named outputs and their trust policy
        #[arg(long, conflicts_with_all = ["map", "device", "allow", "allow_show", "follow_playlist"])]
        rig: Option<PathBuf>,
        /// Share geometry only with paired clients, never device credentials
        #[arg(long)]
        map: Option<PathBuf>,
        /// Explicitly allow streaming to this pinned Twinkly controller
        #[arg(long, requires = "map")]
        device: Option<PathBuf>,
        /// Trusted local project to smoke-test and approve for streaming; repeat as needed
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
    config.map_or(Ok(LOOPBACK), meowlights_config::listen)
}

fn default_server(config: Option<&Path>) -> Result<PathBuf> {
    let path = paths::state()?;
    if !path.try_exists()? {
        let listen = config_listen(config)?;
        server::init(&init_path()?, listen, None, false)?;
    }
    Ok(path)
}

impl Server {
    pub fn run(self) -> Result<Value> {
        match self {
            Self::Discover => server::bonjour::discover(),
            Self::Health { state } => {
                let state = state.map_or_else(paths::state, Ok)?;
                meowlights_client::health(&server::endpoint(&state)?)
            }
            Self::Init {
                state,
                listen,
                endpoint,
                tls,
                config,
            } => {
                let listen = match listen {
                    Some(listen) => listen,
                    None => config_listen(config.as_deref())?,
                };
                server::init(&state.map_or_else(init_path, Ok)?, listen, endpoint, tls)
            }
            Self::Invite {
                state,
                role,
                uid,
                out,
            } => {
                if role == Role::Lights {
                    server::invite_lights(&state.map_or_else(paths::state, Ok)?, uid, &out)
                } else {
                    ensure!(uid.is_empty(), "--uid requires --role lights");
                    server::invite(&state.map_or_else(paths::state, Ok)?, role, &out)
                }
            }
            Self::Revoke { state, id } => {
                server::revoke(&state.map_or_else(paths::state, Ok)?, &id)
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
                metrics,
                rig,
                map,
                device,
                allow,
                allow_show,
                follow_playlist,
                fps,
            } => {
                let stop = super::shutdown_flag()?;
                server::run_with_options(
                    Settings {
                        state: state.map_or_else(|| default_server(config.as_deref()), Ok)?,
                        metrics,
                        rig,
                        map,
                        device,
                        allow,
                        allow_show,
                        follow_playlist,
                        fps,
                    },
                    stop,
                    server::ServerOptions {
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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn invite(args: &[&str]) -> Result<Server> {
        let cli = crate::Cli::try_parse_from(
            ["meowlights", "server", "invite"]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        let crate::Action::Server { command } = cli.command else {
            unreachable!("parsed server command");
        };
        Ok(command)
    }

    #[test]
    fn lights_invite_cli_requires_uid_and_accepts_repeated_uids() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("state");
        let out = root.path().join("invite.json");
        let files = [
            "--state",
            state.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ];
        assert!(invite(&[files.as_slice(), &["--role", "lights"]].concat()).is_err());
        let err = invite(&[files.as_slice(), &["--uid", "UID-a"]].concat())?
            .run()
            .unwrap_err();
        assert_eq!(err.to_string(), "--uid requires --role lights");
        assert!(!out.exists());

        server::init(&state, LOOPBACK, None, true)?;
        let args = [
            files.as_slice(),
            &["--role", "lights", "--uid", "UID-a", "--uid", "UID-b"],
        ]
        .concat();
        let result = invite(&args)?.run()?;
        assert_eq!(result["role"], "lights");
        let credential: meowlights_protocol::Credential =
            serde_json::from_slice(&std::fs::read(out)?)?;
        assert_eq!(result["id"], credential.id);
        assert!(credential.endpoint.certificate.is_some());
        Ok(())
    }
}
