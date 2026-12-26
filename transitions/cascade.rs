use meowlights::Point;
pub fn arrival(p: Point) -> f32 {
    1.0 - p.y
}
meowlights::transition!(arrival);
