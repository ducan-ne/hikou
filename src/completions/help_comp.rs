//! Lazy completions from `--help`.
//!
//! When a command has no useful compspec, flyline runs `<cmd> [sub...] --help`
//! for the subcommand path that is typed, parses the text with flycomp, and
//! caches the result for each path on disk. Only the paths that are typed are
//! asked, so a big tool costs one help run for each subcommand that is used.
//!
//! The help runs in the completion subshell, in a sandbox when the system has
//! one (bubblewrap on Linux, `sandbox-exec` on macOS). The cache keeps the raw
//! help text and is parsed when read, so parser fixes apply to old entries.
//! The cache key includes the binary path and its modification time, so an
//! upgrade asks again.
//!
//! The cached help text of the current subcommand is also the context that the
//! Cursor Tab fallback sends to the model.

use std::path::{Path, PathBuf};

use flycomp::{Arg, Command};
use ratatui::text::Span;

use super::context::CompletionContext;
use crate::active_suggestions::{
    ActiveSuggestionsBuilder, ProcessedSuggestion, SuggestionDescription,
};
use crate::shell::{self, CommandWordInfo};

/// One parsed help text, for one subcommand path.
#[derive(Debug, Clone, Default)]
pub(crate) struct HelpNode {
    /// The raw help text. Empty when the help run failed.
    pub help: String,
    /// The parsed help: flags and subcommands of this level.
    pub command: Command,
}

impl HelpNode {
    fn from_help(help: String) -> Self {
        if help.trim().is_empty() {
            return Self::default();
        }
        Self {
            command: flycomp::parse_help(&help),
            help,
        }
    }
}

/// The node for the subcommand path that a command line has typed.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Resolved {
    /// Subcommand names after the command word, e.g. `["session", "new"]`.
    pub path: Vec<String>,
    /// The flags and subcommands of the deepest subcommand.
    pub command: Command,
    /// Path of the help text that describes `command`. It is a prefix of
    /// `path` when the parent help already lists the subcommand's flags.
    pub help_path: Vec<String>,
    pub help: String,
    /// The flag before the cursor that still waits for its value.
    pub pending_value_flag: Option<Arg>,
    /// A positional word was typed, so later words are not subcommands.
    pub positional_seen: bool,
}

/// An executable that help is read from, and its cache directory.
struct Program {
    /// Name for the help run (the path of the binary).
    binary: String,
    cache_dir: PathBuf,
}

impl Program {
    /// The executable behind `command_word` and the words that an alias adds.
    fn find(command_word: &str) -> Option<(Program, Vec<String>)> {
        let (path, extra_words) = resolve_executable(command_word)?;
        let mtime = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        let basename = Path::new(&path).file_name()?.to_string_lossy().into_owned();
        let key = fnv1a(format!("{path}\0{mtime}").as_bytes());
        let cache_dir = dirs::cache_dir()?
            .join("flyline")
            .join("help")
            .join(format!("{basename}-{key:016x}"));
        Some((
            Program {
                binary: path,
                cache_dir,
            },
            extra_words,
        ))
    }

    fn node_file(&self, path: &[String]) -> PathBuf {
        let name = if path.is_empty() {
            "_".to_string()
        } else {
            // Subcommand names start with an alphanumeric character, so the
            // only character to remove is the path separator.
            path.join(" ").replace('/', "_")
        };
        self.cache_dir.join(format!("{name}.txt"))
    }

    fn load(&self, path: &[String]) -> Option<HelpNode> {
        std::fs::read_to_string(self.node_file(path))
            .ok()
            .map(HelpNode::from_help)
    }

    /// Runs the help of `path` and caches the text. A failed run is cached
    /// too, as an empty file, so it is not run on every key press.
    fn fetch(&self, path: &[String]) -> HelpNode {
        let settings = &crate::settings().flycomp;
        let args: Vec<&str> = path.iter().map(String::as_str).collect();
        // Bash's SIGCHLD handler would reap the help process before flycomp
        // waits for it (ECHILD).
        let _sigchld = crate::SigchldGuard::new();
        let help = flycomp::run_help(
            &self.binary,
            &args,
            settings.sandbox(),
            settings.timeout_ms(),
        )
        .unwrap_or_else(|e| {
            log::info!("help run failed for {} {:?}: {}", self.binary, path, e);
            String::new()
        });
        if let Err(e) = self.store(path, &help) {
            log::warn!("cannot cache help for {} {:?}: {}", self.binary, path, e);
        }
        HelpNode::from_help(help)
    }

