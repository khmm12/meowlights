use super::{Render, Score, Target, bounded, digest, save, video};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use meowlights_core::{Renderer, arrival};
use meowlights_player::Snapshot;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// A self-contained, map-independent score. No names are ever opened as paths.
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Project {
    version: u32,
    #[serde(deserialize_with = "unique_assets")]
    effects: BTreeMap<String, String>,
    playlist: Option<Score>,
}
fn unique_assets<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    struct Assets;
    impl<'de> serde::de::Visitor<'de> for Assets {
        type Value = BTreeMap<String, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("unique asset names")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut assets = BTreeMap::new();
            while let Some((name, source)) = map.next_entry()? {
                if assets.insert(name, source).is_some() {
                    return Err(serde::de::Error::custom("duplicate asset name"));
                }
                if assets.len() > 128 {
                    return Err(serde::de::Error::custom("too many assets"));
                }
            }
            Ok(assets)
        }
    }
    d.deserialize_map(Assets)
}
fn decode(name: &str, source: &str) -> Result<Vec<u8>> {
    ensure!(
        (5..=80).contains(&name.len())
            && name.as_bytes()[0].is_ascii_alphanumeric()
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c)),
        "use a flat ASCII asset name"
    );
    if name.ends_with(".lua") {
        ensure!(
            source.len() <= 256 * 1024 && !source.contains('\0'),
            "expected text Lua, <=256 KiB"
        );
        Ok(source.as_bytes().to_vec())
    } else if name.ends_with(".wasm") {
        ensure!(source.len() <= 8 << 20, "module too large");
        let wasm = STANDARD.decode(source).context("expected base64 WASM")?;
        ensure!(wasm.starts_with(b"\0asm"), "expected WASM magic");
        Ok(wasm)
    } else {
        bail!("expected .lua, .wasm or .mask.wasm")
    }
}
impl Project {
    pub fn parse(raw: &[u8]) -> Result<Self> {
        ensure!(raw.len() <= 8 << 20, "project exceeds 8 MiB");
        let p: Self = serde_json::from_slice(raw).context("invalid project")?;
        ensure!(p.version == 1, "unsupported project version");
        p.canonical()?;
        Ok(p)
    }
    fn assets(&self) -> Result<BTreeMap<String, Vec<u8>>> {
        ensure!(
            (1..=128).contains(&self.effects.len()),
            "expected 1..128 assets"
        );
        self.effects
            .iter()
            .map(|(k, v)| Ok((k.clone(), decode(k, v)?)))
            .collect()
    }
    pub fn canonical(&self) -> Result<Vec<u8>> {
        let assets = self.assets()?;
        if let Some(score) = &self.playlist {
            Snapshot::from_assets(score, &assets)?;
        }
        let raw = serde_json::to_vec_pretty(self)?;
        ensure!(raw.len() <= 8 << 20, "project exceeds 8 MiB");
        Ok(raw)
    }
    pub fn describe(&self) -> Result<Value> {
        Ok(
            json!({"revision":digest(&self.canonical()?),"effects":self.effects.keys().collect::<Vec<_>>(),"playlist":self.playlist}),
        )
    }
    pub fn source(&self, name: &str) -> Result<&str> {
        self.effects
            .get(name)
            .map(String::as_str)
            .context("unknown effect")
    }
    pub fn validate(target: &Target, name: &str, source: &str) -> Result<Value> {
        let bytes = decode(name, source)?;
        if name.ends_with(".mask.wasm") {
            arrival(&target.map, &bytes)?;
        } else {
            Renderer::from_asset(&target.map, Path::new(name), &bytes)?
                .0
                .sample(0, 42)?;
        }
        Ok(json!({"ok":true,"name":name,"sha256":digest(&bytes)}))
    }
    pub fn set_effect(&mut self, target: &Target, name: String, source: String) -> Result<()> {
        Self::validate(target, &name, &source)?;
        self.effects.insert(name, source);
        Ok(())
    }
    pub fn set_playlist(&mut self, score: Score) {
        self.playlist = Some(score);
    }
    pub fn check_video_budget(&self, fps: u32) -> Result<()> {
        let seconds = self
            .playlist
            .as_ref()
            .context("project needs a playlist")?
            .seconds();
        ensure!(
            seconds.saturating_mul(u64::from(fps)) <= 3600,
            "MCP video limit is 3600 frames; lower fps, shorten the show or use project CLI"
        );
        Ok(())
    }
    pub fn render(
        &self,
        target: &Target,
        fps: u32,
        effect: Option<(&str, u32, u32)>,
    ) -> Result<Render> {
        let revision = digest(&self.canonical()?);
        let mut render = if let Some((name, seconds, seed)) = effect {
            let code = decode(name, self.source(name)?)?;
            target.effect(Path::new(name), &code, seconds, fps, seed)?
        } else {
            let score = self.playlist.as_ref().context("project needs a playlist")?;
            let snapshot = Snapshot::from_assets(score, &self.assets()?)?;
            let deadline = Instant::now() + Duration::from_secs(60);
            let cycle = snapshot.render(&target.map, fps, || Instant::now() >= deadline)?;
            let mut info = target.info.clone();
            info["score_sha256"] = json!(cycle.fingerprint());
            target.summarize(info, cycle.into_bytes(), fps)
        };
        render.info["revision"] = json!(revision);
        Ok(render)
    }
}

