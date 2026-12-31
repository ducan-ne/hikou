//! Next-edit predictions from Cursor Tab (`aiserver.v1.AiService/StreamCpp`).
//!
//! When neither history nor tab completion gives an inline suggestion, hikou
//! sends the command line, the cursor position and context to Cursor's
//! StreamCpp model. The model can insert, delete or replace text anywhere in
//! the command line. A plain append at the cursor shows as ghost text; other
//! edits show as an inline diff that Tab accepts.
//!
//! The context the model sees:
//! - the file: comment sections (the files in the cwd, the last command, the
//!   clipboard history, the `--help` of the command being typed), the recent
//!   and related history, then the command line with the caret;
//! - the edit history of this command line, as Cursor diff records.
//!
//! The model uses comments in the file; it ignores StreamCpp context items.
//!
//! When to ask and what to show follows Cursor's own client (and the
//! Cometix-Tab port of it):
//! - the debounce depends on the last edit: short after a character that
//!   starts the next part of a command, longer after deletions, longest after
//!   pastes and other bulk changes, and longer still while few predictions are
//!   accepted;
//! - the request intent is `typing`, `line_change` (a request after a pause),
//!   or `cursor_prediction` (the next edit after an accepted one);
//! - a prediction is accepted when the command line reaches it, and rejected
//!   when the user dismisses it or edits away from it. Predictions that undo
//!   the last edit, repeat a recently rejected one, or add a lot of text are
//!   not shown.
//!
//! The request is a Connect-RPC (`application/connect+proto`) call over HTTP/2.
//! It runs as a `/usr/bin/curl` child process, so the event loop only polls it
//! and the shell never blocks on the network. The access token goes to curl on
//! stdin (as curl config), so it never shows in the process arguments.
//!
//! Credentials come from the local Cursor login: `CURSOR_ACCESS_TOKEN`,
//! `~/.cursor/auth.json`, or the Cursor desktop `state.vscdb`.

use crate::kill_on_drop_child::KillOnDropChild;
use base64::Engine;
use similar::ChangeTag;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const STREAM_CPP_URL: &str = "https://api2.cursor.sh/aiserver.v1.AiService/StreamCpp";
const CLIENT_VERSION: &str = "3.0.16";
/// The name of the file the model edits.
const FILE_PATH: &str = "commands.sh";
/// Time without changes before a request starts, after deleting, and bulk
/// changes (pastes, undo, accepted suggestions).
const DEBOUNCE_DELETING: Duration = Duration::from_millis(350);
const DEBOUNCE_BULK: Duration = Duration::from_millis(700);
/// The typing debounce adapts to the measured typing rhythm (the average
/// gap between keystrokes): a request fires once typing has paused for
/// this multiple of the rhythm, so continuous typing never fires and slow,
/// deliberate typing still fires promptly. `TRIGGER_CHARS` are natural
/// completion points and fire with a smaller multiplier.
const TYPING_IKI_MULT: f64 = 2.0;
const TRIGGER_IKI_MULT: f64 = 1.3;
/// Clamps of the adaptive debounce in milliseconds.
const MIN_TYPING_DEBOUNCE_MS: f64 = 120.0;
const MAX_TYPING_DEBOUNCE_MS: f64 = 450.0;
const MIN_TRIGGER_DEBOUNCE_MS: f64 = 80.0;
const MAX_TRIGGER_DEBOUNCE_MS: f64 = 300.0;
/// Assumed keystroke gap before enough typing was measured, in milliseconds.
const DEFAULT_IKI_MS: f64 = 150.0;
/// Keystroke gaps outside this range are pauses or paste artifacts, not
/// typing rhythm.
const MIN_IKI_SAMPLE_MS: f64 = 30.0;
const MAX_IKI_SAMPLE_MS: f64 = 1000.0;
/// Weight of the newest gap in the rhythm average.
const IKI_SMOOTHING: f64 = 0.3;
/// The measured rhythm is forgotten after this much idle time.
const IKI_RESET: Duration = Duration::from_secs(10);
/// Characters after which the next part of a command usually starts.
const TRIGGER_CHARS: &[char] = &[' ', '|', '=', '/', '-', '$', '&', ';', '('];
/// A change that inserts or deletes more characters than this is a bulk
/// change, like a paste.
const BULK_CHANGE_CHARS: usize = 20;
/// Below this acceptance rate the debounce is `LOW_ACCEPTANCE_FACTOR` longer.
const LOW_ACCEPTANCE: f64 = 0.3;
const LOW_ACCEPTANCE_FACTOR: f64 = 1.3;
/// Weight of the newest fate in the acceptance rate.
const ACCEPTANCE_SMOOTHING: f64 = 0.2;
/// Number of rejected predictions that are not shown again.
const MAX_REJECTED: usize = 20;
/// A request after this much time without edits has the `line_change` intent.
const LINE_CHANGE_IDLE: Duration = Duration::from_secs(2);
/// Predictions that add more characters than this are not shown.
const MAX_ADDED_CHARS: usize = 300;
const TIMEOUT_SECS: f64 = 4.0;
/// Number of recent unique history commands sent as context above the command
/// line. More context makes the model suggest less often.
const HISTORY_CONTEXT_LINES: usize = 8;
/// Number of older history commands that start with the same command word as
/// the command line, sent above the recent ones.
const RELATED_HISTORY_LINES: usize = 6;
/// History commands longer than this are left out of the context.
const MAX_HISTORY_LINE_LEN: usize = 200;
/// Maximum length of a comment line of a context section.
const MAX_COMMENT_LINE_LEN: usize = 160;
/// Number of edit records of the command line sent to the model.
const MAX_EDIT_RECORDS: usize = 5;
/// Buffers longer than this are not diffed (the diff is quadratic).
const MAX_DIFF_LEN: usize = 4000;

const CONNECT_FLAG_COMPRESSED: u8 = 0x01;
const CONNECT_FLAG_END_STREAM: u8 = 0x02;

// ── Request context ─────────────────────────────────────────────────────────

/// A comment section of the file, like the clipboard history or the
/// `--help` of the command being typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContextSection {
    pub title: String,
    pub text: String,
    /// Non-empty lines of `text` that are sent.
    pub max_lines: usize,
}

/// What the model sees.
pub(crate) struct RequestContext {
    pub cwd: String,
    /// Comment sections, in file order.
    pub sections: Vec<ContextSection>,
    pub history: Vec<String>,
    pub buffer: String,
    /// Byte offset of the cursor in `buffer`.
    pub cursor: usize,
    /// Earlier changes of the command line, oldest first.
    pub edits: Vec<BufferEdit>,
}

/// The history above the command line: older commands that start with the
/// same command word as `buffer`, then the most recent unique commands.
/// `commands` is in time order, and so is the result.
pub(crate) fn history_context<'a>(
    commands: impl DoubleEndedIterator<Item = &'a str> + Clone,
    buffer: &str,
) -> Vec<String> {
    let usable =
        |c: &&str| !c.contains('\n') && c.len() <= MAX_HISTORY_LINE_LEN && !c.trim().is_empty();
    let mut seen = std::collections::HashSet::new();
    let mut recent: Vec<&str> = commands
        .clone()
        .rev()
        .filter(usable)
        .filter(|c| seen.insert(*c))
        .take(HISTORY_CONTEXT_LINES)
        .collect();
    recent.reverse();

    let word = buffer.split_whitespace().next().unwrap_or("");
    let mut related: Vec<&str> = if word.is_empty() {
        Vec::new()
    } else {
        commands
            .rev()
            .filter(usable)
            .filter(|c| c.split_whitespace().next() == Some(word))
            .filter(|c| seen.insert(*c))
            .take(RELATED_HISTORY_LINES)
            .collect()
    };
    related.reverse();
    related
        .into_iter()
        .chain(recent)
        .map(str::to_string)
        .collect()
}

/// One change of the command line: the text before and after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BufferEdit {
    pub before: String,
    pub after: String,
    /// When the change was last extended, in milliseconds since the epoch.
    pub time_ms: u64,
}

/// The kind of the last change of the command line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum EditKind {
    #[default]
    Typing,
    Deleting,
    /// A paste, undo, or accepted suggestion.
    Bulk,
}

impl EditKind {
    /// The kind of the change from `before` to `after`.
    fn of(before: &str, after: &str) -> Self {
        let (start, end) = changed_region(before, after);
        let inserted = after[start..end].chars().count();
        let deleted_end = before.len() - (after.len() - end);
        let deleted = before
            .get(start..deleted_end.max(start))
            .map_or(0, |s| s.chars().count());
        if inserted > BULK_CHANGE_CHARS || deleted > BULK_CHANGE_CHARS {
            Self::Bulk
        } else if inserted == 0 {
            Self::Deleting
        } else {
            Self::Typing
        }
    }
}

