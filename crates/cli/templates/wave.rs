//! Replace shade with your own continuous spatial effect. Default loop: 10 s.
use meowlights::{Clock, Point, Rgbw};
use std::f32::consts::TAU;

pub fn shade(p: Point, c: Clock) -> Rgbw {
    let phase = TAU * (p.u + 1.5 * p.y - c.phase(10_000));
    let wave = (0.5 + 0.5 * phase.cos()).powi(4);
    Rgbw::from_codes([
        230. * wave,
        55. + 55. * wave,
        178. * (1. - wave),
        32. * wave,
    ])
}
meowlights::export!(shade);