/// Immutable project snapshots. Clients pass digests, never directories or paths.
pub struct Workspace {
    root: PathBuf,
    pub target: Target,
}
// Do not rely on last-close semantics: another thread may be spawning a
// subprocess and still hold a duplicate when the next job starts.
struct WriterGuard(fs::File);
impl Drop for WriterGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
impl Workspace {
    pub fn open(root: &Path, target: Target) -> Result<Self> {
        fs::create_dir_all(root)?;
        Ok(Self {
            root: root.canonicalize()?,
            target,
        })
    }
    pub fn draft(&self, revision: Option<&str>) -> Result<Project> {
        match revision {
            None => Ok(Project {
                version: 1,
                effects: BTreeMap::new(),
                playlist: None,
            }),
            Some(id) => self.load(id),
        }
    }
    fn path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.meow.json"))
    }
    /// List immutable IDs only. Integrity is checked on every load.
    pub fn revisions(&self) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && let Some(id) = entry
                    .file_name()
                    .to_str()
                    .and_then(|n| n.strip_suffix(".meow.json"))
                && id.len() == 64
                && id
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            {
                ids.push(id.to_owned());
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }
    pub fn load(&self, id: &str) -> Result<Project> {
        ensure!(
            id.len() == 64
                && id
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
            "expected lowercase revision digest"
        );
        let path = self.path(id);
        ensure!(
            fs::symlink_metadata(&path)?.is_file(),
            "expected a regular revision"
        );
        let bytes = bounded(&path)?;
        ensure!(digest(&bytes) == id, "revision content mismatch");
        Project::parse(&bytes)
    }
    // Refuse rather than evict a user's work. Count managed entries only;
    // do not follow links or walk unrelated folders in the workspace.
    fn lock(&self) -> Result<WriterGuard> {
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join(".studio.lock"))?;
        file.try_lock().context("workspace busy; retry serially")?;
        Ok(WriterGuard(file))
    }
    fn check_capacity(&self, extra: u64, additional: usize) -> Result<()> {
        let mut bytes = extra;
        let mut count = 0;
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.ends_with(".meow.json") && entry.file_type()?.is_file() {
                bytes = bytes.saturating_add(entry.metadata()?.len());
            } else if name.starts_with("preview-") && entry.file_type()?.is_dir() {
                for file in fs::read_dir(entry.path())? {
                    let file = file?;
                    if file.file_type()?.is_file() {
                        bytes = bytes.saturating_add(file.metadata()?.len());
                    }
                }
            } else {
                continue;
            }
            count += 1;
        }
        ensure!(
            count + additional <= 1024 && bytes <= 512 << 20,
            "workspace full (512 MiB or 1024 entries); archive old work or choose a fresh workspace"
        );
        Ok(())
    }
    pub fn store(&self, p: &Project) -> Result<Value> {
        let bytes = p.canonical()?;
        let id = digest(&bytes);
        let path = self.path(&id);
        let _lock = self.lock()?;
        if path.try_exists()? {
            self.load(&id)?;
        } else {
            self.check_capacity(bytes.len() as u64, 1)?;
            save(&path, &bytes)?;
        }
        let mut info = p.describe()?;
        info["project"] = json!(path);
        Ok(info)
    }
    pub fn preview(&self, mut render: Render, movie: bool) -> Result<(Value, Vec<u8>)> {
        let _lock = self.lock()?;
        self.check_capacity(0, 1)?;
        let sheet = video::sheet(&self.target.map, &render.data)?;
        let dir = tempfile::Builder::new()
            .prefix("preview-")
            .tempdir_in(&self.root)?;
        let jpeg = dir.path().join("sheet.jpg");
        save(&jpeg, &sheet)?;
        render.info["sheet"] = json!(jpeg);
        if movie {
            ensure!(
                render.data.len() / (self.target.map.leds() * 4) <= 3600,
                "MCP video limit is 3600 frames; lower fps, shorten the show or use project CLI"
            );
            let path = dir.path().join("preview.mp4");
            video::encode(&self.target.map, &render.data, render.fps, &path)?;
            render.info["video"] = json!(path);
        }
        self.check_capacity(0, 0)?;
        let _ = dir.keep();
        Ok((render.info, sheet))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_ambiguous_or_unportable_assets() {
        for raw in [
            r#"{"version":1,"effects":{"a.lua":"1","a.lua":"2"}}"#,
            r#"{"version":2,"effects":{"a.lua":"1"}}"#,
            r#"{"version":1,"effects":{"a.lua":"1"},"playlist":{"scenes":[{"file":"a.lua","seconds":1},{"file":"a.lua/.","seconds":1}]}}"#,
            r#"{"version":1,"effects":{"a.lua":"1"},"device":"private"}"#,
        ] {
            assert!(Project::parse(raw.as_bytes()).is_err(), "{raw}");
        }
    }
    #[test]
    fn quota_and_writer_lock_do_not_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let w = Workspace::open(dir.path(), Target::open(None).unwrap()).unwrap();
        let p = Project::parse(
            br#"{"version":1,"effects":{"a.lua":"return function() return 1,2,3,4 end"}}"#,
        )
        .unwrap();
        let first = w.store(&p).unwrap();
        {
            let _guard = w.lock().unwrap();
            assert!(w.store(&p).is_err());
        }
        assert_eq!(first, w.store(&p).unwrap());
        assert!(w.check_capacity(512 << 20, 1).is_err());
        assert!(w.check_capacity(0, 1024).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn release_is_independent_of_other_file_descriptors() {
        let dir = tempfile::tempdir().unwrap();
        let w = Workspace::open(dir.path(), Target::open(None).unwrap()).unwrap();
        let guard = w.lock().unwrap();
        let _other = guard.0.try_clone().unwrap();
        drop(guard);
        assert!(w.lock().is_ok());
    }
    #[test]
    fn reject_long_video_before_sampling() {
        let p=Project::parse(br#"{"version":1,"effects":{"a.lua":"bad"},"playlist":{"scenes":[{"file":"a.lua","seconds":60},{"file":"a.lua","seconds":1}]}}"#).unwrap();
        assert!(p.check_video_budget(60).is_err());
        assert!(p.check_video_budget(30).is_ok());
    }
}