    fn store(&self, path: &[String], help: &str) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.cache_dir)?;
        let file = self.node_file(path);
        // Write and rename, so a parallel completion never reads half a file.
        let tmp = file.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&tmp, help)?;
        std::fs::rename(tmp, file)
    }
}

/// Words that run the word after them as the command.
const WRAPPER_WORDS: &[&str] = &[
    "command", "exec", "builtin", "env", "nohup", "time", "noglob",
];

/// What an alias expansion or a wrapper function line runs.
#[derive(Debug, PartialEq)]
enum Forward {
    /// A name to look up again (it can be an alias or a function too).
    Name(String),
    /// After `command`/`exec`: an executable, not an alias or a function.
    Executable(String),
    /// A target that cannot be read without running the shell, like
    /// `command "${BUN_REAL:-bun}"`.
    Unknown,
}

/// The command that `words` run, and the words that they add before the
/// user's words. `words` is an alias expansion, or a function line cut
/// before `"$@"`.
fn forward(words: &[&str]) -> (Forward, Vec<String>) {
    let mut words = words.iter().map(|w| w.trim_end_matches(';')).peekable();
    let mut bypasses_shell = false;
    while let Some(word) = words.peek() {
        let is_assignment = word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        });
        if WRAPPER_WORDS.contains(word) {
            bypasses_shell |= matches!(*word, "command" | "exec");
        } else if !is_assignment {
            break;
        }
        words.next();
    }
    let Some(target) = words.next() else {
        return (Forward::Unknown, Vec::new());
    };
    let plain = !target.is_empty()
        && target
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+'));
    let rest = words.map(str::to_string).collect();
    let target = target.to_string();
    let forward = match (plain, bypasses_shell) {
        (false, _) => Forward::Unknown,
        (true, true) => Forward::Executable(target),
        (true, false) => Forward::Name(target),
    };
    (forward, rest)
}

/// The words of the last line of a function body that passes `"$@"` on, cut
/// before `"$@"`. The last one runs the command; earlier ones are often hooks.
fn forwarding_line(body: &str) -> Option<Vec<&str>> {
    body.lines().rev().find_map(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        let at = words
            .iter()
            .position(|w| matches!(w.trim_end_matches(';'), "\"$@\"" | "$@" | "\"$*\"" | "$*"))?;
        Some(words[..at].to_vec())
    })
}

/// Follows aliases and wrapper functions from `word` to the executable that
/// runs. Returns its path and the words that the aliases and functions add
/// before the user's words.
fn resolve_executable(word: &str) -> Option<(String, Vec<String>)> {
    let mut name = word.to_string();
    let mut extra: Vec<String> = Vec::new();
    for _ in 0..8 {
        let (forward, mut added) = match shell::backend().command_info(&name) {
            CommandWordInfo::File { path, .. } => return Some((path, extra)),
            CommandWordInfo::Alias { expansion, .. } => {
                forward(&expansion.split_whitespace().collect::<Vec<_>>())
            }
            CommandWordInfo::Function { .. } => shell::backend()
                .function_body(&name)
                .and_then(|body| forwarding_line(&body).map(|line| forward(&line)))
                .unwrap_or((Forward::Unknown, Vec::new())),
            _ => return None,
        };
        added.append(&mut extra);
        extra = added;
        let executable = match forward {
            // `alias agy='command agy --flag'`, or a target that is the
            // function itself: the executable with that name.
            Forward::Name(target) if target != name => {
                name = target;
                continue;
            }
            Forward::Name(target) | Forward::Executable(target) => target,
            // `bun() { command "${BUN_REAL:-...}" "$@"; }`: guess the
            // executable with the function's own name.
            Forward::Unknown => name,
        };
        let path = if executable.contains('/') {
            Path::new(&executable).is_file().then_some(executable)?
        } else {
            executable_on_path(&executable)?
        };
        return Some((path, extra));
    }
    None
}

