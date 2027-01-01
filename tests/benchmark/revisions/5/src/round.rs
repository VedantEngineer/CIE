/// A round shape.
pub struct Circle {
    pub radius: f64,
}

impl Circle {
    /// Half of the circumference times the radius.
    pub fn area(&self) -> f64 {
        halved(6.28 * self.radius) * self.radius
    }
}

fn halved(value: f64) -> f64 {
    value / 2.0
}
