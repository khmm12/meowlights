use meowlights::Point;
pub fn arrival(p: Point) -> f32 {
    p.y + 0.24 * (4.0 * p.y * (1.0 - p.y)) * (std::f32::consts::TAU * (p.u - 1.14 * p.y)).sin()
}
meowlights::transition!(arrival);