/// The first executable file named `name` in `$PATH`.
fn executable_on_path(name: &str) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    if name.contains('/') {
        return None;
    }
    shell::backend()
        .env_var("PATH")?
        .split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join(name))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .map(|p| p.to_string_lossy().into_owned())
}

/// 64-bit FNV-1a. Stable between builds, unlike `DefaultHasher`.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn find_flag<'a>(command: &'a Command, word: &str) -> Option<&'a Arg> {
    let name = word.split('=').next().unwrap_or(word);
    command
        .args
        .iter()
        .find(|a| a.long.as_deref() == Some(name) || a.short.as_deref() == Some(name))
}

fn find_subcommand<'a>(command: &'a Command, word: &str) -> Option<&'a Command> {
    command
        .subcommands
        .iter()
        .find(|s| s.name.as_deref() == Some(word) || s.aliases.iter().any(|a| a == word))
}

/// Follows `words` (the words after the command word) down the subcommand
/// tree. `get` gives the help node of a path, from the cache or from a help
/// run. A subcommand whose flags the parent help already lists is not asked.
pub(crate) fn resolve(
    words: &[&str],
    mut get: impl FnMut(&[String]) -> Option<HelpNode>,
) -> Option<Resolved> {
    let root = get(&[])?;
    let mut resolved = Resolved {
        path: Vec::new(),
        command: root.command,
        help_path: Vec::new(),
        help: root.help,
        pending_value_flag: None,
        positional_seen: false,
    };
    for word in words {
        if resolved.pending_value_flag.take().is_some() {
            continue;
        }
        if word.starts_with('-') {
            if !word.contains('=')
                && let Some(flag) = find_flag(&resolved.command, word)
                && flag.takes_value()
            {
                resolved.pending_value_flag = Some(flag.clone());
            }
            continue;
        }
        let child = (!resolved.positional_seen)
            .then(|| find_subcommand(&resolved.command, word))
            .flatten();
        let Some(child) = child.cloned() else {
            resolved.positional_seen = true;
            continue;
        };
        resolved.path.push(child.name.clone().unwrap_or_default());
        let listed_inline = !child.args.is_empty() || !child.subcommands.is_empty();
        let fetched = if listed_inline {
            None
        } else {
            get(&resolved.path).filter(|n| !n.help.trim().is_empty())
        };
        match fetched {
            Some(node) => {
                resolved.command = node.command;
                resolved.help_path = resolved.path.clone();
                resolved.help = node.help;
            }
            None => resolved.command = child,
        }
    }
    Some(resolved)
}

fn description(text: Option<&str>) -> SuggestionDescription {
    SuggestionDescription::Static(
        text.filter(|t| !t.is_empty())
            .map(|t| vec![Span::raw(t.to_string())])
            .unwrap_or_default(),
    )
}

/// Suggestions for the word under the cursor from the resolved help node.
/// Empty when help knows nothing useful here, so the caller keeps its
/// default (filename) completions.
pub(crate) fn suggestions(
    resolved: &Resolved,
    word_under_cursor: &str,
) -> Vec<ProcessedSuggestion> {
    let matches = |s: &str| s.starts_with(word_under_cursor);
    if let Some(flag) = &resolved.pending_value_flag {
        return flag
            .value_enum
            .iter()
            .flatten()
            .filter(|v| matches(v))
            .map(|v| ProcessedSuggestion::new(v.as_str(), "", " "))
            .collect();
    }
    if word_under_cursor.starts_with('-') {
        return resolved
            .command
            .args
            .iter()
            .flat_map(|arg| {
                arg.long
                    .iter()
                    .chain(arg.short.iter())
                    .map(move |name| (name, arg.description.as_deref()))
            })
            .filter(|(name, _)| matches(name))
            .map(|(name, desc)| {
                ProcessedSuggestion::new(name.as_str(), "", " ").with_description(description(desc))
            })
            .collect();
    }
    if resolved.positional_seen {
        return Vec::new();
    }
    resolved
        .command
        .subcommands
        .iter()
        .filter_map(|sub| Some((sub.name.as_deref()?, sub.description.as_deref())))
        .filter(|(name, _)| matches(name))
        .map(|(name, desc)| {
            ProcessedSuggestion::new(name, "", " ").with_description(description(desc))
        })
        .collect()
}

