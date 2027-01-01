use crate::circle::Circle;
use crate::square::Square;

/// Adds up two areas. Both methods have the same name.
pub fn total(circle: &Circle, square: &Square) -> f64 {
    circle.area() + square.area()
}

pub fn scaled(
    value: f64,
    factor: f32,
) -> f64 {
    value * f64::from(factor)
}
