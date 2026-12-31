//! CLI adapter for the shared device registry. Only the local branch can use
//! filesystem paths or configure the scope of controller discovery.
use crate::paths;
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use meowlights_client::Client;
use meowlights_protocol::DeviceCommand as Command;
use meowlights_server::devices;
use meowlights_twinkly::discovery::Options;
use serde_json::Value;
use std::{net::Ipv4Addr, path::PathBuf};

#[derive(Args)]
pub struct Device {
    /// Use local state and this machine's network (default)
    #[arg(long, global = true)]
    local: bool,
    /// Use a paired operator profile and the server's discovery settings instead
    #[arg(long, global = true, visible_alias = "server", value_name = "PATH",
          conflicts_with_all = ["local", "state", "interface", "address", "discovery_fixture"])]
    profile: Option<PathBuf>,
    /// Local server state (defaults to the platform's user state directory)
    #[arg(long, global = true, value_name = "PATH")]
    state: Option<PathBuf>,
    /// Restrict local discovery to this IPv4 interface
    #[arg(long, global = true, value_name = "IP")]
    interface: Option<Ipv4Addr>,
    /// Query one private controller IPv4 address instead of broadcasting
    #[arg(long, global = true, value_name = "IP")]
    address: Option<Ipv4Addr>,
    #[arg(long, global = true, hide = true, value_parser = fixture_ports)]
    discovery_fixture: Option<(u16, u16, u16)>,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Find compatible Twinkly controllers without logging in or registering them
    Discover,
    /// Register a controller by UID or unique exact name, capturing a layout when available
    Add {
        selector: String,
        /// New output ID (lowercase, starting with a letter)
        #[arg(long)]
        id: String,
    },
    /// List registered devices and assignments without scanning the network
    List,
    /// Assign a published playlist revision, or a trusted local file score
    Assign {
        id: String,
        /// Immutable project digest in the server library
        #[arg(required_unless_present = "show")]
        revision: Option<String>,
        /// Trusted file score with local assets instead of a project digest
        #[arg(long, value_name = "PATH", conflicts_with_all = ["revision", "profile"])]
        show: Option<PathBuf>,
        /// Enable automatic playback on a new off-to-playlist transition
        #[arg(long)]
        follow_playlist: bool,
    },
    /// Rediscover a registered controller after its network address changes
    Refresh { id: String },
    /// Adopt a first camera map on an unassigned factory device (local, release the bridge first)
    CaptureLayout {
        id: String,
        /// Check the server's YAML installation for playback assignments by UID
        #[arg(long, required_unless_present = "managed", conflicts_with = "managed")]
        config: Option<PathBuf>,
        /// Confirm this registry is used without a YAML installation
        #[arg(long)]
        managed: bool,
    },
}

pub(super) fn fixture_ports(s: &str) -> Result<(u16, u16, u16), &'static str> {
    const INVALID: &str = "expected UDP,HTTP,STREAM ports in 1024..65535";
    let mut parts = s.split(',');
    let mut next = || parts.next()?.parse::<u16>().ok().filter(|&p| p > 1023);
    let ports = (
        next().ok_or(INVALID)?,
        next().ok_or(INVALID)?,
        next().ok_or(INVALID)?,
    );
    if parts.next().is_some() {
        return Err(INVALID);
    }
    Ok(ports)
}

impl Device {
    // Clap checks conflicts before propagating global values. Repeat the
    // destination check for flags split across the subcommand boundary.
    pub(super) fn validate(&self) -> Result<()> {
        if self.profile.is_some() {
            ensure!(
                !self.local
                    && self.state.is_none()
                    && self.interface.is_none()
                    && self.address.is_none()
                    && self.discovery_fixture.is_none()
                    && !matches!(
                        self.command,
                        Action::Assign { show: Some(_), .. } | Action::CaptureLayout { .. }
                    ),
                "--profile cannot be combined with local state, files or discovery options"
            );
        }
        Ok(())
    }

    pub fn run(self) -> Result<Value> {
        self.validate()?;
        let local_state = || self.state.map_or_else(paths::state, Ok);
        let options = Options {
            interface: self.interface,
            address: self.address,
            fixture: self.discovery_fixture,
        };
        let command = match self.command {
            Action::CaptureLayout { id, config, .. } => {
                return devices::capture_layout(&local_state()?, &options, id, config.as_deref());
            }
            Action::Discover => Command::Discover {},
            Action::List => Command::List {},
            Action::Add { selector, id } => Command::Add { selector, id },
            Action::Refresh { id } => Command::Refresh { id },
            Action::Assign {
                id,
                revision,
                show,
                follow_playlist,
            } => {
                if let Some(path) = show {
                    return devices::assign_show(&local_state()?, &id, &path, follow_playlist);
                }
                Command::Assign {
                    id,
                    revision: revision.context("expected a revision or --show")?,
                    follow_playlist,
                }
            }
        };
        if let Some(path) = self.profile {
            return Client::open(&path)?.devices(command);
        }
        devices::local(&local_state()?, &options, command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_requires_three_nonprivileged_ports() {
        assert_eq!(fixture_ports("1024,12345,65535"), Ok((1024, 12345, 65535)));
        for input in [
            "80",
            "2000,3000",
            "2000,3000,4000,5000",
            "0,3000,4000",
            "2000,1023,4000",
            "2000,3000,65536",
        ] {
            assert!(fixture_ports(input).is_err());
        }
    }
}
