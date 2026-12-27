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

pub(crate) struct Lease {
    current: LockedFile,
    legacy: Option<LockedFile>,
}

struct LockedFile(File);

impl LockedFile {
    fn acquire(path: &Path) -> Result<Self> {
        match fs::symlink_metadata(path) {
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

impl Drop for LockedFile {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Serialize, Deserialize)]
struct Pending {
    binding: String,
    ticket: String,
    created: u64,
    legacy: bool,
}

fn legacy_marker(ticket: &str) -> String {
    format!("meowlights/v0.9 {:x}", Sha256::digest(ticket.as_bytes()))
}

// Store the approval on the same inode as the lock, not in a runtime directory.
// Unlike app data and server state, a lock's location must not change when a
// shell and a service use different XDG variables for the same home.
fn controllers_dir(_home: &Path) -> Result<PathBuf> {
    #[cfg(not(any(windows, target_os = "macos")))]
    let root = _home.join(".local/state");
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
    pub fn acquire(target: &Target) -> Result<Self> {
        // Use the same home lookup as older releases for their lock namespace.
        let home = std::env::home_dir()
            .filter(|home| home.is_absolute())
            .context("missing absolute user home for device lock")?;
        Self::acquire_at(
            &controllers_dir(&home)?,
            &home.join(".meowlights"),
            &target.uid,
        )
    }

    fn acquire_at(dir: &Path, legacy_dir: &Path, uid: &str) -> Result<Self> {
        private_dir(dir)?;
        let key = format!("{:x}.lock", Sha256::digest(uid.as_bytes()));
        let current = LockedFile::acquire(&dir.join(&key))?;
        // Keep both locks for the entire lease. If the legacy directory exists,
        // even a controller not yet used by the old binary needs a guard there.
        // Never create the legacy directory: stop/disable older binaries before
        // upgrading a home with no existing guard namespace.
        let legacy = match fs::symlink_metadata(legacy_dir) {
            Ok(_) => Some(LockedFile::acquire(&legacy_dir.join(key))?),
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(err) => return Err(err).context("cannot check legacy controller lock directory"),
        };
        Ok(Self { current, legacy })
    }

    pub fn clear(&mut self) -> Result<()> {
        self.current.replace(b"")?;
        if let Some(legacy) = &mut self.legacy {
            legacy.replace(b"")?;
        }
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
            legacy: self.legacy.is_some(),
        };
        if let Some(legacy) = &mut self.legacy {
            // Legacy owners clear this file before takeover or re-planning. An
            // invalid JSON marker detects that intervention without being mistaken
            // for an approval by an older binary.
            legacy.replace(legacy_marker(&ticket).as_bytes())?;
        }
        self.current.replace(&serde_json::to_vec(&record)?)?;
        Ok(ticket)
    }

    pub fn consume(&mut self, ticket: &str, binding: &str) -> Result<()> {
        let pending: Pending = serde_json::from_slice(&self.current.read_record()?)
            .context("no pending plan; re-plan")?;
        ensure!(
            pending.ticket == ticket
                && pending.binding == binding
                && now()?
                    .checked_sub(pending.created)
                    .is_some_and(|age| age < 600),
            "approval expired or plan changed; re-plan"
        );
        ensure!(
            self.legacy.is_some() == pending.legacy
                && match &mut self.legacy {
                    Some(legacy) => legacy.read_record()? == legacy_marker(ticket).as_bytes(),
                    None => true,
                },
            "legacy controller state changed; re-plan"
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
            Lease::acquire_at(&self.0.join("native"), &self.0.join(".meowlights"), "TEST")
        }

        fn legacy(&self) -> Result<PathBuf> {
            let dir = self.0.join(".meowlights");
            fs::create_dir(&dir)?;
            Ok(dir.join(format!("{:x}.lock", Sha256::digest(b"TEST"))))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn existing_legacy_namespace_conflicts_in_both_directions() -> Result<()> {
        let home = Fixture::new()?;
        let legacy = home.legacy()?;
        let mut old = LockedFile::acquire(&legacy)?;
        old.replace(b"old pending")?;
        assert!(home.acquire().err().unwrap().to_string().contains("busy"));
        assert_eq!(old.read_record()?, b"old pending");
        drop(old);
        fs::remove_file(&legacy)?;
        let new = home.acquire()?;
        assert!(legacy.is_file());
        assert!(LockedFile::acquire(&legacy).is_err());
        assert!(home.acquire().is_err());
        // On Unix a retained duplicate could keep a flock held on guard drop.
        let _retained = new.current.0.try_clone()?;
        drop(new);
        assert!(home.acquire().is_ok());
        assert!(LockedFile::acquire(&legacy).is_ok());
        Ok(())
    }

    #[test]
    fn plans_are_one_shot_across_legacy_owners_and_namespace_changes() -> Result<()> {
        let home = Fixture::new()?;
        let old_location = home.0.join(".meowlights");
        let future_legacy = home.acquire()?.issue("binding")?;
        assert!(!old_location.exists());
        let legacy = home.legacy()?;
        assert!(home.acquire()?.consume(&future_legacy, "binding").is_err());

        let interrupted = home.acquire()?.issue("binding")?;
        let mut old = LockedFile::acquire(&legacy)?;
        let marker = old.read_record()?;
        assert!(serde_json::from_slice::<Pending>(&marker).is_err());
        assert_ne!(marker, interrupted.as_bytes());
        old.replace(b"")?;
        drop(old);
        assert!(home.acquire()?.consume(&interrupted, "binding").is_err());

        let fresh = home.acquire()?.issue("binding")?;
        home.acquire()?.consume(&fresh, "binding")?;
        assert!(home.acquire()?.consume(&fresh, "binding").is_err());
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