/// The changes of the command line in this prompt. Typing in one place makes
/// one record that grows; an edit in another place starts a new record.
#[derive(Debug, Default)]
pub(crate) struct EditHistory {
    records: Vec<BufferEdit>,
    last: Option<String>,
    /// Where the previous change ended, in the buffer after it.
    last_change_end: usize,
    last_kind: EditKind,
    last_change_at: Option<Instant>,
    /// The average gap between keystrokes, in milliseconds.
    iki_ewma_ms: Option<f64>,
}

impl EditHistory {
    pub fn observe(&mut self, buffer: &str) {
        let Some(last) = self.last.replace(buffer.to_string()) else {
            return;
        };
        if last == buffer {
            return;
        }
        let (start, end) = changed_region(&last, buffer);
        self.last_kind = EditKind::of(&last, buffer);
        let now = Instant::now();
        if let Some(prev_at) = self.last_change_at {
            let gap_ms = now.duration_since(prev_at).as_secs_f64() * 1000.0;
            self.iki_ewma_ms = update_iki(self.iki_ewma_ms, gap_ms);
        }
        self.last_change_at = Some(now);
        let time_ms = now_ms();
        let continues = self.records.last().is_some_and(|prev| prev.after == last)
            && start + 1 >= self.last_change_end
            && start <= self.last_change_end + 1;
        self.last_change_end = end;
        if continues && let Some(prev) = self.records.last_mut() {
            prev.after = buffer.to_string();
            prev.time_ms = time_ms;
            if prev.after == prev.before {
                self.records.pop();
            }
            return;
        }
        self.records.push(BufferEdit {
            before: last,
            after: buffer.to_string(),
            time_ms,
        });
        if self.records.len() > MAX_EDIT_RECORDS {
            self.records.remove(0);
        }
    }

    pub fn records(&self) -> &[BufferEdit] {
        &self.records
    }

    pub fn last_kind(&self) -> EditKind {
        self.last_kind
    }

    /// Time since the last change, or `None` before the first one.
    pub fn idle_for(&self) -> Option<Duration> {
        self.last_change_at.map(|at| at.elapsed())
    }

    /// The measured typing rhythm (the average keystroke gap), or the
    /// default before enough typing was measured, in milliseconds.
    pub fn iki_ms(&self) -> f64 {
        self.iki_ewma_ms.unwrap_or(DEFAULT_IKI_MS)
    }
}

/// The rhythm average after a keystroke gap: gaps in the sample range feed
/// the average, very long gaps forget it, and pauses or paste artifacts in
/// between keep it.
fn update_iki(ewma: Option<f64>, gap_ms: f64) -> Option<f64> {
    if gap_ms >= IKI_RESET.as_secs_f64() * 1000.0 {
        None
    } else if (MIN_IKI_SAMPLE_MS..=MAX_IKI_SAMPLE_MS).contains(&gap_ms) {
        Some(match ewma {
            Some(e) => IKI_SMOOTHING * gap_ms + (1.0 - IKI_SMOOTHING) * e,
            None => gap_ms,
        })
    } else {
        ewma
    }
}

/// The byte range in `after` that differs from `before` (common prefix and
/// suffix removed).
fn changed_region(before: &str, after: &str) -> (usize, usize) {
    let prefix = before
        .char_indices()
        .zip(after.chars())
        .find(|((_, a), b)| a != b)
        .map_or(before.len().min(after.len()), |((i, _), _)| i);
    let suffix = before[prefix..]
        .chars()
        .rev()
        .zip(after[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum::<usize>();
    (prefix, after.len() - suffix)
}

// ── Predictions ─────────────────────────────────────────────────────────────

/// A predicted command line for the command line `base`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Prediction {
    pub base: String,
    pub line: String,
}

/// Whether `buffer` is on the way from `base` to `line`: the user typed or
/// deleted part of the predicted edit, so the rest of it still applies.
fn is_between(base: &str, buffer: &str, line: &str) -> bool {
    if buffer == line {
        return false;
    }
    if buffer == base {
        return true;
    }
    if [base, buffer, line].iter().any(|s| s.len() > MAX_DIFF_LEN) {
        return false;
    }
    is_inside_one_change(base, buffer, line)
        || char_distance(base, buffer) + char_distance(buffer, line) == char_distance(base, line)
}

/// Whether `buffer` differs from `base` inside one change of the prediction,
/// and there holds part of the old text (the user deletes it) or the start of
/// the new text (the user types it after deleting the old text).
fn is_inside_one_change(base: &str, buffer: &str, line: &str) -> bool {
    let (start, end) = changed_region(base, buffer);
    // The same region in `base` coordinates.
    let base_end = base.len() - (buffer.len() - end);
    let mut pos = 0;
    let mut segments = diff_segments(base, line).into_iter().peekable();
    while let Some((tag, text)) = segments.next() {
        if tag == ChangeTag::Equal {
            pos += text.len();
            continue;
        }
        let (deleted, inserted) = match tag {
            ChangeTag::Delete => match segments.next_if(|(t, _)| *t == ChangeTag::Insert) {
                Some((_, inserted)) => (text, inserted),
                None => (text, String::new()),
            },
            _ => (String::new(), text),
        };
        let hunk_end = pos + deleted.len();
        if pos <= start && base_end <= hunk_end {
            let Some(now) = buffer.get(pos..hunk_end + buffer.len() - base.len()) else {
                return false;
            };
            return deleted.starts_with(now) || deleted.ends_with(now) || inserted.starts_with(now);
        }
        pos = hunk_end;
    }
    false
}

/// The number of characters to insert and delete to change `a` into `b`.
fn char_distance(a: &str, b: &str) -> usize {
    similar::TextDiff::from_chars(a, b)
        .iter_all_changes()
        .filter(|c| c.tag() != ChangeTag::Equal)
        .count()
}

/// The parts of a change from `old` to `new`: words that changed, with the
/// characters they share at their start and end kept as equal text.
pub(crate) fn diff_segments(old: &str, new: &str) -> Vec<(ChangeTag, String)> {
    let raw = similar::utils::diff_words(similar::Algorithm::Myers, old, new);
    let mut out: Vec<(ChangeTag, String)> = Vec::new();
    let mut push = |tag: ChangeTag, text: &str| {
        if text.is_empty() {
            return;
        }
        match out.last_mut() {
            Some((last, s)) if *last == tag => s.push_str(text),
            _ => out.push((tag, text.to_string())),
        }
    };
    let mut i = 0;
    while i < raw.len() {
        let (tag, text) = raw[i];
        if tag == ChangeTag::Delete
            && let Some((ChangeTag::Insert, inserted)) = raw.get(i + 1)
        {
            let (start, end) = changed_region(text, inserted);
            let deleted_end = text.len() - (inserted.len() - end);
            push(ChangeTag::Equal, &text[..start]);
            push(ChangeTag::Delete, &text[start..deleted_end.max(start)]);
            push(ChangeTag::Insert, &inserted[start..end]);
            push(ChangeTag::Equal, &inserted[end..]);
            i += 2;
            continue;
        }
        push(tag, text);
        i += 1;
    }
    out
}

/// The text `line` adds after the cursor when it only appends to `buffer`
/// there.
pub(crate) fn appended_text<'a>(buffer: &str, cursor: usize, line: &'a str) -> Option<&'a str> {
    (cursor == buffer.len())
        .then(|| line.strip_prefix(buffer))
        .flatten()
        .filter(|rest| !rest.is_empty())
}

/// Where the cursor goes after accepting `line` for `buffer`: after the last
/// change.
pub(crate) fn cursor_after_accept(buffer: &str, line: &str) -> usize {
    let mut pos = 0;
    let mut after_change = line.len();
    for (tag, text) in diff_segments(buffer, line) {
        match tag {
            ChangeTag::Equal => pos += text.len(),
            ChangeTag::Insert => {
                pos += text.len();
                after_change = pos;
            }
            ChangeTag::Delete => after_change = pos,
        }
    }
    after_change
}

// ── State machine owned by the app ──────────────────────────────────────────

/// Why a request is sent (`CppIntentInfo.source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Intent {
    Typing,
    /// The first request after a pause in editing.
    LineChange,
    /// The next edit after an accepted prediction.
    CursorPrediction,
}

impl Intent {
    fn source(self) -> &'static str {
        match self {
            Self::Typing => "typing",
            Self::LineChange => "line_change",
            Self::CursorPrediction => "cursor_prediction",
        }
    }
}

