//! Read a bounded set of ordinary files. Hash keys and bytes (including comments)
//! so an edit cannot silently approve another editor's change to a dependency.
use super::{Command, Installation, Root, document, valid_target};
use anyhow::{Context, Result, ensure};
use meowlights_studio::parent;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;

const YAML_LIMIT: usize = 256 << 10;
type Files = BTreeMap<String, Vec<u8>>;
pub struct Tree {
    pub(super) main: Vec<u8>,
    pub(super) playlists: Files,
    pub(super) assets: Files,
}
fn read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= limit as u64,
        "expected regular file <= {limit} bytes: {}",
        path.display()
    );
    let mut buf = Vec::new();
    File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut buf)?;
    ensure!(buf.len() <= limit, "file grew while reading");
    Ok(buf)
}
pub(super) fn root(path: &Path) -> Result<Root> {
    Root::parse(&read(path, YAML_LIMIT)?)
}
impl Tree {
    /// Parse only the startup policy and bindings, before compiling any effects.
    pub fn root(&self) -> Result<Root> {
        Root::parse(&self.main)
    }
    pub fn read(path: &Path) -> Result<Self> {
        let mut tree = Self {
            main: read(path, YAML_LIMIT)?,
            playlists: Files::new(),
            assets: Files::new(),
        };
        let mut budget = 32usize << 20;
        let mut docs = 1usize << 20;
        for folder in [
            "playlists",
            "effects",
            "transitions",
            "recordings",
            "layouts",
        ] {
            let dir = parent(path).join(folder);
            match dir.symlink_metadata() {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                m => ensure!(m?.is_dir(), "{folder} must be a directory, not a symlink"),
            }
            for item in fs::read_dir(dir)? {
                let file = item?.path();
                let name = file
                    .file_name()
                    .and_then(|s| s.to_str())
                    .context("non-UTF8 file name")?;
                if name.starts_with('.') {
                    continue;
                }
                if folder == "playlists" {
                    let Some(id) = name.strip_suffix(".yaml") else {
                        continue;
                    };
                    ensure!(
                        valid_target(id) && tree.playlists.len() < 64,
                        "invalid playlist ID or more than 64 playlists: {id}"
                    );
                    let data = read(&file, YAML_LIMIT.min(docs))?;
                    docs -= data.len();
                    tree.playlists.insert(id.into(), data);
                } else if match folder {
                    "recordings" => name.ends_with(".wrgb"),
                    "layouts" => name.ends_with(".json"),
                    _ => name.ends_with(".lua") || name.ends_with(".wasm"),
                } {
                    ensure!(tree.assets.len() < 512, "too many assets");
                    let data = read(&file, (8 << 20).min(budget))?;
                    budget -= data.len();
                    tree.assets.insert(format!("{folder}/{name}"), data);
                }
            }
        }
        Ok(tree)
    }
    pub fn code_hash(&self) -> String {
        hash(&self.assets)
    }
    pub fn revision(&self) -> String {
        let mut h = Sha256::new();
        h.update(Sha256::digest(&self.main));
        h.update(hash(&self.playlists));
        h.update(self.code_hash());
        format!("{:x}", h.finalize())
    }
}
fn hash(files: &Files) -> String {
    let mut h = Sha256::new();
    for (name, data) in files {
        h.update((name.len() as u64).to_le_bytes());
        h.update(name.as_bytes());
        h.update((data.len() as u64).to_le_bytes());
        h.update(data);
    }
    format!("{:x}", h.finalize())
}
struct Writer(File);
impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
fn writer(path: &Path) -> Result<Writer> {
    let lock = parent(path).join(".meowlights.lock");
    match lock.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        m => ensure!(m?.is_file(), "invalid writer lock"),
    }
    let f = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock)?;
    f.try_lock().context("another config writer is active")?;
    Ok(Writer(f))
}
/// Reads observe and compile the tree. Only edits prepare a candidate.
/// Recheck the original bytes and operator before publishing a single file.
/// Other editors should take the same lock.
pub fn transaction<T>(
    path: &Path,
    cmd: Command,
    observe: impl Fn(&Root),
    prepare: impl FnOnce(&Tree, &Installation) -> Result<T>,
    authorize: impl FnOnce(&T) -> Result<()>,
) -> Result<(Installation, Option<T>)> {
    let mut tree = Tree::read(path)?;
    observe(&tree.root()?);
    let before = Installation::compile(&tree)?;
    if matches!(cmd, Command::Get {}) {
        return Ok((before, None));
    }
    ensure!(!before.root.server.read_only, "read-only configuration");
    let _writer = writer(path)?;
    let (dest, bytes, expected) = match cmd {
        Command::Get {} => unreachable!(),
        Command::Assign {
            id,
            playlist,
            if_revision,
        } => {
            ensure!(
                before.root.devices.contains_key(&id) && before.tracks.contains_key(&playlist),
                "unknown device or playlist"
            );
            tree.main = document::assign(&tree.main, &id, &playlist)?;
            (path.to_owned(), &tree.main, if_revision)
        }
        Command::SetSceneTransition {
            playlist,
            scene_index,
            transition,
            if_revision,
        } => {
            let source = tree
                .playlists
                .get_mut(&playlist)
                .context("unknown playlist")?;
            *source =
                document::transition(source, scene_index, &serde_json::to_value(transition)?)?;
            (
                parent(path)
                    .join("playlists")
                    .join(format!("{playlist}.yaml")),
                &tree.playlists[&playlist],
                if_revision,
            )
        }
    };
    ensure!(before.revision == expected, "stale configuration revision");
    ensure!(
        bytes.len() <= YAML_LIMIT
            && tree.playlists.values().map(Vec::len).sum::<usize>() <= 1 << 20,
        "edited YAML exceeds limit"
    );
    drop(before);
    let next = Installation::compile(&tree)?;
    let prepared = prepare(&tree, &next)?;
    let dir = parent(&dest);
    #[cfg(unix)]
    let directory = File::open(dir)?;
    let mut out = NamedTempFile::new_in(dir)?;
    out.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = dest.symlink_metadata()?.permissions().mode() & 0o777;
        out.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
    }
    out.as_file().sync_all()?;
    let current = Tree::read(path)?;
    observe(&current.root()?);
    ensure!(
        current.revision() == expected,
        "configuration changed during edit"
    );
    authorize(&prepared)?;
    out.persist(dest.as_path())?;
    #[cfg(unix)]
    let next = next.record_sync(directory.sync_all());
    Ok((next, Some(prepared)))
}
