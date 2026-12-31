//! One local writer per controller, regardless of the path to its profile.
//! Keep the locked inode stable; truncation invalidates the previous ticket.
use crate::Target;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{ErrorKind, Read, Seek, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) struct Lease(File);

impl Lease {
    pub fn acquire(target: &Target) -> Result<Self> {
        Self::acquire_at(&controllers_dir()?, &target.uid)
    }

    fn acquire_at(dir: &Path, uid: &str) -> Result<Self> {
        private_dir(dir)?;
        let path = dir.join(format!("{:x}.lock", Sha256::digest(uid.as_bytes())));
        match fs::symlink_metadata(&path) {
            Ok(meta) => ensure!(meta.is_file(), "invalid controller lock file"),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err).context("cannot check controller lock file"),
        }
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts
            .open(path)
            .context("cannot open controller lock file")?;
        match file.try_lock() {
            Ok(()) => Ok(Self(file)),
            Err(TryLockError::WouldBlock) => {
                bail!("device is busy; stop the other local player or upload first")
            }
            Err(TryLockError::Error(err)) => Err(err).context("cannot lock controller file"),
        }
    }

    fn replace(&mut self, data: &[u8]) -> Result<()> {
        self.0.set_len(0)?;
        self.0.rewind()?;
        self.0.write_all(data)?;
        self.0.sync_all()?;
        Ok(())
    }

    fn read_record(&mut self) -> Result<Vec<u8>> {
        self.0.rewind()?;
        let mut data = Vec::new();
        (&self.0).take(1024).read_to_end(&mut data)?;
        Ok(data)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Serialize, Deserialize)]
struct Pending {
    binding: String,
    // Reject outstanding tickets from before the single-lock migration.
    #[serde(rename = "approval_v1")]
    ticket: String,
    created: u64,
}

/// Optional shared storage root for all commands in an installation.
pub fn data_root() -> Result<Option<PathBuf>> {
    let root = std::env::var_os("MEOWLIGHTS_DATA_DIR").map(PathBuf::from);
    ensure!(
        root.as_ref().is_none_or(|p| p.is_absolute()),
        "MEOWLIGHTS_DATA_DIR must be an absolute path"
    );
    Ok(root)
}

// Store the approval on the same inode as the lock, not in a runtime directory.
// Unlike app data and server state, a lock's location must not change when a
// shell and a service use different XDG variables for the same home.
fn controllers_dir() -> Result<PathBuf> {
    if let Some(root) = data_root()? {
        return Ok(root.join("controllers"));
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let root = std::env::home_dir()
        .context("missing user home for device lock")?
        .join(".local/state");
    #[cfg(any(windows, target_os = "macos"))]
    let root = directories::BaseDirs::new()
        .context("missing user state directory for device lock")?
        .data_local_dir()
        .to_owned();
    ensure!(
        root.is_absolute(),
        "expected an absolute user state directory"
    );
    Ok(root.join("meowlights/controllers"))
}

fn private_dir(dir: &Path) -> Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .context("cannot create controller lock directory")?;
    let meta = fs::symlink_metadata(dir).context("cannot check controller lock directory")?;
    ensure!(meta.is_dir(), "invalid controller lock directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "controller lock directory must be private (mode 0700)"
        );
    }
    Ok(())
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
impl super::Controller {
    /// Read only the identity, without opening a session or claiming the device.
    pub fn pinned_uid(bytes: &[u8], count: usize) -> Result<String> {
        Ok(Target::parse(bytes, count)?.uid)
    }

    /// Reject conflicting pins across the installation before any login, lock or write.
    pub fn validate_set<'a>(pins: impl IntoIterator<Item = (&'a [u8], usize)>) -> Result<()> {
        use std::collections::HashSet;
        let mut identities = HashSet::new();
        let mut http = HashSet::new();
        let mut udp = HashSet::new();
        for (bytes, count) in pins {
            let pin = Target::parse(bytes, count)?;
            ensure!(
                identities.insert(pin.uid)
                    && http.insert((pin.ip, pin.http_port))
                    && udp.insert((pin.ip, pin.udp_port)),
                "duplicate controller identity or endpoint"
            );
        }
        Ok(())
    }
}

impl Lease {
    pub fn clear(&mut self) -> Result<()> {
        self.replace(b"")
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
        self.replace(&serde_json::to_vec(&record)?)?;
        Ok(ticket)
    }

    pub fn consume(&mut self, ticket: &str, binding: &str) -> Result<()> {
        let pending: Pending =
            serde_json::from_slice(&self.read_record()?).context("no pending plan; re-plan")?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Controller;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Result<Self> {
            let mut random = [0; 16];
            getrandom::fill(&mut random).map_err(|_| anyhow::anyhow!("no OS randomness"))?;
            let path =
                std::env::temp_dir().join(format!("meow-lease-{:x}", Sha256::digest(random)));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }

        fn acquire(&self) -> Result<Lease> {
            Lease::acquire_at(&self.0.join("controllers"), "TEST")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn exclusive_per_uid_and_unlocks_even_with_a_retained_handle() -> Result<()> {
        let dir = Fixture::new()?;
        let mut held = dir.acquire()?;
        held.replace(b"pending")?;
        assert!(dir.acquire().err().unwrap().to_string().contains("busy"));
        assert_eq!(held.read_record()?, b"pending");
        assert!(Lease::acquire_at(&dir.0.join("controllers"), "OTHER").is_ok());
        // On Unix a retained duplicate could keep a flock held on guard drop.
        let _retained = held.0.try_clone()?;
        drop(held);
        assert_eq!(dir.acquire()?.read_record()?, b"pending");
        Ok(())
    }

    #[test]
    fn plans_are_bound_and_one_shot_or_invalidated_by_takeover() -> Result<()> {
        let dir = Fixture::new()?;
        let interrupted = dir.acquire()?.issue("binding")?;
        dir.acquire()?.clear()?;
        assert!(dir.acquire()?.consume(&interrupted, "binding").is_err());

        let fresh = dir.acquire()?.issue("binding")?;
        assert!(dir.acquire()?.consume(&fresh, "changed").is_err());
        dir.acquire()?.consume(&fresh, "binding")?;
        assert!(dir.acquire()?.consume(&fresh, "binding").is_err());
        Ok(())
    }

    #[test]
    fn pending_plans_from_before_the_upgrade_require_replanning() -> Result<()> {
        let dir = Fixture::new()?;
        let mut lease = dir.acquire()?;
        let mut pending =
            serde_json::json!({"binding": "binding", "ticket": "old", "created": now()?});
        lease.replace(&serde_json::to_vec(&pending)?)?;
        assert!(lease.consume("old", "binding").is_err());
        pending["legacy"] = false.into();
        lease.replace(&serde_json::to_vec(&pending)?)?;
        assert!(lease.consume("old", "binding").is_err());
        Ok(())
    }

    #[test]
    fn identity_and_transport_endpoints_must_each_be_unique() {
        let pin = |uid: &str, http: u16, udp: u16| {
            serde_json::json!({"ip":"127.0.0.1", "uid":uid, "code":"fixture",
                "fw":"test", "playlist":"p", "count":2, "http_port":http, "udp_port":udp})
            .to_string()
        };
        let a = pin("a", 4000, 5000);
        let valid =
            |b: String| Controller::validate_set([(a.as_bytes(), 2), (b.as_bytes(), 2)]).is_ok();
        assert!(valid(pin("b", 4001, 5001)));
        assert!(!valid(pin("a", 4001, 5001)));
        assert!(!valid(pin("b", 4000, 5001)));
        assert!(!valid(pin("b", 4001, 5000)));
    }
}