/// What the user did with earlier predictions. It outlives one prompt.
#[derive(Debug)]
pub(crate) struct Feedback {
    /// Moving average of accepted (1) and rejected (0) predictions.
    acceptance: f64,
    /// Rejected predicted command lines, oldest first.
    rejected: std::collections::VecDeque<String>,
}

impl Default for Feedback {
    fn default() -> Self {
        Self {
            acceptance: 0.5,
            rejected: Default::default(),
        }
    }
}

impl Feedback {
    fn record(&mut self, accepted: bool) {
        let fate = if accepted { 1.0 } else { 0.0 };
        self.acceptance =
            ACCEPTANCE_SMOOTHING * fate + (1.0 - ACCEPTANCE_SMOOTHING) * self.acceptance;
    }

    fn accept(&mut self, line: &str) {
        log::debug!("Cursor Tab: accepted {:?}", line);
        self.record(true);
        self.rejected.retain(|l| l != line);
    }

    fn reject(&mut self, line: String) {
        log::debug!("Cursor Tab: rejected {:?}", line);
        self.record(false);
        if !self.rejected.contains(&line) {
            self.rejected.push_back(line);
        }
        if self.rejected.len() > MAX_REJECTED {
            self.rejected.pop_front();
        }
    }

    fn was_rejected(&self, line: &str) -> bool {
        self.rejected.iter().any(|l| l == line)
    }
}

/// The time to wait without changes before asking for `before_cursor` (the
/// command line up to the cursor) after an edit of kind `kind`. Typing
/// scales with the measured typing rhythm `iki_ms`; deleting and bulk
/// changes have fixed longer waits.
fn debounce(kind: EditKind, before_cursor: &str, acceptance: f64, iki_ms: f64) -> Duration {
    let base = match kind {
        EditKind::Typing => {
            let (mult, min, max) = if before_cursor.ends_with(TRIGGER_CHARS) {
                (
                    TRIGGER_IKI_MULT,
                    MIN_TRIGGER_DEBOUNCE_MS,
                    MAX_TRIGGER_DEBOUNCE_MS,
                )
            } else {
                (
                    TYPING_IKI_MULT,
                    MIN_TYPING_DEBOUNCE_MS,
                    MAX_TYPING_DEBOUNCE_MS,
                )
            };
            Duration::from_millis((iki_ms * mult).round().clamp(min, max) as u64)
        }
        EditKind::Deleting => DEBOUNCE_DELETING,
        EditKind::Bulk => DEBOUNCE_BULK,
    };
    if acceptance < LOW_ACCEPTANCE {
        base.mul_f64(LOW_ACCEPTANCE_FACTOR)
    } else {
        base
    }
}

/// A request that starts once its debounce has elapsed.
struct Due {
    buffer: String,
    cursor: usize,
    at: Instant,
    intent: Intent,
}

struct PendingRequest {
    buffer: String,
    provider: crate::ai_provider::ResolvedProvider,
    provider_state: crate::ai_provider::ProviderState,
    request: FileRequest,
    /// The command line before the last edit; a prediction of it undoes the
    /// edit.
    reverted: Option<String>,
    started: Instant,
    child: KillOnDropChild,
    files: TempFiles,
}

/// Debounce, in-flight request, and last answer of Cursor Tab.
#[derive(Default)]
pub(crate) struct CursorTab {
    due: Option<Due>,
    pending: Option<PendingRequest>,
    /// The buffer and cursor of the last request sent, so each is asked once.
    asked: Option<(String, usize)>,
    prediction: Option<Prediction>,
    /// The last accepted prediction, until the request for the next edit.
    accepted: Option<String>,
}

impl std::fmt::Debug for CursorTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorTab")
            .field("due", &self.due.as_ref().map(|d| &d.buffer))
            .field("pending", &self.pending.as_ref().map(|p| &p.buffer))
            .field("prediction", &self.prediction)
            .finish()
    }
}

impl CursorTab {
    /// The predicted command line, while `buffer` is still on the way to it.
    pub fn prediction_for(&self, buffer: &str) -> Option<&str> {
        let p = self.prediction.as_ref()?;
        is_between(&p.base, buffer, &p.line).then_some(p.line.as_str())
    }

    /// Records the fate of the prediction for the new `buffer`: accepted when
    /// the buffer reached it, rejected when the buffer moved away from it.
    pub fn observe(&mut self, buffer: &str, feedback: &mut Feedback) {
        let Some(p) = self.prediction.as_ref() else {
            return;
        };
        if buffer == p.line {
            feedback.accept(&p.line);
            self.accepted = self.prediction.take().map(|p| p.line);
        } else if !is_between(&p.base, buffer, &p.line)
            && let Some(p) = self.prediction.take()
        {
            feedback.reject(p.line);
        }
    }

    /// The user dismissed the shown prediction.
    pub fn reject(&mut self, feedback: &mut Feedback) {
        if let Some(p) = self.prediction.take() {
            feedback.reject(p.line);
        }
    }

    /// Ask the model for `buffer` with the cursor at `cursor` once the buffer
    /// stops changing, or at once for the next edit after an accepted
    /// prediction.
    pub fn schedule(
        &mut self,
        buffer: &str,
        cursor: usize,
        edits: &EditHistory,
        feedback: &Feedback,
    ) {
        if self.accepted.take().is_some_and(|line| line == buffer) {
            self.schedule_after(buffer, cursor, Duration::ZERO, Intent::CursorPrediction);
            return;
        }
        let intent = if edits.idle_for().is_none_or(|d| d >= LINE_CHANGE_IDLE) {
            Intent::LineChange
        } else {
            Intent::Typing
        };
        let before_cursor = &buffer[..floor_char_boundary(buffer, cursor)];
        let delay = debounce(
            edits.last_kind(),
            before_cursor,
            feedback.acceptance,
            edits.iki_ms(),
        );
        self.schedule_after(buffer, cursor, delay, intent);
    }

    fn schedule_after(&mut self, buffer: &str, cursor: usize, delay: Duration, intent: Intent) {
        let already_asked = self
            .due
            .as_ref()
            .is_some_and(|d| d.buffer == buffer && d.cursor == cursor)
            || self
                .asked
                .as_ref()
                .is_some_and(|(b, c)| b == buffer && *c == cursor);
        if already_asked || self.prediction_for(buffer).is_some() {
            return;
        }
        self.pending = None;
        self.due = Some(Due {
            buffer: buffer.to_string(),
            cursor,
            at: Instant::now() + delay,
            intent,
        });
    }

    /// Drop the scheduled and in-flight requests and the prediction.
    pub fn cancel(&mut self) {
        self.due = None;
        self.pending = None;
        self.asked = None;
        self.prediction = None;
        self.accepted = None;
    }

    /// The buffer and cursor of a request whose debounce has elapsed.
    pub fn due_request(&self) -> Option<(&str, usize)> {
        self.due
            .as_ref()
            .filter(|d| Instant::now() >= d.at)
            .map(|d| (d.buffer.as_str(), d.cursor))
    }

    pub fn start(&mut self, ctx: RequestContext) {
        let provider = crate::ai_provider::resolve_provider(crate::settings().ai_provider);
        self.start_with_provider(ctx, provider);
    }

    pub(crate) fn start_with_provider(
        &mut self,
        ctx: RequestContext,
        provider: crate::ai_provider::ResolvedProvider,
    ) {
        let intent = self.due.take().map_or(Intent::Typing, |d| d.intent);
        self.asked = Some((ctx.buffer.clone(), ctx.cursor));
        let request = FileRequest::new(&ctx, intent);
        log::trace!(
            "{} request ({}) file:\n{}",
            provider.name(),
            intent.source(),
            request.contents
        );
        let reverted = ctx
            .edits
            .last()
            .filter(|e| e.after == ctx.buffer)
            .map(|e| e.before.clone());
        let spawned = match provider {
            crate::ai_provider::ResolvedProvider::Cursor => spawn_request(&request)
                .map(|(c, f)| (c, f, crate::ai_provider::ProviderState::Cursor)),
            other => crate::ai_provider::spawn_non_cursor(other, &ctx),
        };
        match spawned {
            Ok((child, files, provider_state)) => {
                self.pending = Some(PendingRequest {
                    buffer: ctx.buffer,
                    provider,
                    provider_state,
                    request,
                    reverted,
                    started: Instant::now(),
                    child,
                    files,
                });
            }
            Err(e) => log::warn!("{}: {}", provider.name(), e),
        }
    }

