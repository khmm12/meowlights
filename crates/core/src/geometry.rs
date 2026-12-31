use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::f64::consts::TAU;

#[derive(Deserialize, serde::Serialize)]
struct Coord {
    x: f64,
    y: f64,
    z: Option<f64>,
}
#[derive(Deserialize, serde::Serialize)]
struct Capture {
    source: String,
    synthesized: bool,
    coordinates: Vec<Coord>,
}

#[derive(PartialEq, Eq, Clone, Copy)]
#[repr(u8)]
pub enum Surface {
    Linear = 1,
    Plane = 2,
    Volume = 3,
}

pub struct Layout {
    pub(crate) surface: Surface,
    pub(crate) sites: Vec<[f32; 4]>,
    pub(crate) wire: Vec<usize>,
}
impl Layout {
    pub fn surface(&self) -> &'static str {
        match self.surface {
            Surface::Linear => "linear",
            Surface::Plane => "2d",
            Surface::Volume => "3d",
        }
    }
    pub fn dimensions(&self) -> u8 {
        self.surface as u8
    }

    /// The factory ramp encodes address order, not measured XYZ positions.
    /// A horizontal strip preserves U and never pretends to know the curtain's folds.
    fn linear(points: &[Coord]) -> Result<Self> {
        ensure!(
            points.windows(2).all(|p| p[0].x < p[1].x),
            "invalid factory wire order"
        );
        let count = points.len();
        let sites = (0..count)
            .map(|i| {
                let u = i as f32 / (count - 1) as f32;
                [2. * u - 1., 0.5, 0., u]
            })
            .collect();
        Ok(Self {
            surface: Surface::Linear,
            sites,
            wire: (0..count).collect(),
        })
    }
    /// Retain the input values and LED order. Never forward unrelated profile fields.
    pub fn geometry_only(json: &[u8]) -> Result<Vec<u8>> {
        let capture: Capture = serde_json::from_slice(json)?;
        Ok(serde_json::to_vec(&capture)?)
    }
    pub fn parse(json: &[u8]) -> Result<Self> {
        let c: Capture = serde_json::from_slice(json)?;
        ensure!(
            (2..=65536).contains(&c.coordinates.len()),
            "invalid address count"
        );
        let surface = match (c.source.as_str(), c.synthesized) {
            ("linear", true) => return Self::linear(&c.coordinates),
            ("2d", false) => Surface::Plane,
            ("3d", false) => Surface::Volume,
            _ => anyhow::bail!("expected camera-style 2d or 3d map or factory linear layout"),
        };
        let volume = surface == Surface::Volume;
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        let mut raw = Vec::new();
        for p in c.coordinates {
            let q = [
                p.x,
                p.y,
                if volume {
                    p.z.context("missing depth")?
                } else {
                    0.
                },
            ];
            for i in 0..3 {
                lo[i] = lo[i].min(q[i]);
                hi[i] = hi[i].max(q[i]);
            }
            raw.push(q);
        }
        for i in 0..if volume { 3 } else { 2 } {
            ensure!(
                hi[i] > lo[i] && (hi[i] - lo[i]).is_finite(),
                "degenerate map"
            );
        }
        let unit = |v: f64, i: usize| (v - lo[i]) / (hi[i] - lo[i]);
        let mut samples = Vec::new();
        for (i, [a, b, c]) in raw.into_iter().enumerate() {
            let x = 2. * unit(a, 0) - 1.;
            let y = unit(b, 1);
            let z = if volume { 2. * unit(c, 2) - 1. } else { 0. };
            let u = if !volume {
                (x + 1.) / 2.
            } else if x == 0. && z == 0. {
                0.
            } else {
                let t = x.atan2(z) / TAU;
                if t < 0. { 1. + t } else { t }
            };
            samples.push(([x as f32, y as f32, z as f32, u as f32], i));
        }
        // Canonical logical order, independent of wire address.
        samples.sort_by(|(a, _), (b, _)| {
            [a[1], a[0], a[2], a[3]]
                .partial_cmp(&[b[1], b[0], b[2], b[3]])
                .unwrap()
        });
        let mut sites = Vec::new();
        let mut wire = vec![0; samples.len()];
        for (p, i) in samples {
            if sites.last() != Some(&p) {
                sites.push(p)
            }
            wire[i] = sites.len() - 1;
        }
        Ok(Self {
            sites,
            wire,
            surface,
        })
    }
    pub(crate) fn pack(&self, colors: &[u8], wire: &mut [u8]) {
        for (dst, id) in wire.as_chunks_mut::<4>().0.iter_mut().zip(&self.wire) {
            let k = id * 4;
            dst.copy_from_slice(&[colors[k + 3], colors[k], colors[k + 1], colors[k + 2]]);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicates_and_order() {
        let m=Layout::parse(br#"{"source":"2d","synthesized":false,"coordinates":[{"x":2,"y":1},{"x":0,"y":0},{"x":2,"y":1}]}"#).unwrap();
        assert_eq!(m.sites, [[-1., 0., 0., 0.], [1., 1., 0., 1.]]);
        let mut b = [0; 12];
        m.pack(&[1, 2, 3, 4, 5, 6, 7, 8], &mut b);
        assert_eq!(b, [8, 5, 6, 7, 4, 1, 2, 3, 8, 5, 6, 7]);
    }
    #[test]
    fn factory_line_is_not_a_camera_map() {
        let data = br#"{"source":"linear","synthesized":true,"coordinates":[{"x":-1,"y":0},{"x":0,"y":0.5},{"x":1,"y":1}]}"#;
        let line = Layout::parse(data).unwrap();
        assert_eq!(
            line.sites(),
            &[[-1., 0.5, 0., 0.], [0., 0.5, 0., 0.5], [1., 0.5, 0., 1.]]
        );
        assert_eq!(line.wire(), &[0, 1, 2]);
        for src in ["2d", "3d", "unknown"] {
            let invalid = std::str::from_utf8(data).unwrap().replace("linear", src);
            assert!(Layout::parse(invalid.as_bytes()).is_err());
        }
        let reversed = std::str::from_utf8(data).unwrap().replace("-1,", "2,");
        assert!(Layout::parse(reversed.as_bytes()).is_err());
    }
    #[test]
    fn bad_map() {
        for src in ["2d", "3d"] {
            let data = format!(
                r#"{{"source":"{src}","synthesized":false,"coordinates":[{{"x":2,"y":1}},{{"x":2,"y":0}}]}}"#
            );
            assert!(Layout::parse(data.as_bytes()).is_err());
        }
    }
}
