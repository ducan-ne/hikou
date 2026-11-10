//! Syntax-aware selection ranges for expand / shrink selection.
//!
//! The scanner finds every range that is a useful unit on a shell command
//! line, from small to big:
//!
//! - identifier: a run of `[A-Za-z0-9_]`
//! - segment: a part of a word between `/ = : , @` (path parts, flag values,
//!   `user@host:path`)
//! - shell word
//! - the inside and the outside of quotes, `$( )`, `( )`, `{ }`, `${ }`,
//!   `$(( ))` and backticks
//! - an option with its value (`-H "Accept: json"`), then the run of the same
//!   option (every `-H` header)
//! - simple command (between `|`, `&&`, `||`, `;`, `&` and newlines)
//! - pipeline (between `&&`, `||`, `;`, `&` and newlines)
//! - the whole command list of a scope, and the whole line
//!
//! Unclosed quotes and brackets end at the end of the buffer, so the ranges
//! stay useful while the user types.

use std::ops::Range;

/// The smallest syntax range that strictly contains `sel`. An empty `sel`
/// is a cursor position.
pub fn expand(text: &str, sel: Range<usize>) -> Option<Range<usize>> {
    candidates(text)
        .into_iter()
        .filter(|c| c.start <= sel.start && sel.end <= c.end && c.len() > sel.len())
        .min_by_key(|c| c.len())
}

fn candidates(text: &str) -> Vec<Range<usize>> {
    let mut scanner = Scanner {
        s: text.as_bytes(),
        nodes: Vec::new(),
        groups: Vec::new(),
    };
    scanner.scope(0, None);
    let mut nodes = scanner.nodes;
    nodes.retain(|r| {
        !r.is_empty() && text.is_char_boundary(r.start) && text.is_char_boundary(r.end)
    });
    nodes.sort_by_key(|r| (r.start, r.end));
    nodes.dedup();
    nodes
}

struct Scanner<'a> {
    s: &'a [u8],
    nodes: Vec<Range<usize>>,
    /// Outer ranges of quotes and brackets. Word segments do not split inside them.
    groups: Vec<Range<usize>>,
}

/// Tracks the start of the current word, command and pipeline in a scope.
struct ScopeState {
    word: Option<usize>,
    /// Words of the current command.
    words: Vec<Range<usize>>,
    command: usize,
    pipeline: usize,
}

