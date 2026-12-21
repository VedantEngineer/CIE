use crate::util::normalize_name;

/// Returns a greeting for the given name.
pub fn greet(name: &str) -> String {
    let name = normalize_name(name);
    format!("Hello, {name}!")
}

#[cfg(test)]
mod tests {
    use super::greet;

    #[test]
    fn greets() {
        assert_eq!(greet("  alice "), "Hello, Alice!");
    }
}
