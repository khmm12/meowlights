use meowlights::Point;
pub fn arrival(p: Point) -> f32 {
    (2.0 * p.y - 1.0).abs()
}
meowlights::transition!(arrival);
