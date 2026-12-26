use anyhow::Result;
use serde_json::Value;
use std::{
    fs,
    io::{BufWriter, Write},
    path::Path,
};

/// xled_plus text interchange. Only the binary stream goes on the wire.
pub fn write(out: &Path, report: &Value, wire: &[u8], stride: usize, fps: u32) -> Result<()> {
    let temp = tempfile::Builder::new()
        .prefix(".meowlights-")
        .tempdir_in(super::parent(out))?;
    let dir = temp.path();
    fs::write(dir.join("movie.wrgb"), wire)?;
    let mut file = BufWriter::new(fs::File::create(dir.join("movie.xled"))?);
    writeln!(file, "{} {} 4 {}", wire.len() / stride, stride / 4, fps)?;
    let digits = b"0123456789abcdef";
    let mut row = vec![b'\n'; stride * 2 + 1];
    for pixels in wire.chunks_exact(stride) {
        for (i, &v) in pixels.iter().enumerate() {
            row[2 * i] = digits[(v >> 4) as usize];
            row[2 * i + 1] = digits[(v & 15) as usize];
        }
        file.write_all(&row)?;
    }
    file.flush()?;
    drop(file);
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec_pretty(report)?,
    )?;
    publish(dir, out)
}

#[cfg(target_os = "linux")]
fn publish(dir: &Path, out: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, dir, CWD, out, RenameFlags::NOREPLACE)?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn publish(dir: &Path, out: &Path) -> Result<()> {
    // Reserve the name exclusively. The manifest is the completion marker.
    fs::create_dir(out)?;
    for name in ["movie.wrgb", "movie.xled", "manifest.json"] {
        fs::rename(dir.join(name), out.join(name))?;
    }
    Ok(())
}
