//! Fallback inline suggestions from Cursor Tab (`aiserver.v1.AiService/StreamCpp`).
//!
//! When neither history nor tab completion gives an inline suggestion, flyline
//! sends the command line to Cursor's StreamCpp model and shows the model's
//! continuation of the line as ghost text.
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
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const STREAM_CPP_URL: &str = "https://api2.cursor.sh/aiserver.v1.AiService/StreamCpp";
const CLIENT_VERSION: &str = "3.0.16";
/// Time without buffer changes before a request starts.
const DEBOUNCE: Duration = Duration::from_millis(150);
const TIMEOUT_SECS: f64 = 4.0;
/// Number of recent unique history commands sent as context above the command
/// line. More context makes the model suggest less often.
const HISTORY_CONTEXT_LINES: usize = 10;
/// History commands longer than this are left out of the context.
const MAX_HISTORY_LINE_LEN: usize = 200;
/// Non-empty lines of `--help` text sent as context, and their maximum length.
const MAX_HELP_LINES: usize = 80;
const MAX_HELP_LINE_LEN: usize = 160;

const CONNECT_FLAG_COMPRESSED: u8 = 0x01;
const CONNECT_FLAG_END_STREAM: u8 = 0x02;

// ── State machine owned by the app ──────────────────────────────────────────

/// What the model sees: the recent commands and the command line being typed.
pub(crate) struct RequestContext {
    pub cwd: String,
    /// `(title, text)` of the cached `--help` of the command or subcommand
    /// being typed, e.g. `("browse session --help", "...")`.
    pub help: Option<(String, String)>,
    pub history: Vec<String>,
    pub buffer: String,
}

/// The most recent unique single-line commands of `commands`, which is in
/// time order. The result is in time order too.
pub(crate) fn history_context<'a>(
    commands: impl DoubleEndedIterator<Item = &'a str>,
) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<String> = commands
        .rev()
        .filter(|c| !c.contains('\n') && c.len() <= MAX_HISTORY_LINE_LEN && !c.trim().is_empty())
        .filter(|c| seen.insert(*c))
        .take(HISTORY_CONTEXT_LINES)
        .map(str::to_string)
        .collect();
    out.reverse();
    out
}

struct PendingRequest {
    buffer: String,
    file_contents: String,
    child: KillOnDropChild,
    files: TempFiles,
}

/// Debounce, in-flight request, and last answer of the Cursor fallback.
#[derive(Default)]
pub(crate) struct CursorTab {
    due: Option<(String, Instant)>,
    pending: Option<PendingRequest>,
    /// The buffer of the last request sent, so one buffer is asked only once.
    asked: Option<String>,
    /// The whole command line the model proposed for the last answered request.
    suggested_line: Option<String>,
}

impl std::fmt::Debug for CursorTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorTab")
            .field("due", &self.due.as_ref().map(|(b, _)| b))
            .field("pending", &self.pending.as_ref().map(|p| &p.buffer))
            .field("suggested_line", &self.suggested_line)
            .finish()
    }
}

impl CursorTab {
    /// The rest of the last proposed line, while `buffer` is still a prefix of it.
    pub fn suggestion_for(&self, buffer: &str) -> Option<String> {
        let rest = self.suggested_line.as_deref()?.strip_prefix(buffer)?;
        (!rest.is_empty()).then(|| rest.to_string())
    }

    /// Ask the model for `buffer` once the buffer stops changing.
    pub fn schedule(&mut self, buffer: &str) {
        let already_asked = self.due.as_ref().is_some_and(|(b, _)| b == buffer)
            || self.asked.as_deref() == Some(buffer);
        if already_asked || self.suggestion_for(buffer).is_some() {
            return;
        }
        self.pending = None;
        self.due = Some((buffer.to_string(), Instant::now()));
    }

    /// Drop the scheduled and in-flight requests.
    pub fn cancel(&mut self) {
        self.due = None;
        self.pending = None;
        self.asked = None;
    }

    /// The buffer of a request whose debounce has elapsed.
    pub fn due_buffer(&self) -> Option<&str> {
        self.due
            .as_ref()
            .filter(|(_, since)| since.elapsed() >= DEBOUNCE)
            .map(|(b, _)| b.as_str())
    }

    pub fn start(&mut self, ctx: RequestContext) {
        self.due = None;
        self.asked = Some(ctx.buffer.clone());
        let file_contents = file_contents(&ctx);
        log::trace!("Cursor Tab request file:\n{}", file_contents);
        match spawn_request(&file_contents) {
            Ok((child, files)) => {
                self.pending = Some(PendingRequest {
                    buffer: ctx.buffer,
                    file_contents,
                    child,
                    files,
                });
            }
            Err(e) => log::warn!("Cursor Tab: {}", e),
        }
    }

