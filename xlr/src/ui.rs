//! Terminal styling and layout primitives.
//!
//! Uses only standard 16-color ANSI SGR codes so output adapts natively to the
//! user's terminal theme, and strips all escapes whenever color is disabled,
//! piped, or `NO_COLOR` is set.

use clap::builder::styling::{AnsiColor, Effects, Styles};
use std::{
    env,
    io::{self, IsTerminal},
};

/// User preference for ANSI color output (`--color`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum)]
pub enum ColorChoice {
    /// Enable color on a TTY unless `NO_COLOR` or `TERM=dumb` is set.
    #[default]
    Auto,
    /// Always emit ANSI color codes.
    Always,
    /// Never emit ANSI color codes.
    Never,
}

/// Semantic ANSI styling helpers.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    color: bool,
}

impl Palette {
    pub fn stdout(choice: ColorChoice) -> Self {
        Self {
            color: should_color(choice, io::stdout().is_terminal()),
        }
    }

    pub fn stderr(choice: ColorChoice) -> Self {
        Self {
            color: should_color(choice, io::stderr().is_terminal()),
        }
    }

    #[cfg(test)]
    pub const fn plain() -> Self {
        Self { color: false }
    }

    #[cfg(test)]
    pub const fn ansi() -> Self {
        Self { color: true }
    }

    fn paint(self, code: &str, text: &str) -> String {
        if self.color && !text.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    pub fn bold(self, text: &str) -> String {
        self.paint("1", text)
    }

    pub fn dim(self, text: &str) -> String {
        self.paint("2", text)
    }

    pub fn cyan(self, text: &str) -> String {
        self.paint("36", text)
    }

    pub fn green(self, text: &str) -> String {
        self.paint("32", text)
    }

    pub fn yellow(self, text: &str) -> String {
        self.paint("33", text)
    }

    pub fn bold_yellow(self, text: &str) -> String {
        self.paint("1;33", text)
    }

    pub fn red(self, text: &str) -> String {
        self.paint("31", text)
    }

    pub fn bold_red(self, text: &str) -> String {
        self.paint("1;31", text)
    }

    pub fn magenta(self, text: &str) -> String {
        self.paint("35", text)
    }

    /// Top-level section header with a subtle trailing hairline rule.
    pub fn section(self, title: &str, subtitle: Option<&str>) -> String {
        let mut visible_len = title.chars().count();
        let mut line = self.bold(title);
        if let Some(sub) = subtitle {
            visible_len += 1 + sub.chars().count();
            line.push(' ');
            line.push_str(&self.dim(sub));
        }
        let rule_len = 60usize.saturating_sub(visible_len + 1).max(4);
        let rule = "─".repeat(rule_len);
        format!("{line} {}", self.dim(&rule))
    }

    /// Subsection label inside a host or document.
    pub fn subhead(self, title: &str) -> String {
        self.dim(&format!("── {title}"))
    }

    /// User-defined name tags as `[a, b]`, styled in cyan, with visible width.
    pub fn tags(self, names: &[String]) -> (String, usize) {
        if names.is_empty() {
            return (String::new(), 0);
        }
        let raw = format!("[{}]", names.join(", "));
        let width = raw.chars().count();
        (self.cyan(&raw), width)
    }

    /// Formats a padded column where `styled` has known visible character width.
    pub fn pad_right(styled: &str, visible_width: usize, target_width: usize) -> String {
        let pad = target_width.saturating_sub(visible_width);
        if pad == 0 {
            styled.to_owned()
        } else {
            format!("{styled}{}", " ".repeat(pad))
        }
    }

    /// Formats a status glyph + label (e.g. `✓ ok`) padded to a uniform column.
    pub fn status_badge(self, kind: StatusKind, label: &str, width: usize) -> String {
        let raw = format!("{} {label}", kind.glyph());
        let visible = raw.chars().count();
        let styled = match kind {
            StatusKind::Ok => self.green(&raw),
            StatusKind::Warn => self.yellow(&raw),
            StatusKind::Err => self.bold_red(&raw),
        };
        Self::pad_right(&styled, visible, width)
    }

    /// Styled stderr error prefix.
    pub fn error_line(self, message: &str) -> String {
        format!("{} {message}", self.bold_red("error:"))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StatusKind {
    Ok,
    Warn,
    Err,
}

impl StatusKind {
    fn glyph(self) -> &'static str {
        match self {
            Self::Ok => "✓",
            Self::Warn => "!",
            Self::Err => "✗",
        }
    }
}

/// Consistent clap help styling matching `Palette`.
pub fn clap_styles() -> Styles {
    Styles::styled()
        .header(AnsiColor::Cyan.on_default() | Effects::BOLD)
        .usage(AnsiColor::Cyan.on_default() | Effects::BOLD)
        .literal(AnsiColor::Green.on_default() | Effects::BOLD)
        .placeholder(AnsiColor::Yellow.on_default())
        .valid(AnsiColor::Green.on_default())
        .invalid(AnsiColor::Red.on_default() | Effects::BOLD)
        .error(AnsiColor::Red.on_default() | Effects::BOLD)
}

fn should_color(choice: ColorChoice, is_tty: bool) -> bool {
    match choice {
        ColorChoice::Always => true,
        ColorChoice::Never => false,
        ColorChoice::Auto => {
            if env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
                return false;
            }
            if env::var_os("CLICOLOR_FORCE").is_some_and(|v| !v.is_empty() && v != "0") {
                return true;
            }
            if env::var("TERM").is_ok_and(|term| term == "dumb") {
                return false;
            }
            is_tty
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_palette_emits_no_escape_codes() {
        let p = Palette::plain();
        assert_eq!(p.bold("hello"), "hello");
        assert_eq!(p.bold_red("err"), "err");
        assert!(!p.section("Dante Network", Some("(local)")).contains('\x1b'));
    }

    #[test]
    fn ansi_palette_wraps_and_resets() {
        let p = Palette::ansi();
        let styled = p.cyan("[guitar]");
        assert!(styled.starts_with("\x1b[36m"));
        assert!(styled.ends_with("\x1b[0m"));
        let padded = Palette::pad_right(&styled, 8, 12);
        assert!(padded.ends_with("    "));
    }
}
