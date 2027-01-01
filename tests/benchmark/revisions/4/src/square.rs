/// Four equal sides.
pub struct Square {
    pub side: f64,
}

impl Square {
    pub fn area(&self) -> f64 {
        self.side * self.side
    }
}

/// The name of the one in `circle`.
pub fn half(square: &Square) -> Square {
    Square { side: square.side / 2.0 }
}