/// The words after the command word and before the word under the cursor.
fn words_before_cursor<'a>(ctx: &'a CompletionContext) -> Vec<&'a str> {
    let end = ctx
        .word_under_cursor
        .start
        .saturating_sub(ctx.context.start)
        .min(ctx.context.s.len());
    ctx.context.s[..end].split_whitespace().skip(1).collect()
}

fn enabled_for(command_word: &str) -> bool {
    let settings = &crate::settings().flycomp;
    settings.enabled() && !settings.is_blacklisted(command_word)
}

/// Completions from the help of the typed subcommand path. Runs the help of
/// paths that are not cached yet, so call it only in the completion subshell.
pub(crate) fn complete(
    ctx: &CompletionContext,
    command_word: &str,
) -> Option<ActiveSuggestionsBuilder> {
    if !enabled_for(command_word) {
        return None;
    }
    let (program, extra_words) = Program::find(command_word)?;
    let mut all_words: Vec<&str> = extra_words.iter().map(String::as_str).collect();
    all_words.extend(words_before_cursor(ctx));
    let resolved = resolve(&all_words, |path| {
        Some(program.load(path).unwrap_or_else(|| program.fetch(path)))
    })?;
    let found = suggestions(&resolved, ctx.word_under_cursor.as_ref());
    log::debug!(
        "help completions for {} {:?}: {} suggestions",
        command_word,
        resolved.path,
        found.len()
    );
    (!found.is_empty()).then(|| ActiveSuggestionsBuilder::from_processed(found))
}