impl Scanner<'_> {
    fn at(&self, i: usize) -> Option<u8> {
        self.s.get(i).copied()
    }

    fn push_trimmed(&mut self, range: Range<usize>) {
        let mut start = range.start;
        let mut end = range.end.min(self.s.len());
        while start < end && self.s[start].is_ascii_whitespace() {
            start += 1;
        }
        while end > start && self.s[end - 1].is_ascii_whitespace() {
            end -= 1;
        }
        self.nodes.push(start..end);
    }

    /// Scans a command list from `start` up to the byte `close` (or the end of
    /// the buffer). Returns the index of `close`, or the buffer length.
    fn scope(&mut self, start: usize, close: Option<u8>) -> usize {
        let mut st = ScopeState {
            word: None,
            words: Vec::new(),
            command: start,
            pipeline: start,
        };
        let mut i = start;
        while let Some(c) = self.at(i) {
            if Some(c) == close && (c != b'}' || st.word.is_none()) {
                break;
            }
            match c {
                b' ' | b'\t' => {
                    self.end_word(&mut st, i);
                    i += 1;
                }
                b'\n' | b';' => {
                    self.end_pipeline(&mut st, i, i + 1);
                    i += 1;
                }
                b'|' if self.at(i + 1) == Some(b'|') => {
                    self.end_pipeline(&mut st, i, i + 2);
                    i += 2;
                }
                b'|' => {
                    self.end_command(&mut st, i, i + 1);
                    i += 1;
                }
                b'&' if self.at(i + 1) == Some(b'&') => {
                    self.end_pipeline(&mut st, i, i + 2);
                    i += 2;
                }
                // `&` in `>&2`, `&>file` and `2>&1` is part of a redirection word.
                b'&' if st.word.is_some() || self.at(i + 1) == Some(b'>') => {
                    st.word.get_or_insert(i);
                    i += 1;
                }
                b'&' => {
                    self.end_pipeline(&mut st, i, i + 1);
                    i += 1;
                }
                b'\\' => {
                    st.word.get_or_insert(i);
                    i = (i + 2).min(self.s.len());
                }
                b'#' if st.word.is_none() => {
                    // A comment runs to the end of the line.
                    let end = self.s[i..]
                        .iter()
                        .position(|&b| b == b'\n')
                        .map_or(self.s.len(), |p| i + p);
                    self.nodes.push(i..end);
                    i = end;
                }
                _ => {
                    st.word.get_or_insert(i);
                    i = self.group(i).unwrap_or(i + 1);
                }
            }
        }
        self.end_pipeline(&mut st, i, i);
        self.push_trimmed(start..i);
        i
    }

    fn end_word(&mut self, st: &mut ScopeState, end: usize) {
        if let Some(start) = st.word.take() {
            self.nodes.push(start..end);
            self.word_parts(start..end);
            st.words.push(start..end);
        }
    }

    /// Records the argument ranges of a command: each option with its value
    /// (`-H "Accept: json"`) and runs of the same option (every `-H` header).
    fn command_args(&mut self, words: &[Range<usize>]) {
        let text = |r: &Range<usize>| &self.s[r.clone()];
        let is_flag = |w: &[u8]| w.len() > 1 && w[0] == b'-' && !w.contains(&b'=');
        let mut i = 1;
        let mut run: Option<(usize, usize)> = None; // (first flag word, last value word)
        let mut ranges = Vec::new();
        while i < words.len() {
            let paired = i + 1 < words.len()
                && is_flag(text(&words[i]))
                && !text(&words[i + 1]).starts_with(b"-");
            if !paired {
                if let Some((first, last)) = run.take() {
                    ranges.push(words[first].start..words[last].end);
                }
                i += 1;
                continue;
            }
            ranges.push(words[i].start..words[i + 1].end);
            run = match run {
                Some((first, _)) if text(&words[first]) == text(&words[i]) => Some((first, i + 1)),
                Some((first, last)) => {
                    ranges.push(words[first].start..words[last].end);
                    Some((i, i + 1))
                }
                None => Some((i, i + 1)),
            };
            i += 2;
        }
        if let Some((first, last)) = run {
            ranges.push(words[first].start..words[last].end);
        }
        self.nodes.extend(ranges);
    }

    fn end_command(&mut self, st: &mut ScopeState, end: usize, next: usize) {
        self.end_word(st, end);
        let words = std::mem::take(&mut st.words);
        self.command_args(&words);
        self.push_trimmed(st.command..end);
        st.command = next;
    }

    fn end_pipeline(&mut self, st: &mut ScopeState, end: usize, next: usize) {
        self.end_command(st, end, next);
        self.push_trimmed(st.pipeline..end);
        st.pipeline = next;
    }

    /// If a quote or bracket group starts at `i`, records its ranges and
    /// returns the index after it.
    fn group(&mut self, i: usize) -> Option<usize> {
        let next = self.at(i + 1);
        let (open_len, end, inner_end) = match self.at(i)? {
            b'\'' => {
                let close = self.find(i + 1, b'\'');
                (1, (close + 1).min(self.s.len()), close)
            }
            b'"' => {
                let close = self.double_quoted(i + 1);
                (1, (close + 1).min(self.s.len()), close)
            }
            b'`' => {
                let close = self.scope(i + 1, Some(b'`'));
                (1, (close + 1).min(self.s.len()), close)
            }
            b'$' if next == Some(b'(') && self.at(i + 2) == Some(b'(') => {
                let close = self.arithmetic(i + 3);
                (3, (close + 2).min(self.s.len()), close)
            }
            b'$' if next == Some(b'(') => {
                let close = self.scope(i + 2, Some(b')'));
                (2, (close + 1).min(self.s.len()), close)
            }
            b'$' if next == Some(b'{') => {
                let close = self.braces(i + 2);
                (2, (close + 1).min(self.s.len()), close)
            }
            b'(' => {
                let close = self.scope(i + 1, Some(b')'));
                (1, (close + 1).min(self.s.len()), close)
            }
            b'{' => {
                let close = self.scope(i + 1, Some(b'}'));
                (1, (close + 1).min(self.s.len()), close)
            }
            _ => return None,
        };
        if matches!(self.s[i], b'\'' | b'"') {
            self.quoted_words(i + open_len..inner_end);
        }
        self.nodes.push(i..end);
        self.nodes.push(i + open_len..inner_end);
        self.groups.push(i..end);
        Some(end)
    }

    /// Index of the next `b` from `from`, or the buffer length.
    fn find(&self, from: usize, b: u8) -> usize {
        self.s[from.min(self.s.len())..]
            .iter()
            .position(|&c| c == b)
            .map_or(self.s.len(), |p| from + p)
    }

    /// Scans the inside of `"..."`. Returns the index of the closing quote.
    fn double_quoted(&mut self, from: usize) -> usize {
        let mut i = from;
        while let Some(c) = self.at(i) {
            match c {
                b'"' => return i,
                b'\\' => i += 2,
                b'$' | b'`' => i = self.group(i).unwrap_or(i + 1),
                _ => i += 1,
            }
        }
        self.s.len()
    }

    /// Scans the inside of `${...}`. Returns the index of the closing brace.
    fn braces(&mut self, from: usize) -> usize {
        let mut i = from;
        while let Some(c) = self.at(i) {
            match c {
                b'}' => return i,
                b'\\' => i += 2,
                b'\'' | b'"' | b'$' | b'`' => i = self.group(i).unwrap_or(i + 1),
                _ => i += 1,
            }
        }
        self.s.len()
    }

    /// Scans the inside of `$((...))`. Returns the index of the closing `))`.
    fn arithmetic(&mut self, from: usize) -> usize {
        let mut depth = 0usize;
        let mut i = from;
        while let Some(c) = self.at(i) {
            match c {
                b'(' => depth += 1,
                b')' if depth == 0 && self.at(i + 1) == Some(b')') => return i,
                b')' => depth = depth.saturating_sub(1),
                _ => {}
            }
            i += 1;
        }
        self.s.len()
    }

    /// Records the whitespace-separated words of quoted text and their parts.
    fn quoted_words(&mut self, inner: Range<usize>) {
        let mut start = None;
        for i in inner.start..=inner.end {
            let space = self.at(i).is_none_or(|b| b.is_ascii_whitespace()) || i == inner.end;
            match (space, start) {
                (false, None) => start = Some(i),
                (true, Some(word_start)) => {
                    self.nodes.push(word_start..i);
                    self.word_parts(word_start..i);
                    start = None;
                }
                _ => {}
            }
        }
    }

    /// Records the identifiers and segments of the word in `word`.
    fn word_parts(&mut self, word: Range<usize>) {
        let in_group = |groups: &[Range<usize>], i: usize| groups.iter().any(|g| g.contains(&i));
        let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80;
        let is_sep = |b: u8| matches!(b, b'/' | b'=' | b':' | b',' | b'@');

        let mut ident_start = None;
        let mut segment_start = word.start;
        for i in word.clone() {
            let b = self.s[i];
            let grouped = in_group(&self.groups, i);
            if is_ident(b) && !grouped {
                ident_start.get_or_insert(i);
            } else if let Some(start) = ident_start.take() {
                self.nodes.push(start..i);
            }
            if is_sep(b) && !grouped {
                self.nodes.push(segment_start..i);
                segment_start = i + 1;
            }
        }
        if let Some(start) = ident_start {
            self.nodes.push(start..word.end);
        }
        self.nodes.push(segment_start..word.end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expands from the `|` cursor marker until the whole buffer is selected,
    /// and returns every selected text.
    fn steps(marked: &str) -> Vec<String> {
        let pos = marked.find('|').expect("cursor marker");
        let text = marked.replacen('|', "", 1);
        let mut sel = pos..pos;
        let mut out = Vec::new();
        while let Some(next) = expand(&text, sel.clone()) {
            out.push(text[next.clone()].to_string());
            sel = next;
        }
        out
    }

    #[test]
    fn path_argument() {
        assert_eq!(
            steps("cd ~/projects/git|hub/flyline && ls"),
            [
                "github",
                "~/projects/github/flyline",
                "cd ~/projects/github/flyline",
                "cd ~/projects/github/flyline && ls",
            ]
        );
    }

    #[test]
    fn flag_value_and_pipeline() {
        assert_eq!(
            steps("git log --format=on|eline | head -5; echo done"),
            [
                "oneline",
                "--format=oneline",
                "git log --format=oneline",
                "git log --format=oneline | head -5",
                "git log --format=oneline | head -5; echo done",
            ]
        );
    }

    #[test]
    fn quotes() {
        assert_eq!(
            steps(r#"git commit -m "fix the bu|g now""#),
            [
                "bug",
                "fix the bug now",
                r#""fix the bug now""#,
                r#"-m "fix the bug now""#,
                r#"git commit -m "fix the bug now""#,
            ]
        );
    }

    #[test]
    fn command_substitution() {
        assert_eq!(
            steps("cd $(git rev-parse --show-top|level)/src"),
            [
                "toplevel",
                "--show-toplevel",
                "git rev-parse --show-toplevel",
                "$(git rev-parse --show-toplevel)",
                "$(git rev-parse --show-toplevel)/src",
                "cd $(git rev-parse --show-toplevel)/src",
            ]
        );
    }

    #[test]
    fn unclosed_quote_runs_to_end() {
        assert_eq!(
            steps("echo 'hel|lo wor"),
            ["hello", "hello wor", "'hello wor", "echo 'hello wor"]
        );
    }

    #[test]
    fn redirection_stays_one_word() {
        assert_eq!(
            steps("make 2>&|1 | less"),
            ["1", "2>&1", "make 2>&1", "make 2>&1 | less"]
        );
    }

    #[test]
    fn option_value_then_same_options() {
        let text = r#"curl https://api.example.com/v1 -H "Authorization: Bearer sk-test" -H "Content-Type: application/json" -d '{"a":1}'"#;
        let quoted = r#""Content-Type: application/json""#;
        let start = text.find(quoted).unwrap();
        let mut sel = start..start + quoted.len();
        let mut out = Vec::new();
        while let Some(next) = expand(text, sel.clone()) {
            out.push(&text[next.clone()]);
            sel = next;
        }
        assert_eq!(
            out,
            [
                r#"-H "Content-Type: application/json""#,
                r#"-H "Authorization: Bearer sk-test" -H "Content-Type: application/json""#,
                text,
            ]
        );
    }

    #[test]
    fn cursor_after_word_selects_it() {
        assert_eq!(steps("ls| -la"), ["ls", "ls -la"]);
    }

    #[test]
    fn selection_grows_from_partial_selection() {
        let text = "echo hello";
        assert_eq!(expand(text, 6..8), Some(5..10));
    }
}
