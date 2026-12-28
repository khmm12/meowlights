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
fn brush() -> Vec<(isize, f32)> {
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
    brush
}

/// Eight evenly spaced samples, including the last frame for wrap comparison.
pub fn sheet(map: &Layout, data: &[u8]) -> Result<Vec<u8>> {
    let stride = map.leds() * 4;
    ensure!(
        !data.is_empty() && data.len().is_multiple_of(stride),
        "invalid wire frames"
    );
    let lamps = project(map);
    let brush = brush();
    let mut pixels = vec![[0u8; 3]; W * H];
    const TILE: usize = W / 3;
    const WIDTH: usize = TILE * 4;
    const HEIGHT: usize = H / 3 * 2;
    let mut rgb = vec![[0u8; 3]; WIDTH * HEIGHT];
    for i in 0..8 {
        let pos = (data.len() / stride - 1) * i / 7 * stride;
        paint(&mut pixels, &data[pos..pos + stride], &lamps, &brush);
        for (row, lines) in pixels.as_chunks::<{ 3 * W }>().0.iter().enumerate() {
            let start = (i / 4 * (H / 3) + row) * WIDTH + i % 4 * TILE;
            for (x, pixel) in rgb[start..start + TILE].iter_mut().enumerate() {
                let mut sums = [0u16; 3];
                for line in lines.as_chunks::<W>().0 {
                    for p in &line[x * 3..x * 3 + 3] {
                        for (sum, c) in sums.iter_mut().zip(p) {
                            *sum += u16::from(*c);
                        }
                    }
                }
                *pixel = sums.map(|v| (v / 9) as u8);
            }
        }
    }
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 91).encode(
        rgb.as_flattened(),
        WIDTH as u16,
        HEIGHT as u16,
        jpeg_encoder::ColorType::Rgb,
    )?;
    Ok(jpeg)
}
pub fn encode(map: &Layout, data: &[u8], fps: u32, path: &Path) -> Result<()> {
    prepare(map, data, fps, path)?.persist_noclobber(path)?;
    Ok(())
}

/// Encode beside the destination without publishing it yet.
pub fn prepare(map: &Layout, data: &[u8], fps: u32, path: &Path) -> Result<NamedTempFile> {
    let lamps = project(map);
    ensure!(
        !data.is_empty() && data.len().is_multiple_of(map.leds() * 4),
        "invalid wire frames"
    );
    let brush = brush();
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
        .stdout(Stdio::null())
        .spawn()
        .context("preview requires FFmpeg with libx264 on PATH")?;
    let mut input = proc.stdin.take().context("no FFmpeg stdin")?;
    // The writer can block on a full pipe. Supervise the child independently
    // so the deadline covers both pushing frames and flushing the encoder.
    let frames = data.len() / (4 * map.leds());
    let timeout = std::time::Duration::from_secs(90.max(frames as u64 / 20));
    std::thread::scope(|scope| -> Result<()> {
        let writer = scope.spawn(move || {
            data.chunks_exact(4 * map.leds()).try_for_each(|frame| {
                paint(&mut pixels, frame, &lamps, &brush);
                input.write_all(pixels.as_flattened())
            })
        });
        supervise(&mut proc, timeout)?;
        writer
            .join()
            .map_err(|_| anyhow::anyhow!("video writer failed"))??;
        Ok(())
    })?;
    Ok(file)
}
fn supervise(proc: &mut std::process::Child, timeout: std::time::Duration) -> Result<()> {
    let start = std::time::Instant::now();
    loop {
        match proc.try_wait() {
            Ok(Some(status)) => {
                ensure!(status.success(), "FFmpeg failed: {status}");
                return Ok(());
            }
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(std::time::Duration::from_millis(25))
            }
            other => {
                let _ = proc.kill();
                proc.wait()?;
                other?;
                anyhow::bail!("FFmpeg deadline exceeded");
            }
        }
    }
}
#[cfg(all(test, unix))]
#[test]
fn stalled_encoder_is_reaped() {
    let mut child = Command::new("sleep").arg("30").spawn().unwrap();
    assert!(supervise(&mut child, std::time::Duration::ZERO).is_err());
    assert!(child.try_wait().unwrap().is_some());
}