    /// Returns `true` when an answer has arrived and the prediction may have
    /// changed.
    pub fn poll(&mut self, feedback: &Feedback) -> bool {
        let Some(pending) = self.pending.as_mut() else {
            return false;
        };
        let provider_name = pending.provider.name();
        let exited = match pending.child.try_wait() {
            Ok(Some(status)) => Some(status),
            Ok(None) => None,
            Err(e) => {
                log::warn!("{provider_name}: try_wait failed: {e}");
                self.pending = None;
                return false;
            }
        };
        let raw = std::fs::read(&pending.files.response).unwrap_or_default();
        let elapsed = pending.started.elapsed();
        let line = match pending.provider_state {
            crate::ai_provider::ProviderState::Cursor => {
                // Parse whatever curl has written so far. StreamCpp flushes the edit
                // frames early but holds the stream open, so waiting for curl to exit
                // used to discard predictions whenever --max-time cut the stream
                // first (curl exit 28). Complete frames parse fine off the partial
                // file; a truncated trailing frame is simply ignored.
                let edits = match decode_envelopes(&raw) {
                    Ok(msgs) => group_primary_edits(&msgs),
                    Err(e) => {
                        if exited.is_some() {
                            log::warn!("{provider_name}: {e}");
                            self.pending = None;
                        }
                        return false;
                    }
                };
                predicted_buffer(&pending.request, &edits)
            }
            ref state => match crate::ai_provider::parse_non_cursor(
                state,
                &raw,
                exited.is_some(),
                &pending.buffer,
            ) {
                Ok(pred) => pred,
                Err(e) => {
                    if exited.is_some() {
                        log::warn!("{provider_name}: {e}");
                        self.pending = None;
                    }
                    return false;
                }
            },
        };
        let Some(line) = line else {
            // No usable prediction in the frames so far. If the child is still
            // running, more output may arrive; once it has exited, this is
            // final. Dropping the pending request kills the child.
            if let Some(status) = exited {
                if !status.success() {
                    log::warn!("{provider_name}: exited with {status}");
                } else {
                    log::debug!(
                        "{provider_name}: no prediction for {:?} ({elapsed:?})",
                        pending.buffer
                    );
                }
                self.pending = None;
            }
            return false;
        };
        // A complete prediction arrived. Drop the pending request: if curl is
        // still holding the stream open, killing it is exactly what we want.
        let pending = self.pending.take().expect("pending checked above");
        let base = pending.buffer.clone();
        let reverted = pending.reverted.clone();
        drop(pending);
        if reverted.as_deref() == Some(line.as_str()) {
            log::debug!("{provider_name}: {:?} undoes the last edit", line);
            return false;
        }
        if feedback.was_rejected(&line) {
            log::debug!("{provider_name}: {:?} was rejected before", line);
            return false;
        }
        log::info!(
            "{provider_name} prediction for {:?}: {:?} ({elapsed:?})",
            base,
            line
        );
        self.prediction = Some(Prediction { base, line });
        true
    }
}

// ── The file the model edits ────────────────────────────────────────────────

/// The request for one prompt: the file contents, where the command line
/// starts in it, and the caret.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileRequest {
    contents: String,
    /// 0-indexed line of the first line of the command line.
    buffer_line: usize,
    /// 0-indexed caret line and UTF-16 column.
    caret: (usize, usize),
    /// Cursor diff records of the command line edits, with the time of each
    /// in milliseconds since the epoch.
    diff_records: Vec<(String, u64)>,
    cwd: String,
    intent: Intent,
}

impl FileRequest {
    /// The file: a cwd comment, the context sections as comments, the
    /// history, and the command line last.
    fn new(ctx: &RequestContext, intent: Intent) -> Self {
        let mut contents = format!("# cwd: {}\n", ctx.cwd);
        for section in &ctx.sections {
            contents.push_str(&format!("# {}:\n", section.title));
            for line in section
                .text
                .lines()
                .map(str::trim_end)
                .filter(|l| !l.trim().is_empty())
                .take(section.max_lines)
            {
                let line: String = line.chars().take(MAX_COMMENT_LINE_LEN).collect();
                contents.push_str(&format!("#   {line}\n"));
            }
        }
        for cmd in &ctx.history {
            contents.push_str(cmd);
            contents.push('\n');
        }
        let buffer_line = contents.matches('\n').count();
        contents.push_str(&ctx.buffer);

        let cursor = floor_char_boundary(&ctx.buffer, ctx.cursor);
        let before_cursor = &ctx.buffer[..cursor];
        let caret_line = buffer_line + before_cursor.matches('\n').count();
        let caret_col = before_cursor
            .rsplit('\n')
            .next()
            .unwrap_or("")
            .encode_utf16()
            .count();

        let diff_records = ctx
            .edits
            .iter()
            .map(|e| (diff_record(&e.before, &e.after, buffer_line), e.time_ms))
            .filter(|(r, _)| !r.is_empty())
            .collect();
        Self {
            contents,
            buffer_line,
            caret: (caret_line, caret_col),
            diff_records,
            cwd: ctx.cwd.clone(),
            intent,
        }
    }
}

pub(crate) fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// A Cursor diff record (`3-|old line` / `3+|new line`) for one change of the
/// command line, which starts at the 0-indexed file line `first_line`.
fn diff_record(before: &str, after: &str, first_line: usize) -> String {
    let old: Vec<&str> = before.split('\n').collect();
    let new: Vec<&str> = after.split('\n').collect();
    let mut record = String::new();
    for i in 0..old.len().max(new.len()) {
        let (o, n) = (old.get(i), new.get(i));
        if o == n {
            continue;
        }
        let line = first_line + i + 1;
        if let Some(o) = o {
            record.push_str(&format!("{line}-|{o}\n"));
        }
        if let Some(n) = n {
            record.push_str(&format!("{line}+|{n}\n"));
        }
    }
    record
}

/// The command line after the model's edits, or `None` when the edits do not
/// change it. Edits of the history above it are ignored, and so are lines the
/// model adds after it.
fn predicted_buffer(req: &FileRequest, edits: &[LineEdit]) -> Option<String> {
    let lines: Vec<&str> = req.contents.split('\n').collect();
    let first = req.buffer_line + 1; // 1-indexed
    let last = lines.len();
    let mut buffer: Vec<String> = lines[req.buffer_line..]
        .iter()
        .map(|l| l.to_string())
        .collect();
    // Apply from the bottom up, so earlier line numbers stay valid.
    let mut edits: Vec<&LineEdit> = edits
        .iter()
        .filter(|e| e.start <= last && e.end >= first)
        .collect();
    edits.sort_by_key(|e| std::cmp::Reverse(e.start));
    for e in edits {
        let text = e.text.strip_suffix('\n').unwrap_or(&e.text);
        let new_lines: Vec<&str> = text.split('\n').collect();
        // The part of the edit above the command line rewrites history.
        let skip = first.saturating_sub(e.start);
        let start = e.start.max(first) - first;
        let end = e.end.min(last) - first; // inclusive
        let replaced = end + 1 - start;
        let new_lines = new_lines.get(skip..).unwrap_or(&[]);
        // Lines after the command line are new commands, not part of it.
        let keep = if e.end >= last {
            new_lines.len().min(replaced)
        } else {
            new_lines.len()
        };
        buffer.splice(start..=end, new_lines[..keep].iter().map(|l| l.to_string()));
    }
    let predicted = buffer.join("\n");
    let current = lines[req.buffer_line..].join("\n");
    let changed = predicted.trim_end() != current.trim_end() && !predicted.trim().is_empty();
    (changed && is_plausible_edit(&current, &predicted)).then_some(predicted)
}

/// Whether `predicted` keeps at least half of the characters of `current` and
/// adds at most `MAX_ADDED_CHARS`. A prediction that throws away most of what
/// the user typed is a different command, not an edit of it; one that adds a
/// lot of text is a guess.
pub(crate) fn is_plausible_edit(current: &str, predicted: &str) -> bool {
    if current.len() > MAX_DIFF_LEN || predicted.len() > MAX_DIFF_LEN {
        return false;
    }
    let total = current.chars().count();
    let (mut kept, mut added) = (0, 0);
    for change in similar::TextDiff::from_chars(current, predicted).iter_all_changes() {
        match change.tag() {
            ChangeTag::Equal => kept += 1,
            ChangeTag::Insert => added += 1,
            ChangeTag::Delete => {}
        }
    }
    kept * 2 >= total && added <= MAX_ADDED_CHARS
}

// ── curl child process ──────────────────────────────────────────────────────

/// Request body and response files of one request, removed on drop.
pub(crate) struct TempFiles {
    pub body: PathBuf,
    pub response: PathBuf,
}

impl Drop for TempFiles {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.body);
        let _ = std::fs::remove_file(&self.response);
    }
}

