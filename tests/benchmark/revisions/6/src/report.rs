use crate::round::Circle;

/// Everything that has a size.
pub trait Sized2 {
    fn area(&self) -> f64;

    fn double(&self) -> f64 {
        self.area() * 2.0
    }
}

impl Sized2 for Circle {
    fn area(&self) -> f64 {
        Circle::area(self)
    }
}

pub fn total(circle: &Circle, other: &dyn Sized2) -> f64 {
    circle.area() + other.double()
}

pub fn in_units(value: f64) -> f64 {
    value / crate::unit::unit()
}
