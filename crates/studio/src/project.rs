use super::{Prefetch, Prepared, Render, Score, Target, bounded, digest, save, video};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use meowlights_core::{Renderer, Shader, mask};
use meowlights_player::{Snapshot, TransitionAsset};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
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
        bail!("expected .lua or .wasm (optionally with .mask or .shader)")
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
        let path = Path::new(name);
        match TransitionAsset::of(path) {
            Some(TransitionAsset::Mask) => {
                mask(&target.map, path, &bytes)?;
            }
            Some(TransitionAsset::Shader) => {
                let mut shader = Shader::open(&target.map, path, &bytes)?;
                let from = [4, 1, 2, 3].repeat(target.map.leds());
                let mut to = [8, 5, 6, 7].repeat(target.map.leds());
                shader.blend(0.5, &from, &mut to)?;
            }
            None => {
                Renderer::from_asset(&target.map, path, &bytes)?
                    .0
                    .sample(0, 42)?;
            }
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
    pub fn seconds(&self) -> Result<u64> {
        Ok(self
            .playlist
            .as_ref()
            .context("project needs a playlist")?
            .seconds())
    }
    pub fn check_video_budget(&self, fps: u32) -> Result<()> {
        ensure!(
            self.seconds()?.saturating_mul(u64::from(fps)) <= 3600,
            "MCP video limit is 3600 frames; lower fps, shorten the show or use project CLI"
        );
        Ok(())
    }
    pub fn prepare(&self, target: &Target, fps: u32, prefetch: Prefetch) -> Result<Prepared> {
        let revision = digest(&self.canonical()?);
        let score = self.playlist.as_ref().context("project needs a playlist")?;
        let snapshot = Snapshot::from_assets(score, &self.assets()?)?;
        let mut prepared = target.prepare_score(snapshot, fps, prefetch)?;
        prepared.info["revision"] = json!(revision);
        Ok(prepared)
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
            target.render_score(&snapshot, fps)?
        };
        render.info["revision"] = json!(revision);
        Ok(render)
    }
}