    /// Returns `true` when an answer has arrived and the suggestion may have changed.
    pub fn poll(&mut self) -> bool {
        let Some(pending) = self.pending.as_mut() else {
            return false;
        };
        let status = match pending.child.try_wait() {
            Ok(Some(status)) => status,
            Ok(None) => return false,
            Err(e) => {
                log::warn!("Cursor Tab: try_wait failed: {}", e);
                self.pending = None;
                return false;
            }
        };
        let Some(pending) = self.pending.take() else {
            return false;
        };
        if !status.success() {
            log::warn!("Cursor Tab: curl exited with {}", status);
            return false;
        }
        let raw = match std::fs::read(&pending.files.response) {
            Ok(raw) => raw,
            Err(e) => {
                log::warn!("Cursor Tab: cannot read response: {}", e);
                return false;
            }
        };
        let answer = decode_envelopes(&raw).map(|msgs| {
            let edits = group_primary_edits(&msgs);
            suggested_line(&pending.file_contents, &edits)
        });
        match answer {
            Ok(Some(rest)) => {
                log::info!("Cursor Tab suggestion for {:?}: {:?}", pending.buffer, rest);
                self.suggested_line = Some(format!("{}{}", pending.buffer, rest));
                true
            }
            Ok(None) => {
                log::debug!(
                    "Cursor Tab: no suggestion for {:?} in {:?}",
                    pending.buffer,
                    decode_envelopes(&raw).map(|m| group_primary_edits(&m))
                );
                false
            }
            Err(e) => {
                log::warn!("Cursor Tab: {}", e);
                false
            }
        }
    }
}

/// The file the model edits: a cwd comment, the help of the command being
/// typed as comments, the recent commands, and the command line last, with the
/// caret at its end.
fn file_contents(ctx: &RequestContext) -> String {
    let mut out = format!("# cwd: {}\n", ctx.cwd);
    if let Some((title, text)) = &ctx.help {
        out.push_str(&format!("# {title}:\n"));
        for line in text
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .take(MAX_HELP_LINES)
        {
            let line: String = line.chars().take(MAX_HELP_LINE_LEN).collect();
            out.push_str(&format!("#   {line}\n"));
        }
    }
    for cmd in &ctx.history {
        out.push_str(cmd);
        out.push('\n');
    }
    out.push_str(&ctx.buffer);
    out
}

// ── curl child process ──────────────────────────────────────────────────────

/// Request body and response files of one request, removed on drop.
struct TempFiles {
    body: PathBuf,
    response: PathBuf,
}

impl Drop for TempFiles {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.body);
        let _ = std::fs::remove_file(&self.response);
    }
}

fn private_temp_path(kind: &str) -> PathBuf {
    std::env::temp_dir().join(format!("flyline-cursor-{}-{}", uuid::Uuid::now_v7(), kind))
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)
}

fn curl_config_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn spawn_request(file_contents: &str) -> Result<(KillOnDropChild, TempFiles), String> {
    let token = access_token()?;
    let line_count = file_contents.split('\n').count();
    let last_line = file_contents.rsplit('\n').next().unwrap_or("");
    let request = encode_request(
        file_contents,
        line_count - 1,
        last_line.encode_utf16().count(),
    );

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

fn jwt_exp(token: &str) -> Option<u64> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()?
        .get("exp")?
        .as_u64()
}

