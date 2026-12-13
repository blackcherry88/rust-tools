//! Shared utilities used across the tools in this workspace.

use anyhow::{Result, ensure};

/// Returns a greeting for `name`.
///
/// Fails if `name` is empty or only whitespace.
pub fn greet(name: &str) -> Result<String> {
    let name = name.trim();
    ensure!(!name.is_empty(), "name must not be empty");
    Ok(format!("Hello, {name}!"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greets_by_name() {
        assert_eq!(greet("world").unwrap(), "Hello, world!");
    }

    #[test]
    fn rejects_empty_name() {
        assert!(greet("  ").is_err());
    }
}