pub(crate) fn private_temp_path(kind: &str) -> PathBuf {
    std::env::temp_dir().join(format!("hikou-cursor-{}-{}", uuid::Uuid::now_v7(), kind))
}

pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)
}

pub(crate) fn curl_config_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn spawn_request(req: &FileRequest) -> Result<(KillOnDropChild, TempFiles), String> {
    let token = access_token()?;
    let request = encode_request(req);

    let files = TempFiles {
        body: private_temp_path("body"),
        response: private_temp_path("response"),
    };
    write_private_file(&files.body, &connect_envelope(&request))
        .map_err(|e| format!("cannot write request body: {e}"))?;
    // curl creates the output file; make sure it does not exist.
    let _ = std::fs::remove_file(&files.response);

    let headers = [
        format!("authorization: Bearer {token}"),
        format!("x-cursor-checksum: {}", checksum(now_ms(), "hi")),
        "content-type: application/connect+proto".to_string(),
        "connect-protocol-version: 1".to_string(),
        format!("x-cursor-client-version: {CLIENT_VERSION}"),
        "x-cursor-client-type: vscode".to_string(),
        "x-cursor-streaming: true".to_string(),
    ];
    let mut config = String::new();
    for h in &headers {
        config.push_str(&format!("header = {}\n", curl_config_quote(h)));
    }
    config.push_str(&format!(
        "data-binary = {}\n",
        curl_config_quote(&format!("@{}", files.body.display()))
    ));
    config.push_str(&format!(
        "output = {}\n",
        curl_config_quote(&files.response.display().to_string())
    ));
    config.push_str(&format!("url = {}\n", curl_config_quote(STREAM_CPP_URL)));

    let mut child = Command::new("/usr/bin/curl")
        .args(["-sS", "--fail", "--http2", "-X", "POST"])
        .args(["--max-time", &format!("{TIMEOUT_SECS:.1}")])
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot spawn curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // The config is small, so this write does not block on the pipe.
        stdin
            .write_all(config.as_bytes())
            .map_err(|e| format!("cannot write curl config: {e}"))?;
    }
    Ok((KillOnDropChild::new(child), files))
}

// ── Credentials ─────────────────────────────────────────────────────────────

#[derive(Clone)]
struct Token {
    value: String,
    exp: Option<u64>,
}

impl Token {
    fn is_fresh(&self) -> bool {
        self.exp.is_none_or(|exp| exp > now_secs() + 60)
    }
}

static TOKEN_CACHE: Mutex<Option<Token>> = Mutex::new(None);

pub(crate) fn has_credentials() -> bool {
    if let Ok(cache) = TOKEN_CACHE.lock()
        && cache.as_ref().is_some_and(Token::is_fresh)
    {
        return true;
    }
    if std::env::var("CURSOR_ACCESS_TOKEN").is_ok_and(|t| !t.trim().is_empty()) {
        return true;
    }
    if let Some(home) = dirs::home_dir() {
        if home.join(".cursor/auth.json").exists() {
            return true;
        }
        let db_base = if cfg!(target_os = "macos") {
            home.join("Library/Application Support/Cursor")
        } else {
            home.join(".config/Cursor")
        };
        if db_base.join("User/globalStorage/state.vscdb").exists() {
            return true;
        }
    }
    false
}

fn access_token() -> Result<String, String> {
    let mut cache = TOKEN_CACHE.lock().map_err(|_| "token cache poisoned")?;
    if let Some(t) = cache.as_ref().filter(|t| t.is_fresh()) {
        return Ok(t.value.clone());
    }
    let best = token_sources()
        .into_iter()
        .filter(Token::is_fresh)
        .max_by_key(|t| t.exp.unwrap_or(u64::MAX))
        .ok_or("no valid Cursor login found (CURSOR_ACCESS_TOKEN, ~/.cursor/auth.json, Cursor state.vscdb)")?;
    *cache = Some(best.clone());
    Ok(best.value)
}

fn token_sources() -> Vec<Token> {
    let mut tokens = Vec::new();
    if let Ok(t) = std::env::var("CURSOR_ACCESS_TOKEN") {
        tokens.push(t);
    }
    if let Some(home) = dirs::home_dir() {
        if let Some(t) = std::fs::read_to_string(home.join(".cursor/auth.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|v| v.get("accessToken")?.as_str().map(str::to_string))
        {
            tokens.push(t);
        }
        if let Some(t) = read_state_vscdb(&home) {
            tokens.push(t);
        }
    }
    tokens
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .map(|value| Token {
            exp: jwt_exp(&value),
            value,
        })
        .collect()
}

fn read_state_vscdb(home: &Path) -> Option<String> {
    let base = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Cursor")
    } else {
        home.join(".config/Cursor")
    };
    let db = base.join("User/globalStorage/state.vscdb");
    if !db.exists() {
        return None;
    }
    let out = Command::new("sqlite3")
        .arg("-readonly")
        .arg(&db)
        .arg("SELECT value FROM ItemTable WHERE key = 'cursorAuth/accessToken' LIMIT 1;")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub(crate) fn jwt_exp(token: &str) -> Option<u64> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()?
        .get("exp")?
        .as_u64()
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The `x-cursor-checksum` header: an obfuscated timestamp and the machine id.
fn checksum(timestamp_ms: u64, machine_id: &str) -> String {
    let mut bytes: [u8; 6] = std::array::from_fn(|i| (timestamp_ms >> (40 - 8 * i)) as u8);
    let mut w: u8 = 165;
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = (*b ^ w).wrapping_add(i as u8);
        w = *b;
    }
    format!(
        "{}{}",
        base64::engine::general_purpose::STANDARD.encode(bytes),
        machine_id
    )
}

// ── Protobuf request ────────────────────────────────────────────────────────

fn push_varint(buf: &mut Vec<u8>, mut val: u64) {
    loop {
        let byte = (val & 0x7f) as u8;
        val >>= 7;
        if val == 0 {
            buf.push(byte);
            return;
        }
        buf.push(byte | 0x80);
    }
}

fn push_tag(buf: &mut Vec<u8>, field: u32, wire_type: u8) {
    push_varint(buf, (u64::from(field) << 3) | u64::from(wire_type));
}

fn push_varint_field(buf: &mut Vec<u8>, field: u32, val: u64) {
    push_tag(buf, field, 0);
    push_varint(buf, val);
}

fn push_double_field(buf: &mut Vec<u8>, field: u32, val: f64) {
    push_tag(buf, field, 1);
    buf.extend_from_slice(&val.to_le_bytes());
}

fn push_bytes_field(buf: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    push_tag(buf, field, 2);
    push_varint(buf, bytes.len() as u64);
    buf.extend_from_slice(bytes);
}

/// A `StreamCppRequest` for the shell-script file of `req`: the file with the
/// caret, the cwd as the workspace root, the diff history of the command line
/// (`file_diff_histories`) and the intent.
fn encode_request(req: &FileRequest) -> Vec<u8> {
    let mut pos = Vec::new();
    push_varint_field(&mut pos, 1, req.caret.0 as u64);
    push_varint_field(&mut pos, 2, req.caret.1 as u64);

    let mut file = Vec::new();
    push_bytes_field(&mut file, 1, FILE_PATH.as_bytes());
    push_bytes_field(&mut file, 2, req.contents.as_bytes());
    push_bytes_field(&mut file, 3, &pos);
    push_bytes_field(&mut file, 5, b"shellscript");
    push_varint_field(&mut file, 8, req.contents.split('\n').count() as u64);
    push_varint_field(&mut file, 14, req.diff_records.len() as u64 + 1);
    push_bytes_field(&mut file, 19, req.cwd.as_bytes());
    push_bytes_field(&mut file, 20, b"\n");

    let mut req_buf = Vec::new();
    push_bytes_field(&mut req_buf, 1, &file);

    if !req.diff_records.is_empty() {
        let mut hist = Vec::new();
        push_bytes_field(&mut hist, 1, FILE_PATH.as_bytes());
        for (record, _) in &req.diff_records {
            push_bytes_field(&mut hist, 2, record.as_bytes());
        }
        for (_, time_ms) in &req.diff_records {
            push_double_field(&mut hist, 3, *time_ms as f64);
        }
        push_bytes_field(&mut req_buf, 7, &hist);
    }

    let mut intent = Vec::new();
    push_bytes_field(&mut intent, 1, req.intent.source().as_bytes());
    push_bytes_field(&mut req_buf, 16, &intent);
    push_varint_field(&mut req_buf, 17, 1); // enable_more_context
    push_varint_field(&mut req_buf, 27, 1);
    push_varint_field(&mut req_buf, 28, 1);
    req_buf
}

fn connect_envelope(payload: &[u8]) -> Vec<u8> {
    let mut env = Vec::with_capacity(5 + payload.len());
    env.push(0);
    env.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    env.extend_from_slice(payload);
    env
}

// ── Protobuf response ───────────────────────────────────────────────────────

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ResponseMsg {
    text: String,
    done_stream: bool,
    /// 1-indexed inclusive line range.
    range_to_replace: Option<(usize, usize)>,
    has_cursor_prediction_target: bool,
    done_edit: bool,
    begin_edit: bool,
    should_remove_leading_eol: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LineEdit {
    /// 1-indexed inclusive line range. `start > end` inserts before `start`.
    start: usize,
    end: usize,
    text: String,
}

fn decode_envelopes(raw: &[u8]) -> Result<Vec<ResponseMsg>, String> {
    let mut offset = 0;
    let mut messages = Vec::new();
    while offset + 5 <= raw.len() {
        let flags = raw[offset];
        let len = u32::from_be_bytes([
            raw[offset + 1],
            raw[offset + 2],
            raw[offset + 3],
            raw[offset + 4],
        ]) as usize;
        offset += 5;
        let Some(payload) = raw.get(offset..offset + len) else {
            break;
        };
        offset += len;
        if flags & CONNECT_FLAG_END_STREAM != 0 {
            let end: serde_json::Value = serde_json::from_slice(payload).unwrap_or_default();
            if let Some(err) = end.get("error") {
                return Err(format!("StreamCpp error: {err}"));
            }
            break;
        }
        if flags & CONNECT_FLAG_COMPRESSED != 0 {
            return Err("StreamCpp returned a compressed frame".into());
        }
        messages.push(decode_response(payload)?);
    }
    Ok(messages)
}

fn read_varint(bytes: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut result = 0u64;
    for shift in (0..64).step_by(7) {
        let b = *bytes.get(*pos).ok_or("protobuf: unexpected EOF")?;
        *pos += 1;
        result |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(result);
        }
    }
    Err("protobuf: varint overflow".into())
}

fn read_bytes<'a>(bytes: &'a [u8], pos: &mut usize) -> Result<&'a [u8], String> {
    let len = read_varint(bytes, pos)? as usize;
    let slice = bytes
        .get(*pos..pos.saturating_add(len))
        .ok_or("protobuf: field exceeds buffer")?;
    *pos += len;
    Ok(slice)
}

