#[cfg(windows)]
pub fn unit() -> f64 {
    inch()
}

#[cfg(not(windows))]
pub fn unit() -> f64 {
    metre()
}

#[cfg(windows)]
fn inch() -> f64 {
    0.0254
}

#[cfg(not(windows))]
fn metre() -> f64 {
    1.0
}
