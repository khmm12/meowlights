use meowlights::{Point, Rgbw};

fn sample(_: Point, progress: f32, from: Rgbw, to: Rgbw) -> Rgbw {
    let source = if progress < 0.5 { from } else { to };
    let gain = (2.0 * f64::from(progress) - 1.0).abs();
    Rgbw(source.0.map(|code| (f64::from(code) * gain).round() as u8))
}

meowlights::shader!(sample);