/// The cached help of the subcommand path in `context` (one command of the
/// command line), as `(title, help)`, e.g. `("browse session --help", "...")`.
/// Reads the cache only; it never runs a command.
pub(crate) fn cached_help(context: &str) -> Option<(String, String)> {
    let mut words = context.split_whitespace();
    let command_word = words.next()?;
    if !enabled_for(command_word) {
        return None;
    }
    let (program, extra_words) = Program::find(command_word)?;
    let mut all_words: Vec<&str> = extra_words.iter().map(String::as_str).collect();
    all_words.extend(words);
    let resolved = resolve(&all_words, |path| program.load(path))?;
    if resolved.help.trim().is_empty() {
        return None;
    }
    let mut title = vec![command_word.to_string()];
    title.extend(resolved.help_path.iter().cloned());
    title.push("--help".to_string());
    Some((title.join(" "), resolved.help))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn browse_nodes() -> HashMap<Vec<String>, HelpNode> {
        let root_help = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/crates/flycomp/tests/help_texts/browse/help.txt"
        ))
        .unwrap();
        let session_help = "USAGE\n  browse session <subcommand>\n\nSUBCOMMANDS\n  new        Create a session\n  list       List sessions\n\nFLAGS\n  --json     Print JSON\n  --profile <name>  Profile (choices: work, home)\n";
        HashMap::from([
            (
                vec![],
                HelpNode {
                    command: flycomp::parse_help(&root_help),
                    help: root_help,
                },
            ),
            (
                vec!["session".to_string()],
                HelpNode {
                    command: flycomp::parse_help(session_help),
                    help: session_help.to_string(),
                },
            ),
        ])
    }

    #[test]
    fn forward_skips_wrappers_and_keeps_added_words() {
        assert_eq!(
            forward(&["command", "agy", "--dangerously-skip-permissions"]),
            (
                Forward::Executable("agy".into()),
                vec!["--dangerously-skip-permissions".to_string()]
            )
        );
        assert_eq!(forward(&["bun"]), (Forward::Name("bun".into()), vec![]));
        assert_eq!(
            forward(&["FOO=1", "env", "git", "log"]),
            (Forward::Name("git".into()), vec!["log".to_string()])
        );
        assert_eq!(
            forward(&["command", "\"${BUN_REAL:-bun}\""]),
            (Forward::Unknown, vec![])
        );
    }

    #[test]
    fn forwarding_line_finds_the_line_that_passes_arguments_on() {
        let body = "b () \n{ \n    bun \"$@\"\n}\n";
        assert_eq!(forwarding_line(body), Some(vec!["bun"]));
        let body =
            "bun () \n{ \n    __bun_trust_pre \"$@\";\n    command \"${X}/bin/bun\" \"$@\"\n}\n";
        // `__bun_trust_pre "$@"` is a hook; the last line runs bun.
        assert_eq!(
            forwarding_line(body),
            Some(vec!["command", "\"${X}/bin/bun\""])
        );
        assert_eq!(forwarding_line("f () \n{ \n    echo hi\n}\n"), None);
    }

    fn names(sugs: &[ProcessedSuggestion]) -> Vec<&str> {
        sugs.iter().map(|s| s.s.as_str()).collect()
    }

    #[test]
    fn resolves_only_the_typed_path() {
        let nodes = browse_nodes();
        let mut asked = Vec::new();
        let resolved = resolve(&["session"], |path| {
            asked.push(path.to_vec());
            nodes.get(path).cloned()
        })
        .unwrap();
        assert_eq!(resolved.path, vec!["session"]);
        assert_eq!(resolved.help_path, vec!["session"]);
        assert_eq!(asked, vec![vec![], vec!["session".to_string()]]);
        assert_eq!(names(&suggestions(&resolved, "")), vec!["new", "list"]);
        assert_eq!(names(&suggestions(&resolved, "--j")), vec!["--json"]);
    }

    #[test]
    fn inline_flags_of_the_parent_help_are_used_without_a_help_run() {
        let nodes = browse_nodes();
        let mut asked = Vec::new();
        let resolved = resolve(&["install"], |path| {
            asked.push(path.to_vec());
            nodes.get(path).cloned()
        })
        .unwrap();
        // `browse install --help` runs the installer, so it must not be asked.
        assert_eq!(asked, vec![Vec::<String>::new()]);
        assert_eq!(resolved.path, vec!["install"]);
        assert!(resolved.help_path.is_empty());
        let sugs = suggestions(&resolved, "--");
        let flags = names(&sugs);
        assert!(flags.contains(&"--remote"), "{flags:?}");
        assert!(flags.contains(&"--opencode"), "{flags:?}");
    }

    #[test]
    fn root_suggests_subcommands_with_descriptions() {
        let nodes = browse_nodes();
        let resolved = resolve(&[], |path| nodes.get(path).cloned()).unwrap();
        let sugs = suggestions(&resolved, "se");
        assert_eq!(
            names(&sugs),
            vec!["set", "serve", "session", "settings", "secrets"]
        );
        let serve = sugs.iter().find(|s| s.s == "serve").unwrap();
        assert_eq!(
            serve.description,
            SuggestionDescription::Static(vec![Span::raw("Start the local browse relay")])
        );
    }

    #[test]
    fn value_of_a_flag_comes_from_its_choices() {
        let nodes = browse_nodes();
        let resolved = resolve(&["--log-level"], |path| nodes.get(path).cloned()).unwrap();
        assert!(resolved.pending_value_flag.is_some());
        assert_eq!(names(&suggestions(&resolved, "w")), vec!["warn", "warning"]);

        let resolved = resolve(&["session", "--profile"], |path| nodes.get(path).cloned()).unwrap();
        assert_eq!(names(&suggestions(&resolved, "")), vec!["work", "home"]);
    }

    #[test]
    fn positional_word_stops_subcommand_matching() {
        let nodes = browse_nodes();
        let resolved =
            resolve(&["notacommand", "session"], |path| nodes.get(path).cloned()).unwrap();
        assert!(resolved.path.is_empty());
        assert!(resolved.positional_seen);
        assert!(suggestions(&resolved, "").is_empty());
    }
}
