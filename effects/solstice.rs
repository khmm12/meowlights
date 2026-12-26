//! Solstice • a turning tide trades ice for raspberry across a double golden edge.
use meowlights::{Clock, Point, Rgbw};
use std::f32::consts::TAU;

fn bell(x: f32, w: f32) -> f32 {
    (-(x / w).powi(2)).exp()
}

pub fn shade(p: Point, clock: Clock) -> Rgbw {
    let t = TAU * clock.phase(10000);
    let u = TAU * p.u;
    let y = p.y;
    let sway = 0.10 * (u * 2.0 - t * 2.0 + y * 4.0).sin();
    let height = 0.5 - 0.62 * (t - 0.8).cos() + sway;
    let delta = y - height;
    let rose = 0.5 - 0.5 * (delta * 12.0).tanh();
    let glint = (0.5
        + 0.5 * (53.0 * p.x + 117.0 * y + 73.0 * p.z + (clock.seed % 997) as f32 + 5.0 * t).cos())
    .powi(21);
    let crest = bell(delta, 0.049);
    let thread = bell(delta + 0.145 * (t - 0.8).sin(), 0.024);
    let foam = bell(delta, 0.26) * glint;
    let silk = (0.5 + 0.5 * (2.0 * u + 10.0 * y + 3.0 * t).cos()).powi(4);
    let ice = 1.0 - rose;
    let shine = 0.24 + 0.76 * silk;
    let gold = (crest + 0.84 * thread + foam).min(1.0);
    Rgbw::from_codes([
        (1.0 - gold) * (5.0 + rose * (97.0 + 154.0 * shine)) + gold * 255.0,
        (1.0 - gold) * (5.0 + ice * (36.0 + 124.0 * shine)) + gold * 145.0,
        (1.0 - gold) * (ice * (151.0 + 100.0 * shine) + rose * (45.0 + 91.0 * shine)) + gold * 18.0,
        14.0 + 31.0 * silk + 176.0 * crest + 101.0 * foam + 49.0 * glint,
    ])
}
meowlights::export!(shade);