/// Immutable project snapshots. Clients pass digests, never directories or paths.
pub struct Workspace {
    root: PathBuf,
}
// Do not rely on last-close semantics: another thread may be spawning a
// subprocess and still hold a duplicate when the next job starts.
struct WriterGuard(fs::File);
impl Drop for WriterGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
fn valid_revision(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn revision_id(name: &str) -> Option<&str> {
    name.strip_suffix(".meow.json")
        .filter(|id| valid_revision(id))
}

impl Workspace {
    pub fn open(root: &Path) -> Result<Self> {
        fs::create_dir_all(root)?;
        Ok(Self {
            root: root.canonicalize()?,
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
                && let Some(id) = entry.file_name().to_str().and_then(revision_id)
            {
                ids.push(id.to_owned());
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }
    pub fn load(&self, id: &str) -> Result<Project> {
        ensure!(valid_revision(id), "expected lowercase revision digest");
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
            if revision_id(name).is_some() && entry.file_type()?.is_file() {
                bytes = bytes.saturating_add(entry.metadata()?.len());
            } else if name.starts_with("preview-") && entry.file_type()?.is_dir() {
                let mut managed = false;
                for file in fs::read_dir(entry.path())? {
                    let file = file?;
                    if matches!(file.file_name().to_str(), Some("sheet.jpg" | "preview.mp4"))
                        && file.file_type()?.is_file()
                    {
                        bytes = bytes.saturating_add(file.metadata()?.len());
                        managed = true;
                    }
                }
                if !managed {
                    continue;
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
    pub fn preview(
        &self,
        target: &Target,
        mut render: Render,
        movie: bool,
    ) -> Result<(Value, Vec<u8>)> {
        let _lock = self.lock()?;
        self.check_capacity(0, 1)?;
        let sheet = video::sheet(&target.map, &render.data)?;
        let dir = tempfile::Builder::new()
            .prefix("preview-")
            .tempdir_in(&self.root)?;
        let jpeg = dir.path().join("sheet.jpg");
        save(&jpeg, &sheet)?;
        render.info["sheet"] = json!(jpeg);
        if movie {
            ensure!(
                render.data.len() / (target.map.leds() * 4) <= 3600,
                "MCP video limit is 3600 frames; lower fps, shorten the show or use project CLI"
            );
            let path = dir.path().join("preview.mp4");
            video::encode(&target.map, &render.data, render.fps, &path)?;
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
    fn workspace_counts_managed_entries_only() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let workspace = Workspace::open(root)?;
        let project = Project::parse(include_bytes!("../../../examples/winter.meow.json"))?;
        fs::write(root.join("draft.meow.json"), b"draft")?;
        fs::create_dir(root.join("preview-notes"))?;
        fs::write(root.join("preview-notes/notes"), b"notes")?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            root.join("draft.meow.json"),
            workspace.path(&"a".repeat(64)),
        )?;
        workspace.check_capacity(512 << 20, 1024)?;
        let revision = workspace.store(&project)?;
        assert_eq!(
            workspace.revisions()?,
            [revision["revision"].as_str().unwrap()]
        );
        let preview = root.join("preview-abc123");
        fs::create_dir(&preview)?;
        fs::write(preview.join("sheet.jpg"), b"x")?;
        let available = (512 << 20) - project.canonical()?.len() as u64 - 1;
        workspace.check_capacity(available, 1022)?;
        assert!(workspace.check_capacity(available + 1, 0).is_err());
        assert!(workspace.check_capacity(0, 1023).is_err());
        assert_eq!(workspace.store(&project)?, revision);
        Ok(())
    }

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
    fn legacy_project_keeps_revision_and_wire_hashes() {
        // Baseline from 0.9 on the built-in layout, at 30 fps.
        let project = Project::parse(include_bytes!("../../../examples/winter.meow.json")).unwrap();
        let render = project
            .render(&Target::open(None).unwrap(), 30, None)
            .unwrap();
        assert_eq!(
            render.info["revision"],
            "505dcb6e25fb82d276d4e2a17ddd90ffd055229d7e1713a1455cc53a07efd1cd"
        );
        assert_eq!(
            render.info["score_sha256"],
            "6cc7c00bc47afe0cc8edc3c58a67d9240f7e697eb0b27b76082f4fadef939829"
        );
        assert_eq!(
            render.info["wire_sha256"],
            "c3f25df50503c46734803b01284c4868c49586eb11f11cb8ca1d6615dc21ea42"
        );
    }
    #[test]
    fn approval_retains_source_identity_and_only_bounded_frame_storage() -> Result<()> {
        let project = Project::parse(include_bytes!("../../../examples/winter.meow.json"))?;
        let target = Target::open(None)?;
        let offline = project.render(&target, 30, None)?;
        let prefetch = Prefetch::from_millis(51)?;
        let prepared = project.prepare(&target, 30, prefetch)?;
        for field in [
            "map_sha256",
            "revision",
            "score_sha256",
            "format",
            "fps",
            "frames",
            "seconds",
            "wire_bytes",
        ] {
            assert_eq!(prepared.info[field], offline.info[field], "{field}");
        }
        for field in ["wire_sha256", "motion", "seam_delta", "lit_fraction"] {
            assert!(prepared.info.get(field).is_none(), "{field}");
        }
        assert_eq!(prepared.info["streaming"], true);
        assert_eq!(prepared.info["prefetch_frames"], 2);
        assert_eq!(prepared.prefetch_frames, 2);
        assert_eq!(
            prepared.frames,
            offline.data.len() / (target.map.leds() * 4)
        );
        assert_eq!(
            prepared.bytes(),
            prepared.snapshot.asset_bytes() + 5 * target.map.leds() * 4
        );
        Ok(())
    }
    #[test]
    fn legacy_wasm_mask_keeps_hashes_and_matches_lua() {
        let target = Target::from_capture(
            br#"{"source":"2d","synthesized":false,"coordinates":[{"x":1,"y":1},{"x":0,"y":0},{"x":1,"y":1}]}"#,
            true,
        ).unwrap();
        // ABI v1 test mask: prepare returns 16; the mask returns [1, 0] at address 128.
        const WASM: &str = "AGFzbQEAAAABCgJgAX8Bf2AAAX8DAwIAAQUDAQABBy0DBm1lbW9yeQIADW1sX3ByZXBhcmVfdjEAABBtbF90cmFuc2l0aW9uX3YxAAEKDAIEAEEQCwUAQYABCwsPAQBBgAELCAAAgD8AAAAA";
        let render = |name: &str, source: &str| {
            let raw = json!({
                "version": 1,
                "effects": {
                    "a.lua":"return function(x,y,z,u,t) return 40*t,10,20,30 end",
                    "b.lua":"return function(x,y,z,u,t) return 100+40*t,50,60,70 end",
                    name: source
                },
                "playlist": {"fade_ms":750,"scenes":[
                    {"file":"a.lua","seconds":1,"transition":{"file":name,"feather":0.5}},
                    {"file":"b.lua","seconds":1}
                ]}
            });
            Project::validate(&target, name, source).unwrap();
            Project::parse(&serde_json::to_vec(&raw).unwrap())
                .unwrap()
                .render(&target, 4, None)
                .unwrap()
        };
        let wasm = render("rise.mask.wasm", WASM);
        let lua = render("rise.mask.lua", "return function(x,y) return 1-y end");
        assert_eq!(
            wasm.info["revision"],
            "bc96e24f79bb7107a0a70a48024d9ca1246a0af63cd2870e8c9a9a548241cf7a"
        );
        assert_eq!(
            wasm.info["wire_sha256"],
            "25c713237eb8c73bdc19a98ed933e97340ec79df9be7c02f78ef78d617c1c0dd"
        );
        assert_ne!(wasm.info["revision"], lua.info["revision"]);
        assert_eq!(wasm.data, lua.data);
    }
    #[test]
    fn legacy_effects_with_new_transition_suffixes_still_render() {
        let target = Target::open(None).unwrap();
        for name in ["aurora.shader.lua", "wave.mask.lua"] {
            let raw = json!({"version":1,"effects":{(name):"return function() return 1,2,3,4 end"},
                "playlist":{"scenes":[{"file":name,"seconds":1}]}});
            let p = Project::parse(&serde_json::to_vec(&raw).unwrap()).unwrap();
            let show = p.render(&target, 4, None).unwrap();
            let preview = p.render(&target, 4, Some((name, 1, 0))).unwrap();
            assert_eq!(show.data, preview.data);
        }
    }
    #[test]
    fn portable_transitions_roundtrip_and_validate() {
        let mut raw = json!({
            "version": 1,
            "effects": {
                "a.lua":"return function() return 1,2,3,4 end",
                "rise.mask.lua":"return function(x,y) return y end",
                "dawn.shader.lua":"return function(x,y,z,u,p,from,to) return from.r,to.g,p*40,to.w end"
            },
            "playlist": {"scenes":[
                {"file":"a.lua","seconds":1,"fade_ms":600,"transition":{"file":"rise.mask.lua","feather":0.25}},
                {"file":"a.lua","seconds":2,"fade_ms":1000,"transition":{"file":"dawn.shader.lua"}},
                {"file":"a.lua","seconds":1,"fade_ms":0},
                {"file":"a.lua","seconds":1}
            ]}
        });
        let parse = |value: &Value| Project::parse(&serde_json::to_vec(value).unwrap());
        let p = parse(&raw).unwrap();
        let canonical = p.canonical().unwrap();
        let again = Project::parse(&canonical).unwrap();
        assert_eq!(again.canonical().unwrap(), canonical);
        assert_eq!(p.seconds().unwrap(), 5);
        let target = Target::open(None).unwrap();
        for name in ["rise.mask.lua", "dawn.shader.lua"] {
            let source = p.source(name).unwrap();
            assert_eq!(
                Project::validate(&target, name, source).unwrap()["sha256"],
                digest(source.as_bytes())
            );
            assert!(p.render(&target, 4, Some((name, 1, 0))).is_err());
        }
        let render = p.render(&target, 4, None).unwrap();
        assert_eq!(render.info["frames"], 20);
        let scenes = &p.describe().unwrap()["playlist"]["scenes"];
        assert_eq!(scenes[1]["transition"], json!({"file":"dawn.shader.lua"}));
        assert_eq!(scenes[2]["fade_ms"], 0);
        assert!(scenes[3].get("fade_ms").is_none());

        for (i, field, invalid) in [
            (0, "transition", json!({"file":"rise.mask.lua"})),
            (0, "transition", json!({"file":"rise.mask.lua","feather":0})),
            (0, "transition", json!({"file":"a.lua","feather":0.5})),
            (
                1,
                "transition",
                json!({"file":"dawn.shader.lua","feather":0.5}),
            ),
            (
                1,
                "transition",
                json!({"file":"dawn.shader.lua","feather":null}),
            ),
            (1, "fade_ms", json!(0)),
            (1, "fade_ms", json!(2001)),
            (2, "file", json!("dawn.shader.lua")),
            (2, "file", json!("rise.mask.lua")),
        ] {
            let old = std::mem::replace(&mut raw["playlist"]["scenes"][i][field], invalid);
            assert!(parse(&raw).is_err(), "{raw}");
            raw["playlist"]["scenes"][i][field] = old;
        }
        raw["playlist"] = Value::Null;
        assert!(parse(&raw).unwrap().seconds().is_err());
    }
    #[test]
    fn shader_validation_runs_at_midpoint() {
        let target = Target::open(None).unwrap();
        for (body, valid) in [
            (
                "if p~=0.5 or from.r==to.r then return nil end return from.r,to.g,0,0",
                true,
            ),
            ("return 0,0,0,1/0", false),
            ("while true do end", false),
        ] {
            let source = format!("return function(x,y,z,u,p,from,to) {body} end");
            assert_eq!(
                Project::validate(&target, "x.shader.lua", &source).is_ok(),
                valid
            );
        }
    }
    #[test]
    fn quota_and_writer_lock_do_not_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let w = Workspace::open(dir.path()).unwrap();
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
        let w = Workspace::open(dir.path()).unwrap();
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