fn skip_field(bytes: &[u8], pos: &mut usize, wire_type: u8) -> Result<(), String> {
    match wire_type {
        0 => read_varint(bytes, pos).map(drop),
        1 => {
            *pos += 8;
            Ok(())
        }
        2 => read_bytes(bytes, pos).map(drop),
        5 => {
            *pos += 4;
            Ok(())
        }
        other => Err(format!("protobuf: unsupported wire type {other}")),
    }
}

/// Calls `f(field, wire_type, bytes, pos)` for each field; `f` must consume
/// the field it handles and return `false` for fields it does not handle.
fn for_each_field(
    bytes: &[u8],
    mut f: impl FnMut(u32, u8, &[u8], &mut usize) -> Result<bool, String>,
) -> Result<(), String> {
    let mut pos = 0;
    while pos < bytes.len() {
        let tag = read_varint(bytes, &mut pos)?;
        let field = (tag >> 3) as u32;
        let wire_type = (tag & 7) as u8;
        if !f(field, wire_type, bytes, &mut pos)? {
            skip_field(bytes, &mut pos, wire_type)?;
        }
    }
    Ok(())
}

fn decode_response(bytes: &[u8]) -> Result<ResponseMsg, String> {
    let mut msg = ResponseMsg::default();
    for_each_field(bytes, |field, wt, b, pos| {
        match (field, wt) {
            (1, 2) => msg.text = String::from_utf8_lossy(read_bytes(b, pos)?).into_owned(),
            (4, 0) => msg.done_stream = read_varint(b, pos)? != 0,
            (11, 2) => {
                let sub = read_bytes(b, pos)?;
                let (mut start, mut end) = (1, 1);
                for_each_field(sub, |field, wt, b, pos| {
                    match (field, wt) {
                        (1, 0) => start = read_varint(b, pos)? as usize,
                        (2, 0) => end = read_varint(b, pos)? as usize,
                        _ => return Ok(false),
                    }
                    Ok(true)
                })?;
                msg.range_to_replace = Some((start, end));
            }
            (12, 2) => {
                read_bytes(b, pos)?;
                msg.has_cursor_prediction_target = true;
            }
            (13, 0) => msg.done_edit = read_varint(b, pos)? != 0,
            (15, 0) => msg.begin_edit = read_varint(b, pos)? != 0,
            (16, 0) => msg.should_remove_leading_eol = read_varint(b, pos)? != 0,
            _ => return Ok(false),
        }
        Ok(true)
    })?;
    Ok(msg)
}

