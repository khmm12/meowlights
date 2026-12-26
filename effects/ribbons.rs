//! Raspberry silk, moving amber threads and independent warm glints.
use meowlights::{Clock, Point, Rgbw};
use std::f32::consts::TAU;
pub fn shade(q: Point, c: Clock) -> Rgbw {
    let t = TAU * c.phase(6000);
    let u = TAU * q.u;
    let phase = 2. * u - TAU * 1.8 * q.y + 2. * t + 0.6 * (u - t + 4. * q.y).sin();
    let gold = (0.5 + 0.5 * phase.cos()).powi(3);
    let red = (0.5 - 0.5 * phase.cos()).powi(2);
    let tip = (0.5 + 0.5 * (phase + 0.62).cos()).powi(29);
    let spark = (0.5
        + 0.5 * (87. * q.x + 133. * q.y + 41. * q.z + 4. * t + (c.seed % 1024) as f32).sin())
    .powi(36);
    let fill = (1. - gold - red).max(0.);
    Rgbw::from_codes([
        76. + 181. * red + 178. * gold + 114. * spark,
        6. + 62. * fill + 123. * gold + 107. * tip + 111. * spark,
        6. + 68. * red + 21. * fill + 46. * tip + 25. * spark,
        11. + 99. * fill + 31. * gold + 136. * tip + 107. * spark,
    ])
}
meowlights::export!(shade);
