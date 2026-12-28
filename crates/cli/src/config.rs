use crate::{output::Output, paths};
use anyhow::Result;
use clap::{Args, Subcommand};
use meowlights_client::Client;
use meowlights_config as config;
use meowlights_protocol::{ConfigCommand as Command, Transition};
use meowlights_studio::Target;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Args)]
pub struct Local {
    /// YAML file (defaults to the platform's user configuration directory)
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
}

impl Local {
    fn path(self) -> Result<PathBuf> {
        self.config.map_or_else(paths::config, Ok)
    }
}

#[derive(Args)]
pub struct Destination {
    #[command(flatten)]
    local: Local,
    /// Use a paired operator profile instead of a local YAML file
    #[arg(long, conflicts_with = "config", value_name = "PATH")]
    profile: Option<PathBuf>,
}

impl Destination {
    fn request(self, command: Command) -> Result<Value> {
        match self.profile {
            Some(path) => Client::open(&path)?.config(command),
            None => config::local(&self.local.path()?, command),
        }
    }
}

fn finite_feather(value: &str) -> Result<f64> {
    let value: f64 = value.parse()?;
    anyhow::ensure!(value.is_finite(), "expected a finite feather");
    Ok(value)
}

#[derive(Subcommand)]
pub enum Action {
    /// Validate local YAML and render every playlist offline
    Check {
        #[command(flatten)]
        local: Local,
    },
    /// Render a complete YAML playlist offline using the configured FPS
    Render {
        #[command(flatten)]
        local: Local,
        /// Exact playlist ID (filename without .yaml)
        #[arg(long)]
        playlist: String,
        /// Saved map JSON; defaults to a simulated spruce
        #[arg(long)]
        map: Option<PathBuf>,
        #[command(flatten)]
        output: Output,
    },
    /// Read the configuration and its revision without rendering playlists
    Get {
        #[command(flatten)]
        destination: Destination,
    },
    /// Change an existing device's playlist without starting playback
    Assign {
        #[command(flatten)]
        destination: Destination,
        #[arg(long)]
        id: String,
        #[arg(long)]
        playlist: String,
        /// Configuration revision from config get
        #[arg(long)]
        if_revision: String,
    },
    /// Replace the incoming transition of one scene
    SetTransition {
        #[command(flatten)]
        destination: Destination,
        #[arg(long)]
        playlist: String,
        /// Zero-based index; scene 0 controls the wrap
        #[arg(long)]
        scene_index: usize,
        /// cut, crossfade, or a transition asset ID
        #[arg(long = "type")]
        kind: String,
        /// Transition duration, e.g. 2s or 250ms
        #[arg(long)]
        duration: Option<String>,
        /// Spatial mask feather (not used by shaders or built-in transitions)
        #[arg(long, value_parser = finite_feather)]
        feather: Option<f64>,
        /// Configuration revision from config get
        #[arg(long)]
        if_revision: String,
    },
}

impl Action {
    pub fn run(self) -> Result<Value> {
        match self {
            Self::Check { local } => config::check(&local.path()?),
            Self::Render {
                local,
                playlist,
                map,
                output,
            } => {
                let output = output.plan(None)?;
                let target = Target::open(map.as_deref())?;
                let render = config::render(&local.path()?, &playlist, &target)?;
                output.write(&target.map, &render.data, render.fps, &render.info)?;
                Ok(render.info)
            }
            Self::Get { destination } => destination.request(Command::Get {}),
            Self::Assign {
                destination,
                id,
                playlist,
                if_revision,
            } => destination.request(Command::Assign {
                id,
                playlist,
                if_revision,
            }),
            Self::SetTransition {
                destination,
                playlist,
                scene_index,
                kind,
                duration,
                feather,
                if_revision,
            } => destination.request(Command::SetSceneTransition {
                playlist,
                scene_index,
                transition: Transition {
                    kind,
                    duration,
                    feather,
                },
                if_revision,
            }),
        }
    }
}
