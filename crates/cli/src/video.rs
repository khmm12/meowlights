//! Fixed camera over actual wire samples, with display-only white balance and glow.
use anyhow::{Context, Result, ensure};
use meowlights_core::Layout;
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
use tempfile::NamedTempFile;
const W: usize = 768;
const H: usize = 864;
struct Lamp {
    index: usize,
    x: usize,
    y: usize,
    gain: f32,
}
fn project(map: &Layout) -> Vec<Lamp> {
    let volume = map.volume();
    map.physical_points()
        .enumerate()
        .map(|(i, [x, y, z, _])| {
            let (a, b) = if volume { (287., 710.) } else { (349., 475.) };
            Lamp {
                index: i * 4,
                x: (384. + x * a).round() as usize,
                y: (432. + (0.5 - y) * b + z * 9.).round() as usize,
                gain: if volume { 0.72 + 0.28 * z } else { 1. },
            }
        })
        .collect()
}
fn paint(rgb: &mut [[u8; 3]], frame: &[u8], points: &[Lamp], brush: &[(isize, f32)]) {
    rgb.fill([5, 9, 18]);
    for lamp in points {
        let i = lamp.index;
        let white = frame[i] as f32;
        let codes = [1., 0.87, 0.65].into_iter().enumerate().map(|(k, f)| {
            230. * lamp.gain
                * ((frame[i + 1 + k] as f32 + white * f) / 330.)
                    .min(1.)
                    .powf(0.78)
        });
        let mut color = [0.; 3];
        for (dst, c) in color.iter_mut().zip(codes) {
            *dst = c;
        }
        for &(offset, gain) in brush {
            let at = (lamp.y * W + lamp.x).wrapping_add_signed(offset);
            for (c, v) in rgb[at].iter_mut().zip(color) {
                *c = c.saturating_add((v * gain).round() as u8);
            }
        }
    }
}
pub fn encode(map: &Layout, data: &[u8], fps: u32, path: &Path) -> Result<()> {
    let lamps = project(map);
    let mut brush = Vec::new();
    for y in -19isize..=19 {
        for x in -19isize..=19 {
            let d = (x * x + y * y) as f32;
            if d <= 361. {
                let weight = 0.8 * (4.5 - d.sqrt()).clamp(0., 1.)
                    + 0.34 * (-d / 47.).exp()
                    + 0.12 * (-d / 161.).exp();
                brush.push((y * W as isize + x, weight));
            }
        }
    }
    let mut pixels = vec![[0u8; 3]; W * H];
    let file = NamedTempFile::new_in(super::parent(path))?;
    let mut proc = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-y",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-s",
            &format!("{W}x{H}"),
            "-r",
            &fps.to_string(),
            "-i",
            "pipe:0",
            "-an",
            "-c:v",
            "libx264",
            "-threads",
            "3",
            "-preset",
            "veryfast",
            "-crf",
            "16",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
        ])
        .arg(file.path())
        .stdin(Stdio::piped())
        .spawn()
        .context("preview requires FFmpeg with libx264 on PATH")?;
    let mut input = proc.stdin.take().context("no FFmpeg stdin")?;
    let result = data.chunks_exact(4 * map.leds()).try_for_each(|frame| {
        paint(&mut pixels, frame, &lamps, &brush);
        input.write_all(pixels.as_flattened())
    });
    drop(input);
    let status = proc.wait()?;
    ensure!(status.success(), "FFmpeg failed: {status}");
    result?;
    file.persist_noclobber(path)?;
    Ok(())
}
