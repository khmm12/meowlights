//! A new spatial interpretation of Ninth Wave. No installation-specific RNG.
use meowlights::{Clock, Point, Rgbw};
use std::f32::consts::TAU;
fn bell(x: f32) -> f32 {
    (-0.5 * x * x).exp()
}
fn ramp(x: f32) -> f32 {
    let a = x.clamp(0., 1.);
    a * a * (3. - 2. * a)
}
pub fn shade(q: Point, c: Clock) -> Rgbw {
    let t = c.phase(8000);
    let p = TAU * t;
    let a = TAU * q.u;
    let y = q.y;
    let fleck = 73. * q.x + 151. * y + 99. * q.z + (c.seed % 1024) as f32;
    let foam = (0.5 + 0.5 * (fleck + 5. * p).cos()).powi(10);
    let swell = TAU * 1.41 * y
        + 3. * p
        + 0.75 * (a + p - 4. * y).sin()
        + 0.23 * (3. * a - 2. * p + 5. * y).sin();
    let teal = ((swell.cos() - 1.) / 0.49).exp();
    let jade = ((-swell.cos() - 1.) / 0.37).exp();
    let pearl = (1. - 0.94 * teal.max(jade)) * (0.9 + 0.42 * foam);
    let age = t - 0.65 - 0.20 * (1. - y).powf(0.86) - 0.011 * (2. * a + 6. * y).sin();
    let lip = bell(age / 0.013);
    let wake = ramp((age + 0.005) / 0.017) * (1. - ramp((age - 0.02) / 0.09));
    let light = 1. - 0.5 * bell((age + 0.029) / 0.014) - 0.71 * lip - 0.38 * wake;
    let sparkle = wake * (0.38 + foam);
    Rgbw::from_codes([
        light * 80. * pearl + 221. * lip + 164. * sparkle,
        light * (75. * pearl + 198. * teal + 209. * jade) + 245. * lip + 154. * sparkle,
        light * (46. * pearl + 124. * teal + 46. * jade) + 170. * lip + 89. * sparkle,
        light * (119. * pearl + 9. * teal + 6. * jade) + 244. * lip + 165. * sparkle,
    ])
}
meowlights::export!(shade);

#[test]
fn crest_descends() {
    let peak = |y| {
        (4800..7500)
            .step_by(10)
            .max_by_key(|ms| {
                shade(
                    Point {
                        y,
                        ..Default::default()
                    },
                    Clock {
                        micros: ms * 1000,
                        seed: 1,
                    },
                )
                .0[3]
            })
            .unwrap()
    };
    assert!(peak(0.9) < peak(0.5) && peak(0.5) < peak(0.1));
}
