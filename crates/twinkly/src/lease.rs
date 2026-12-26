//! One local writer per controller, regardless of the path to its profile.
//! Keep the locked inode stable; truncation invalidates the previous ticket.
use crate::Target;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) struct Lease(File);
#[derive(Serialize, Deserialize)]
struct Pending {
    binding: String,
    ticket: String,
    created: u64,
}
fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
impl Lease {
    pub fn acquire(target: &Target) -> Result<Self> {
        let dir = std::env::home_dir()
            .context("missing user home for device lock")?
            .join(".meowlights");
        fs::create_dir_all(&dir)?;
        let key = Sha256::digest(target.uid.as_bytes());
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(dir.join(format!("{key:x}.lock")))?;
        file.try_lock()
            .context("device is busy; stop the other local player or upload first")?;
        Ok(Self(file))
    }
    pub fn clear(&mut self) -> Result<()> {
        self.0.set_len(0)?;
        self.0.rewind()?;
        self.0.sync_all()?;
        Ok(())
    }
    pub fn issue(&mut self, binding: &str) -> Result<String> {
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|_| anyhow::anyhow!("no OS randomness"))?;
        let ticket = format!("{:x}", Sha256::digest(random));
        let record = Pending {
            binding: binding.to_owned(),
            ticket: ticket.clone(),
            created: now()?,
        };
        self.0.write_all(&serde_json::to_vec(&record)?)?;
        self.0.sync_all()?;
        Ok(ticket)
    }
    pub fn consume(&mut self, ticket: &str, binding: &str) -> Result<()> {
        let mut data = Vec::new();
        (&self.0).take(1024).read_to_end(&mut data)?;
        let pending: Pending = serde_json::from_slice(&data).context("no pending plan; re-plan")?;
        ensure!(
            pending.ticket == ticket
                && pending.binding == binding
                && now()?
                    .checked_sub(pending.created)
                    .is_some_and(|age| age < 600),
            "approval expired or plan changed; re-plan"
        );
        self.clear()
    }
}
