//! Nerd Font icons shown before each completion suggestion.

use crate::active_suggestions::SuggestionType;
use ratatui::style::{Color, Style};
use ratatui::text::Span;

/// Display width of an icon and the space after it.
pub const ICON_WIDTH: usize = 2;

const FOLDER: (&str, Color) = ("\u{f07b}", Color::Rgb(122, 162, 247));
const FILE: (&str, Color) = ("\u{f15b}", Color::Rgb(169, 177, 214));
const GIT_BRANCH: (&str, Color) = ("\u{e725}", Color::Rgb(240, 80, 51));
const GIT_REMOTE: (&str, Color) = ("\u{f0c2}", Color::Rgb(125, 207, 255));
const GIT_TAG: (&str, Color) = ("\u{f02b}", Color::Rgb(224, 175, 104));
const GIT_STASH: (&str, Color) = ("\u{f01c}", Color::Rgb(187, 154, 247));
const FLAG: (&str, Color) = ("\u{f024}", Color::Rgb(224, 175, 104));
const ENV_VAR: (&str, Color) = ("\u{f155}", Color::Rgb(125, 207, 255));
const OTHER: (&str, Color) = ("\u{f120}", Color::Rgb(158, 206, 106));

fn file_icon(name: &str) -> (&'static str, Color) {
    let lower = name.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    if base == "dockerfile" || base.starts_with("docker-compose") {
        return ("\u{f308}", Color::Rgb(56, 151, 240));
    }
    if base == "makefile" {
        return ("\u{e615}", Color::Rgb(169, 177, 214));
    }
    let ext = base.rsplit_once('.').map_or("", |(_, ext)| ext);
    match ext {
        "rs" => ("\u{e7a8}", Color::Rgb(222, 165, 132)),
        "py" => ("\u{e73c}", Color::Rgb(255, 212, 59)),
        "js" | "mjs" | "cjs" | "jsx" => ("\u{e74e}", Color::Rgb(241, 224, 90)),
        "ts" | "tsx" | "mts" => ("\u{e628}", Color::Rgb(49, 120, 198)),
        "go" => ("\u{e627}", Color::Rgb(0, 173, 216)),
        "md" | "markdown" => ("\u{f48a}", Color::Rgb(169, 177, 214)),
        "json" | "jsonl" => ("\u{e60b}", Color::Rgb(203, 203, 65)),
        "toml" | "yaml" | "yml" | "ini" | "conf" | "cfg" => ("\u{e615}", Color::Rgb(169, 177, 214)),
        "sh" | "bash" | "zsh" | "fish" => ("\u{f489}", Color::Rgb(158, 206, 106)),
        "html" | "htm" => ("\u{e736}", Color::Rgb(228, 79, 38)),
        "css" | "scss" => ("\u{e749}", Color::Rgb(86, 61, 124)),
        "lock" => ("\u{f023}", Color::Rgb(169, 177, 214)),
        _ => FILE,
    }
}

fn git_ref_icon(name: &str) -> (&'static str, Color) {
    let looks_like_version = name
        .strip_prefix('v')
        .unwrap_or(name)
        .split('.')
        .next()
        .is_some_and(|major| !major.is_empty() && major.chars().all(|c| c.is_ascii_digit()))
        && name.contains('.');
    if name.starts_with("stash@{") {
        GIT_STASH
    } else if name.starts_with("origin/") || name.starts_with("upstream/") {
        GIT_REMOTE
    } else if looks_like_version {
        GIT_TAG
    } else {
        GIT_BRANCH
    }
}

/// The icon span (icon and a space) for a suggestion `text` of `sug_type`.
pub fn icon_span(text: &str, sug_type: SuggestionType) -> Span<'static> {
    let (icon, color) = match sug_type {
        SuggestionType::Folder => FOLDER,
        SuggestionType::RegularFile => file_icon(text),
        SuggestionType::GitRef => git_ref_icon(text),
        SuggestionType::Misc if text.starts_with('-') => FLAG,
        SuggestionType::Misc if text.starts_with('$') => ENV_VAR,
        SuggestionType::Misc => OTHER,
    };
    Span::styled(format!("{icon} "), Style::default().fg(color))
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    fn icon(text: &str, t: SuggestionType) -> String {
        icon_span(text, t).content.into_owned()
    }

    #[test]
    fn icons_have_fixed_width() {
        for t in [
            SuggestionType::Folder,
            SuggestionType::RegularFile,
            SuggestionType::GitRef,
            SuggestionType::Misc,
        ] {
            assert_eq!(icon("x", t).width(), ICON_WIDTH);
        }
    }

    #[test]
    fn picks_icon_by_kind() {
        assert_eq!(icon("main.rs", SuggestionType::RegularFile), "\u{e7a8} ");
        assert_eq!(icon("README", SuggestionType::RegularFile), "\u{f15b} ");
        assert_eq!(icon("v1.10.0", SuggestionType::GitRef), "\u{f02b} ");
        assert_eq!(icon("origin/master", SuggestionType::GitRef), "\u{f0c2} ");
        assert_eq!(icon("master", SuggestionType::GitRef), "\u{e725} ");
        assert_eq!(icon("--all", SuggestionType::Misc), "\u{f024} ");
        assert_eq!(icon("build", SuggestionType::Misc), "\u{f120} ");
    }
}