/// The edits the model streams before its `cursorPredictionTarget` (the jump to
/// a next edit, which a single command line has no use for).
fn group_primary_edits(messages: &[ResponseMsg]) -> Vec<LineEdit> {
    let mut edits = Vec::new();
    let mut current: Option<((usize, usize), String, bool)> = None;
    let flush = |current: &mut Option<((usize, usize), String, bool)>, edits: &mut Vec<_>| {
        if let Some(((start, end), text, remove_eol)) = current.take() {
            let text = if remove_eol {
                text.strip_prefix("\r\n")
                    .or_else(|| text.strip_prefix('\n'))
                    .unwrap_or(&text)
                    .to_string()
            } else {
                text
            };
            edits.push(LineEdit { start, end, text });
        }
    };
    for msg in messages {
        if msg.has_cursor_prediction_target {
            break;
        }
        if msg.begin_edit || msg.range_to_replace.is_some() {
            flush(&mut current, &mut edits);
        }
        if let Some(range) = msg.range_to_replace {
            current = Some((range, String::new(), false));
        }
        if let Some((_, text, remove_eol)) = current.as_mut() {
            *remove_eol |= msg.should_remove_leading_eol;
            text.push_str(&msg.text);
        }
        if msg.done_edit {
            flush(&mut current, &mut edits);
        }
        if msg.done_stream {
            break;
        }
    }
    flush(&mut current, &mut edits);
    edits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(start: usize, end: usize, text: &str) -> LineEdit {
        LineEdit {
            start,
            end,
            text: text.to_string(),
        }
    }

    fn buffer_edit(before: &str, after: &str) -> BufferEdit {
        BufferEdit {
            before: before.into(),
            after: after.into(),
            time_ms: 7,
        }
    }

    /// The before and after text of the records of `h`.
    fn texts(h: &EditHistory) -> Vec<(&str, &str)> {
        h.records()
            .iter()
            .map(|e| (e.before.as_str(), e.after.as_str()))
            .collect()
    }

    fn ctx(history: &[&str], buffer: &str, cursor: usize) -> RequestContext {
        RequestContext {
            cwd: "/tmp".into(),
            sections: Vec::new(),
            history: history.iter().map(|h| h.to_string()).collect(),
            buffer: buffer.into(),
            cursor,
            edits: Vec::new(),
        }
    }

    #[test]
    fn file_puts_sections_above_history_as_comments() {
        let mut c = ctx(&["ls"], "browse session n", 16);
        c.sections = vec![ContextSection {
            title: "browse session --help".into(),
            text: "USAGE\n  browse session <subcommand>\n\n  new   Create a session\n  old   Not sent\n"
                .into(),
            max_lines: 3,
        }];
        let req = FileRequest::new(&c, Intent::Typing);
        assert_eq!(
            req.contents,
            "# cwd: /tmp\n# browse session --help:\n#   USAGE\n#     browse session <subcommand>\n#     new   Create a session\nls\nbrowse session n"
        );
        assert_eq!(req.buffer_line, 6);
        assert_eq!(req.caret, (6, 16));
    }

    #[test]
    fn caret_follows_the_cursor_in_a_multiline_buffer() {
        let req = FileRequest::new(&ctx(&["ls"], "echo é\nfor x in y", 9), Intent::Typing);
        // `# cwd`, `ls`, then the buffer on lines 2 and 3.
        assert_eq!(req.buffer_line, 2);
        assert_eq!(req.caret, (3, 1));
    }

    #[test]
    fn diff_records_number_the_lines_of_the_file() {
        let mut c = ctx(&["ls"], "git status", 10);
        c.edits = vec![buffer_edit("git stauts", "git status")];
        let req = FileRequest::new(&c, Intent::Typing);
        assert_eq!(
            req.diff_records,
            vec![("3-|git stauts\n3+|git status\n".to_string(), 7)]
        );
    }

    fn predict(history: &[&str], buffer: &str, edits: &[LineEdit]) -> Option<String> {
        predicted_buffer(
            &FileRequest::new(&ctx(history, buffer, buffer.len()), Intent::Typing),
            edits,
        )
    }

    #[test]
    fn prediction_continues_the_line() {
        assert_eq!(
            predict(
                &["ls -la"],
                "git sta",
                &[edit(3, 3, "git status --short\n")]
            )
            .as_deref(),
            Some("git status --short")
        );
    }

    #[test]
    fn prediction_can_replace_and_delete_before_the_caret() {
        assert_eq!(
            predict(&["ls"], "gti status", &[edit(3, 3, "git status\n")]).as_deref(),
            Some("git status")
        );
        assert_eq!(
            predict(
                &["ls"],
                "git commit -m \"wip\" --amend",
                &[edit(3, 3, "git commit --amend\n")]
            )
            .as_deref(),
            Some("git commit --amend")
        );
    }

    #[test]
    fn prediction_ignores_history_edits_and_new_lines_after() {
        assert_eq!(predict(&["ls"], "git sta", &[edit(2, 2, "ls -la\n")]), None);
        assert_eq!(
            predict(&["ls"], "git status", &[edit(4, 3, "git push\n")]),
            None
        );
        assert_eq!(
            predict(
                &["ls"],
                "git status",
                &[edit(3, 3, "git status -s\ngit push\n")]
            )
            .as_deref(),
            Some("git status -s")
        );
        assert_eq!(
            predict(&["ls"], "git sta", &[edit(2, 3, "ls -la\ngit status\n")]).as_deref(),
            Some("git status")
        );
    }

    #[test]
    fn prediction_that_drops_most_of_the_line_is_rejected() {
        assert_eq!(
            predict(&["ls"], "docker compose up", &[edit(3, 3, "ls -la\n")]),
            None
        );
    }

    #[test]
    fn prediction_stays_while_the_user_types_toward_it() {
        let tab = CursorTab {
            prediction: Some(Prediction {
                base: "git commit -m \"wip\"".into(),
                line: "git commit -m \"fix\"".into(),
            }),
            ..CursorTab::default()
        };
        assert!(tab.prediction_for("git commit -m \"wip\"").is_some());
        // Deleted part of "wip", as the prediction does.
        assert!(tab.prediction_for("git commit -m \"\"").is_some());
        assert!(tab.prediction_for("git commit -m \"f\"").is_some());
        // Typed something else.
        assert!(tab.prediction_for("git commit -m \"wipe\"").is_none());
        assert!(tab.prediction_for("git commit -m \"fix\"").is_none());
    }

    #[test]
    fn diff_segments_show_changed_words() {
        use ChangeTag::*;
        let seg = |t: ChangeTag, s: &str| (t, s.to_string());
        assert_eq!(
            diff_segments("git commit -m \"wip\"", "git commit -m \"fix: parser\""),
            vec![
                seg(Equal, "git commit -m \""),
                seg(Delete, "wip"),
                seg(Insert, "fix: parser"),
                seg(Equal, "\""),
            ]
        );
        assert_eq!(
            diff_segments("gti status", "git status"),
            vec![
                seg(Equal, "g"),
                seg(Delete, "ti"),
                seg(Insert, "it"),
                seg(Equal, " status")
            ]
        );
        assert_eq!(
            diff_segments("ls -la", "ls"),
            vec![seg(Equal, "ls"), seg(Delete, " -la")]
        );
    }

    #[test]
    fn cursor_goes_after_the_last_change() {
        assert_eq!(cursor_after_accept("gti status", "git status"), 3);
        assert_eq!(cursor_after_accept("ls", "ls -la"), 6);
        assert_eq!(cursor_after_accept("ls -la /tmp", "ls /tmp"), 3);
    }

    #[test]
    fn appended_text_needs_the_cursor_at_the_end() {
        assert_eq!(appended_text("git st", 6, "git status"), Some("atus"));
        assert_eq!(appended_text("git st", 3, "git status"), None);
        assert_eq!(appended_text("gti", 3, "git"), None);
    }

    #[test]
    fn edit_history_groups_typing_in_one_place() {
        let mut h = EditHistory::default();
        for b in ["git", "git ", "git s", "git st"] {
            h.observe(b);
        }
        assert_eq!(texts(&h), [("git", "git st")]);
        // An edit at the start is a new record.
        h.observe("sgit st");
        assert_eq!(h.records().len(), 2);
        assert_eq!(h.records()[1].before, "git st");
    }

    #[test]
    fn edit_history_splits_a_rename_in_the_middle_from_typing() {
        let mut h = EditHistory::default();
        let mut line = String::new();
        h.observe(&line);
        for c in "run --name web -v web:/d".chars() {
            line.push(c);
            h.observe(&line);
        }
        // Move back after "web" and change it to "api".
        for b in [
            "run --name we -v web:/d",
            "run --name w -v web:/d",
            "run --name  -v web:/d",
            "run --name a -v web:/d",
            "run --name ap -v web:/d",
            "run --name api -v web:/d",
        ] {
            h.observe(b);
        }
        assert_eq!(
            texts(&h),
            [
                ("", "run --name web -v web:/d"),
                ("run --name web -v web:/d", "run --name api -v web:/d"),
            ]
        );
    }

    #[test]
    fn edit_kind_tells_typing_deleting_and_bulk_changes_apart() {
        assert_eq!(EditKind::of("git st", "git sta"), EditKind::Typing);
        assert_eq!(EditKind::of("gti", "git"), EditKind::Typing);
        assert_eq!(EditKind::of("git sta", "git st"), EditKind::Deleting);
        let pasted = "https://github.com/ducan-ne/hikou";
        assert_eq!(
            EditKind::of("git clone ", &format!("git clone {pasted}")),
            EditKind::Bulk
        );
        assert_eq!(
            EditKind::of("docker compose up --build -d", "docker"),
            EditKind::Bulk
        );
    }

    #[test]
    fn debounce_depends_on_the_last_edit_rhythm_and_acceptance() {
        let iki = DEFAULT_IKI_MS;
        let typing = debounce(EditKind::Typing, "git st", 0.5, iki);
        let trigger = debounce(EditKind::Typing, "git ", 0.5, iki);
        assert_eq!(
            typing,
            Duration::from_millis((iki * TYPING_IKI_MULT) as u64)
        );
        assert_eq!(
            trigger,
            Duration::from_millis((iki * TRIGGER_IKI_MULT) as u64)
        );
        assert!(trigger < typing);
        assert_eq!(debounce(EditKind::Typing, "ls -", 0.5, iki), trigger);
        // A fast rhythm fires sooner, a slow one later, both clamped.
        assert_eq!(
            debounce(EditKind::Typing, "git st", 0.5, 60.0),
            Duration::from_millis(120)
        );
        assert_eq!(
            debounce(EditKind::Typing, "git st", 0.5, 300.0),
            Duration::from_millis(450)
        );
        // A deletion that leaves a space is not a trigger.
        assert_eq!(
            debounce(EditKind::Deleting, "git ", 0.5, iki),
            DEBOUNCE_DELETING
        );
        assert_eq!(debounce(EditKind::Bulk, "git ", 0.5, iki), DEBOUNCE_BULK);
        assert!(debounce(EditKind::Typing, "git st", 0.1, iki) > typing);
    }

    #[test]
    fn iki_average_learns_valid_gaps_and_forgets_after_idle() {
        assert_eq!(update_iki(None, 100.0), Some(100.0));
        let ewma = update_iki(Some(100.0), 200.0).unwrap();
        assert!((ewma - 130.0).abs() < 0.01);
        // Gaps too short (paste artifacts) or long (pauses) keep the average.
        assert_eq!(update_iki(Some(100.0), 5.0), Some(100.0));
        assert_eq!(update_iki(Some(100.0), 2_000.0), Some(100.0));
        // Very long idle forgets it.
        assert_eq!(update_iki(Some(100.0), 11_000.0), None);
    }

    fn tab_with(base: &str, line: &str) -> CursorTab {
        CursorTab {
            prediction: Some(Prediction {
                base: base.into(),
                line: line.into(),
            }),
            ..CursorTab::default()
        }
    }

    #[test]
    fn reaching_the_prediction_accepts_it_and_asks_for_the_next_edit() {
        let mut feedback = Feedback::default();
        let mut tab = tab_with("git st", "git status");
        tab.observe("git sta", &mut feedback);
        assert!(tab.prediction.is_some());
        tab.observe("git status", &mut feedback);
        assert!(tab.prediction.is_none());
        assert!(feedback.acceptance > 0.5);

        tab.schedule("git status", 10, &EditHistory::default(), &feedback);
        let due = tab.due.as_ref().unwrap();
        assert_eq!(due.intent, Intent::CursorPrediction);
        assert!(tab.due_request().is_some());
    }

    #[test]
    fn editing_away_from_the_prediction_rejects_it() {
        let mut feedback = Feedback::default();
        let mut tab = tab_with("git st", "git status --short");
        tab.observe("git stx", &mut feedback);
        assert!(tab.prediction.is_none());
        assert!(feedback.acceptance < 0.5);
        assert!(feedback.was_rejected("git status --short"));

        let mut tab = tab_with("git st", "git status");
        tab.reject(&mut feedback);
        assert!(feedback.was_rejected("git status"));
        // Accepting the same line later takes it off the rejected list.
        let mut tab = tab_with("git st", "git status");
        tab.observe("git status", &mut feedback);
        assert!(!feedback.was_rejected("git status"));
    }

    #[test]
    fn rejected_list_keeps_the_newest_lines() {
        let mut feedback = Feedback::default();
        for i in 0..=MAX_REJECTED {
            feedback.reject(format!("echo {i}"));
        }
        assert!(!feedback.was_rejected("echo 0"));
        assert!(feedback.was_rejected(&format!("echo {MAX_REJECTED}")));
    }

    #[test]
    fn requests_after_a_pause_are_line_changes() {
        let feedback = Feedback::default();
        let mut edits = EditHistory::default();
        edits.observe("git");
        edits.observe("git ");
        let mut tab = CursorTab::default();
        tab.schedule("git ", 4, &edits, &feedback);
        assert_eq!(tab.due.as_ref().unwrap().intent, Intent::Typing);

        edits.last_change_at = Some(Instant::now() - LINE_CHANGE_IDLE);
        tab.schedule("git ", 2, &edits, &feedback);
        assert_eq!(tab.due.as_ref().unwrap().intent, Intent::LineChange);
    }

    #[test]
    fn prediction_that_adds_a_lot_of_text_is_rejected() {
        let long = format!("echo {}", "x".repeat(MAX_ADDED_CHARS + 1));
        assert_eq!(predict(&["ls"], "echo", &[edit(3, 3, &long)]), None);
    }

    #[test]
    fn request_sends_intent_cwd_and_more_context() {
        let mut c = ctx(&["ls"], "git status", 10);
        c.edits = vec![buffer_edit("git stauts", "git status")];
        let body = encode_request(&FileRequest::new(&c, Intent::LineChange));
        let has = |needle: &[u8]| body.windows(needle.len()).any(|w| w == needle);
        assert!(has(b"line_change"));
        assert!(has(b"/tmp"));
        // enable_more_context = true: field 17, varint.
        assert!(has(&[0x88, 0x01, 0x01]));
        // diff_history_timestamps: field 3, 64-bit, 7.0.
        let mut ts = vec![0x19];
        ts.extend_from_slice(&7f64.to_le_bytes());
        assert!(has(&ts));
    }

    #[test]
    fn history_context_keeps_related_and_recent_unique_commands() {
        let long = "x".repeat(MAX_HISTORY_LINE_LEN + 1);
        let cmds = [
            "git log --oneline",
            "ls",
            "git status",
            "a\nb",
            long.as_str(),
            "ls",
            "git status",
        ];
        assert_eq!(
            history_context(cmds.into_iter(), "ls -"),
            vec!["git log --oneline", "ls", "git status"]
        );
        let many: Vec<String> = (0..20).map(|i| format!("echo {i}")).collect();
        let cmds: Vec<&str> = std::iter::once("git log --oneline")
            .chain(many.iter().map(String::as_str))
            .collect();
        let ctx = history_context(cmds.into_iter(), "git ");
        assert_eq!(ctx.first().map(String::as_str), Some("git log --oneline"));
        assert_eq!(ctx.len(), 1 + HISTORY_CONTEXT_LINES);
    }

    #[test]
    fn group_edits_stops_at_prediction_target() {
        let msgs = [
            ResponseMsg {
                range_to_replace: Some((2, 2)),
                ..Default::default()
            },
            ResponseMsg {
                text: "git status\n".into(),
                ..Default::default()
            },
            ResponseMsg {
                done_edit: true,
                ..Default::default()
            },
            ResponseMsg {
                has_cursor_prediction_target: true,
                ..Default::default()
            },
            ResponseMsg {
                range_to_replace: Some((5, 5)),
                text: "other".into(),
                ..Default::default()
            },
        ];
        assert_eq!(group_primary_edits(&msgs), vec![edit(2, 2, "git status\n")]);
    }

    #[test]
    fn response_roundtrip_decodes_fields() {
        let mut range = Vec::new();
        push_varint_field(&mut range, 1, 3);
        push_varint_field(&mut range, 2, 4);
        let mut msg = Vec::new();
        push_bytes_field(&mut msg, 1, b"hello");
        push_bytes_field(&mut msg, 11, &range);
        push_varint_field(&mut msg, 13, 1);
        push_bytes_field(&mut msg, 99, b"ignored");
        let mut raw = connect_envelope(&msg);
        raw.push(CONNECT_FLAG_END_STREAM);
        raw.extend_from_slice(&2u32.to_be_bytes());
        raw.extend_from_slice(b"{}");
        let decoded = decode_envelopes(&raw).unwrap();
        assert_eq!(
            decoded,
            vec![ResponseMsg {
                text: "hello".into(),
                range_to_replace: Some((3, 4)),
                done_edit: true,
                ..Default::default()
            }]
        );
    }

    #[test]
    fn checksum_matches_reference() {
        // Same algorithm as Cursor's client: first byte is (ts>>40 ^ 165) + 0.
        let c = checksum(0, "hi");
        assert!(c.ends_with("hi"));
        assert_eq!(c.len(), 8 + 2);
    }

    fn run_live(c: RequestContext) -> Option<Prediction> {
        run_live_as(c, Intent::Typing)
    }

    fn run_live_as(c: RequestContext, intent: Intent) -> Option<Prediction> {
        let mut tab = CursorTab {
            due: Some(Due {
                buffer: c.buffer.clone(),
                cursor: c.cursor,
                at: Instant::now(),
                intent,
            }),
            ..CursorTab::default()
        };
        tab.start(c);
        let started = Instant::now();
        while tab.pending.is_some() && started.elapsed() < Duration::from_secs(6) {
            tab.poll(&Feedback::default());
            std::thread::sleep(Duration::from_millis(20));
        }
        println!(
            "  -> {:?} in {:?}",
            tab.prediction.as_ref().map(|p| &p.line),
            started.elapsed()
        );
        tab.prediction
    }

    /// Live requests against Cursor. Run with
    /// `cargo test --lib cursor_tab::tests::live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live() {
        println!("append:");
        let append = run_live(ctx(
            &["cd project", "git status", "git add -A"],
            "git commit -m",
            13,
        ));

        for intent in [Intent::LineChange, Intent::CursorPrediction] {
            println!("append, {}:", intent.source());
            run_live_as(
                ctx(
                    &["cd project", "git status", "git add -A"],
                    "git commit -m",
                    13,
                ),
                intent,
            );
        }

        println!("typo before the caret:");
        run_live(ctx(
            &["git status", "git log --oneline"],
            "gti push origin main",
            20,
        ));

        println!("rename from the edit history:");
        let mut c = ctx(
            &["ls"],
            "docker run --name api -v web-data:/data web-image",
            21,
        );
        c.edits = vec![buffer_edit(
            "docker run --name web -v web-data:/data web-image",
            "docker run --name api -v web-data:/data web-image",
        )];
        run_live(c);

        for (label, records) in [
            ("rename, with the typing record:", 2usize),
            ("rename, last record only:", 1),
        ] {
            println!("{label}");
            let all = vec![
                buffer_edit("", "docker run --name web -v web-data:/data web-image"),
                buffer_edit(
                    "docker run --name web -v web-data:/data web-image",
                    "docker run --name api -v web-data:/data web-image",
                ),
            ];
            let mut c = ctx(
                &["git status", "ls"],
                "docker run --name api -v web-data:/data web-image",
                21,
            );
            c.edits = all[all.len() - records..].to_vec();
            run_live(c);
        }

        println!("clipboard history section:");
        let mut c = ctx(&["git fetch", "git branch -a"], "git checkout ", 13);
        c.sections = vec![ContextSection {
            title: "clipboard history (newest first)".into(),
            text: "feat/lazy-help-completion\nhttps://github.com/cursortab/cursortab.nvim".into(),
            max_lines: 10,
        }];
        run_live(c);

        assert!(append.is_some());
    }
}
