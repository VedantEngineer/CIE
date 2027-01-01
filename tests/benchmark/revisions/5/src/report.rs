use crate::round::Circle;
use crate::square::{half, Square};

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

pub fn small(square: &Square) -> f64 {
    half(square).area()
}

pub fn in_units(value: f64) -> f64 {
    value / crate::unit::unit()
}
