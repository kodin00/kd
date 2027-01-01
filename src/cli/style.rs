//! Colour for plain command output.

use std::{env, io::IsTerminal};

/// Paints text, or leaves it alone.
#[derive(Debug, Clone, Copy, Default)]
pub struct Style {
    pub colour: bool,
}

impl Style {
    /// Colour only when both streams are a terminal and nobody asked for plain text.
    pub fn detect() -> Self {
        let plain = env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
            || env::var_os("TERM").is_some_and(|term| term == "dumb");
        Self {
            colour: !plain && std::io::stdout().is_terminal() && std::io::stderr().is_terminal(),
        }
    }

    fn paint(self, code: &str, text: &str) -> String {
        if self.colour && !text.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    pub fn good(self, text: &str) -> String {
        self.paint("32", text)
    }

    pub fn warn(self, text: &str) -> String {
        self.paint("33", text)
    }

    pub fn bad(self, text: &str) -> String {
        self.paint("1;31", text)
    }

    pub fn agent(self, text: &str) -> String {
        self.paint("1;35", text)
    }

    pub fn strong(self, text: &str) -> String {
        self.paint("1", text)
    }

    pub fn dim(self, text: &str) -> String {
        self.paint("2", text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paints_only_when_asked() {
        let plain = Style { colour: false };
        let paint = Style { colour: true };
        for apply in [
            Style::good,
            Style::warn,
            Style::bad,
            Style::agent,
            Style::strong,
            Style::dim,
        ] {
            assert_eq!(apply(plain, "x"), "x");
            assert!(
                apply(paint, "x").starts_with("\x1b[") && apply(paint, "x").ends_with("x\x1b[0m")
            );
            assert_eq!(apply(paint, ""), "");
        }
        // The test harness captures output, so there is no terminal here to paint on.
        let _ = Style::detect();
    }
}