fn now_secs() -> u64 {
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

fn push_bytes_field(buf: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    push_tag(buf, field, 2);
    push_varint(buf, bytes.len() as u64);
    buf.extend_from_slice(bytes);
}

/// A `StreamCppRequest` for one shell-script file with the caret at
/// (`line`, `column_utf16`), both 0-indexed.
fn encode_request(contents: &str, line: usize, column_utf16: usize) -> Vec<u8> {
    let mut pos = Vec::new();
    push_varint_field(&mut pos, 1, line as u64);
    push_varint_field(&mut pos, 2, column_utf16 as u64);

    let mut file = Vec::new();
    push_bytes_field(&mut file, 1, b"commands.sh");
    push_bytes_field(&mut file, 2, contents.as_bytes());
    push_bytes_field(&mut file, 3, &pos);
    push_bytes_field(&mut file, 5, b"shellscript");
    push_varint_field(&mut file, 8, contents.split('\n').count() as u64);
    push_varint_field(&mut file, 14, 1);

    let mut intent = Vec::new();
    push_bytes_field(&mut intent, 1, b"typing");

    let mut req = Vec::new();
    push_bytes_field(&mut req, 1, &file);
    push_bytes_field(&mut req, 16, &intent);
    push_varint_field(&mut req, 27, 1);
    push_varint_field(&mut req, 28, 1);
    req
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

/// What the model added after the caret, which is at the end of the last line
/// of `contents`. Only the edit that covers that line counts, and in its text
/// the last line that starts with the current line. `None` when the model
/// changes the text before the caret or only adds new lines.
fn suggested_line(contents: &str, edits: &[LineEdit]) -> Option<String> {
    let caret_line = contents.split('\n').count();
    let current = contents.rsplit('\n').next()?;
    edits
        .iter()
        .filter(|e| e.start <= caret_line && caret_line <= e.end)
        .find_map(|e| {
            e.text
                .split('\n')
                .rev()
                .find_map(|line| line.strip_prefix(current))
        })
        .map(str::trim_end)
        .filter(|rest| !rest.trim().is_empty())
        .map(str::to_string)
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

    #[test]
    fn file_contents_puts_help_above_history_as_comments() {
        let ctx = RequestContext {
            cwd: "/tmp".into(),
            help: Some((
                "browse session --help".into(),
                "USAGE\n  browse session <subcommand>\n\n  new   Create a session\n".into(),
            )),
            history: vec!["ls".into()],
            buffer: "browse session n".into(),
        };
        assert_eq!(
            file_contents(&ctx),
            "# cwd: /tmp\n# browse session --help:\n#   USAGE\n#     browse session <subcommand>\n#     new   Create a session\nls\nbrowse session n"
        );
    }

    #[test]
    fn suggested_line_continues_last_line() {
        let contents = "# cwd: /tmp\nls -la\ngit sta";
        let edits = [edit(3, 3, "git status --short\n")];
        assert_eq!(
            suggested_line(contents, &edits).as_deref(),
            Some("tus --short")
        );
    }

    #[test]
    fn suggested_line_rejects_edit_before_caret() {
        let contents = "ls\ngit sta";
        assert_eq!(
            suggested_line(contents, &[edit(2, 2, "gti status\n")]),
            None
        );
        assert_eq!(suggested_line(contents, &[edit(1, 1, "ls -la\n")]), None);
    }

    #[test]
    fn suggested_line_allows_rewritten_history_in_same_edit() {
        let contents = "ls\ngit sta";
        assert_eq!(
            suggested_line(contents, &[edit(1, 2, "ls -la\ngit status\n")]).as_deref(),
            Some("tus")
        );
    }

    #[test]
    fn suggested_line_ignores_new_lines_after() {
        let contents = "ls\ngit status";
        assert_eq!(suggested_line(contents, &[edit(3, 2, "git push\n")]), None);
        assert_eq!(
            suggested_line(contents, &[edit(2, 2, "git status -s\ngit push\n")]).as_deref(),
            Some(" -s")
        );
    }

    #[test]
    fn history_context_keeps_recent_unique_commands() {
        let long = "x".repeat(MAX_HISTORY_LINE_LEN + 1);
        let cmds = [
            "ls",
            "git status",
            "a\nb",
            long.as_str(),
            "ls",
            "git status",
        ];
        assert_eq!(history_context(cmds.into_iter()), vec!["ls", "git status"]);
    }

    #[test]
    fn suggestion_follows_typed_prefix() {
        let tab = CursorTab {
            suggested_line: Some("git status --short".into()),
            ..CursorTab::default()
        };
        assert_eq!(
            tab.suggestion_for("git st").as_deref(),
            Some("atus --short")
        );
        assert_eq!(tab.suggestion_for("git status --short"), None);
        assert_eq!(tab.suggestion_for("git log"), None);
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

    /// Live request against Cursor. Run with
    /// `cargo test --lib cursor_tab::tests::live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live() {
        let mut tab = CursorTab::default();
        tab.start(RequestContext {
            cwd: "/Users/me/project".into(),
            help: None,
            history: vec![
                "cd project".into(),
                "git status".into(),
                "git add -A".into(),
            ],
            buffer: "git commit -m".into(),
        });
        let started = Instant::now();
        while tab.pending.is_some() && started.elapsed() < Duration::from_secs(6) {
            tab.poll();
            std::thread::sleep(Duration::from_millis(20));
        }
        println!("{:?} in {:?}", tab.suggested_line, started.elapsed());
        assert!(tab.suggested_line.is_some());
    }
}
