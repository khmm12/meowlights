//! A temporary cut list references scene sources in one immutable approval.
use super::Snapshot;
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{collections::BTreeMap, path::Path};

impl Snapshot {
    // Duplicate uses of one file are fine. Never choose between two files
    // sharing a stem, or expose a path, transition-only asset or recording.
    fn effect_index(&self) -> BTreeMap<&str, Option<&Path>> {
        let mut files = BTreeMap::new();
        for scene in &self.data.score.scenes {
            let file = scene.file.as_path();
            // Approved non-recording sources have already passed Renderer::from_asset
            // (including mixed-case Lua extensions and Wasm detected by magic).
            if scene.fps.is_none()
                && let Some(name) = file.file_stem().and_then(|s| s.to_str())
                && !name.contains(['/', '\\'])
            {
                let entry = files.entry(name).or_insert(Some(file));
                if *entry != Some(file) {
                    *entry = None;
                }
            }
        }
        files
    }

    pub fn effect_names(&self) -> Vec<&str> {
        self.effect_index()
            .into_iter()
            .filter_map(|(name, file)| file.map(|_| name))
            .collect()
    }

    /// Each cue is (exact stem, seconds, resolved seed). No filesystem reads.
    pub fn audition(&self, cues: &[(&str, u32, u32)]) -> Result<Self> {
        ensure!((1..=16).contains(&cues.len()), "expected 1..16 effects");
        let index = self.effect_index();
        let mut scenes = Vec::with_capacity(cues.len());
        for &(name, seconds, seed) in cues {
            let file = index
                .get(name)
                .copied()
                .flatten()
                .context("unknown or ambiguous effect")?;
            scenes.push(json!({"file":file, "seconds":seconds, "seed":seed}));
        }
        let raw = serde_json::to_vec(&json!({"scenes":scenes}))?;
        Self::resolve(&raw, |path, budget| {
            let asset = self
                .data
                .assets
                .get(path)
                .context("missing approved asset")?;
            ensure!(asset.len() <= budget, "asset budget exceeded");
            Ok(asset.to_vec())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unambiguous_scene_stems_are_addressable() -> Result<()> {
        let source = Snapshot::resolve(
            br#"{"scenes":[
            {"file":"a/wave.lua","seconds":1}, {"file":"b/wave.lua","seconds":1},
            {"file":"a/lamp.LUA","seconds":1}, {"file":"a/lamp.LUA","seconds":1},
            {"file":"film.wrgb","seconds":1,"layout":"fixture","fps":12}
        ]}"#,
            |_, _| Ok(vec![42]),
        )?;
        assert_eq!(source.effect_names(), ["lamp"]);
        for name in ["wave", "a/lamp", "lamp.lua", "film", "../lamp"] {
            assert!(source.audition(&[(name, 1, 0)]).is_err());
        }
        let list = source.audition(&[("lamp", 1, 42), ("lamp", 2, 0)])?;
        assert_eq!(list.seconds(), 3);
        assert_eq!(list.asset_bytes(), 1);
        Ok(())
    }
}
