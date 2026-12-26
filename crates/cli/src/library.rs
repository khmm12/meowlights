use crate::bounded;
use anyhow::{Result, ensure};
use clap::{Args, Subcommand};
use meowlights_twinkly::library::{Approval, Bundle, online};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Args)]
pub struct Input {
    /// Local collection JSON, referencing previously exported folders
    recipe: PathBuf,
    #[arg(long)]
    map: PathBuf,
}
impl Input {
    fn load(&self) -> Result<Bundle> {
        let capture = bounded(&self.map)?;
        ensure!(capture != crate::DEMO, "use a saved installation map");
        Bundle::load(&self.recipe, &capture)
    }
}
#[derive(Subcommand)]
pub enum Command {
    /// Estimate from a saved snapshot, or log in and plan against live state
    Plan {
        #[command(flatten)]
        input: Input,
        #[arg(long, required_unless_present = "device", conflicts_with = "device")]
        snapshot: Option<PathBuf>,
        #[arg(long)]
        device: Option<PathBuf>,
    },
    /// Append only approved movies; never clear storage or change power/mode
    Apply {
        #[command(flatten)]
        input: Input,
        #[arg(long)]
        device: PathBuf,
        /// Single-use approval from a live plan, valid for 10 minutes
        #[arg(long)]
        confirm: String,
        /// New local path for original playlist and inventory metadata
        #[arg(long)]
        backup: PathBuf,
        /// Required only when replacing the onboard playlist
        #[arg(long)]
        replace_playlist: bool,
    },
}
impl Command {
    pub fn run(self) -> Result<Value> {
        match self {
            Self::Plan {
                input,
                snapshot,
                device,
            } => {
                let bundle = input.load()?;
                if let Some(p) = snapshot {
                    return bundle.offline(&bounded(&p)?);
                }
                let device = device.expect("clap requires --device without --snapshot");
                online(&bundle, &bounded(&device)?, None)
            }
            Self::Apply {
                input,
                device,
                confirm,
                backup,
                replace_playlist,
            } => {
                ensure!(
                    confirm.len() == 64 && confirm.bytes().all(|c| c.is_ascii_hexdigit()),
                    "invalid approval digest"
                );
                ensure!(!backup.try_exists()?, "backup already exists");
                let bundle = input.load()?;
                online(
                    &bundle,
                    &bounded(&device)?,
                    Some(Approval {
                        digest: &confirm,
                        replace_playlist,
                        backup: &backup,
                    }),
                )
            }
        }
    }
}
