//! Check all destinations before rendering. Stage files beside their destinations
//! so encoding or export preparation cannot leave a half-finished set.
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use meowlights_core::Layout;
use meowlights_studio::{parent, video};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    io::{ErrorKind, Write},
    path::PathBuf,
};
use tempfile::NamedTempFile;

#[derive(Args)]
pub struct Output {
    /// Encode a fixed-camera MP4 to a new file
    #[arg(long)]
    pub preview: Option<PathBuf>,
    /// Export wire frames and a manifest to a new directory
    #[arg(long)]
    pub export: Option<PathBuf>,
}

pub struct Plan {
    output: Output,
    sheet: Option<PathBuf>,
}

impl Output {
    pub fn plan(self, sheet: Option<PathBuf>) -> Result<Plan> {
        let mut destinations = BTreeSet::new();
        for path in self.preview.iter().chain(&sheet).chain(&self.export) {
            match path.symlink_metadata() {
                Ok(_) => bail!("output exists: {}", path.display()),
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(e) => return Err(e).with_context(|| path.display().to_string()),
            }
            let dir = parent(path).canonicalize().with_context(|| {
                format!("cannot resolve output directory for {}", path.display())
            })?;
            let name = path.file_name().context("missing output name")?;
            ensure!(
                dir.is_dir() && destinations.insert(dir.join(name)),
                "expected separate new output paths in existing directories: {}",
                path.display()
            );
        }
        Ok(Plan {
            output: self,
            sheet,
        })
    }
}

impl Plan {
    pub fn write(self, map: &Layout, data: &[u8], fps: u32, info: &Value) -> Result<()> {
        let mut staged = Vec::new();
        if let Some(path) = self.output.preview {
            let video = video::prepare(map, data, fps, &path)?;
            staged.push((path, video));
        }
        if let Some(path) = self.sheet {
            let mut file = NamedTempFile::new_in(parent(&path))?;
            file.write_all(&video::sheet(map, data)?)?;
            staged.push((path, file));
        }

        // Export stages its own directory. From here on, a competing writer
        // can still win a name. Never unlink a path that may have changed hands.
        let mut published = Vec::new();
        if let Some(path) = self.output.export {
            super::export::write(&path, info, data, map.leds() * 4, fps)
                .with_context(|| format!("export failed at {}", path.display()))?;
            published.push(path);
        }
        for (path, file) in staged {
            file.persist_noclobber(&path)
                .map_err(|e| e.error)
                .with_context(|| {
                    format!(
                        "cannot publish {}; already published: {published:?}",
                        path.display()
                    )
                })?;
            published.push(path);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn late_collision_preserves_competing_writer_and_reports_export() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let sheet = dir.path().join("sheet.jpg");
        let export = dir.path().join("frames");
        let plan = Output {
            preview: None,
            export: Some(export.clone()),
        }
        .plan(Some(sheet.clone()))?;
        fs::write(&sheet, b"other writer")?;
        let map = Layout::parse(meowlights_studio::DEMO)?;
        let error = plan
            .write(&map, &vec![0; map.leds() * 4], 1, &Value::Null)
            .unwrap_err();
        assert!(error.to_string().contains("already published"));
        assert!(error.to_string().contains("frames"));
        assert!(export.join("manifest.json").is_file());
        assert_eq!(fs::read(sheet)?, b"other writer");
        assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        Ok(())
    }
}
