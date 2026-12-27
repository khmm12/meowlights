use anyhow::{Result, ensure};
use clap::Subcommand;
use meowlights_client::Client;
use meowlights_studio::{Project, bounded, save};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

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
