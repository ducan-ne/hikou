//! Additional next-edit prediction providers beyond Cursor Tab.
//!
//! Supports:
//! - **Antigravity**: Google Code Assist Tab endpoint (`tab_flash_lite_preview`),
//!   referenced from `autojump/crates/autojump-agent/src/providers/antigravity.rs`.
//! - **Codex**: OpenAI Codex Responses endpoint (`gpt-6-luna`), referenced from
//!   `autojump/crates/autojump-agent/src/providers/codex.rs`.
//! - **Claude (Haiku)**: Local `claude -p` CLI with `--json-schema` structured
//!   output, referenced from `t3code/apps/server/src/textGeneration/ClaudeTextGeneration.ts`.
//!
//! All network providers execute as `/usr/bin/curl` child processes with
//! `--config -` (keeping credentials out of process arguments) and write
//! responses to private temp files polled non-blockingly by the event loop.

use crate::cursor_tab::{
    RequestContext, TempFiles, curl_config_quote, floor_char_boundary, is_plausible_edit, jwt_exp,
    now_secs, private_temp_path, write_private_file,
};
use crate::kill_on_drop_child::KillOnDropChild;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const TIMEOUT_SECS: f64 = 4.0;
const CURSOR_MARKER: &str = "<|cursor|>";

// ── Provider selection ──────────────────────────────────────────────────────

/// Configured AI backend for inline next-edit predictions.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, clap::ValueEnum, strum::Display,
)]
#[strum(serialize_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum AiProvider {
    /// Pick the first provider with available local credentials:
    /// Cursor, Antigravity, Codex, Claude.
    #[default]
    Auto,
    Cursor,
    Antigravity,
    Codex,
    Claude,
}

/// Concrete provider used for a single request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolvedProvider {
    Cursor,
    Antigravity,
    Codex,
    Claude,
}

impl ResolvedProvider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Cursor => "Cursor Tab",
            Self::Antigravity => "Antigravity Tab",
            Self::Codex => "Codex Tab",
            Self::Claude => "Claude Haiku Tab",
        }
    }
}

/// Resolve [`AiProvider`] to a concrete provider, probing local credentials
/// only in [`AiProvider::Auto`] mode.
pub(crate) fn resolve_provider(configured: AiProvider) -> ResolvedProvider {
    match configured {
        AiProvider::Cursor => ResolvedProvider::Cursor,
        AiProvider::Antigravity => ResolvedProvider::Antigravity,
        AiProvider::Codex => ResolvedProvider::Codex,
        AiProvider::Claude => ResolvedProvider::Claude,
        AiProvider::Auto => {
            if crate::cursor_tab::has_credentials() {
                ResolvedProvider::Cursor
            } else if has_antigravity_credentials() {
                ResolvedProvider::Antigravity
            } else if has_codex_credentials() {
                ResolvedProvider::Codex
            } else if has_claude_cli() {
                ResolvedProvider::Claude
            } else {
                ResolvedProvider::Cursor
            }
        }
    }
}

/// Metadata attached to a non-Cursor in-flight request for parsing its answer.
pub(crate) enum ProviderState {
    Cursor,
    Antigravity { unfinished: Option<String> },
    Codex,
    Claude,
}

// ── Shared curl spawning ────────────────────────────────────────────────────

fn spawn_curl_post(
    prefix: &str,
    url: &str,
    headers: &[String],
    body: &[u8],
    timeout_secs: f64,
) -> Result<(KillOnDropChild, TempFiles), String> {
    let files = TempFiles {
        body: private_temp_path(&format!("{prefix}-body")),
        response: private_temp_path(&format!("{prefix}-response")),
    };
    write_private_file(&files.body, body).map_err(|e| format!("cannot write request body: {e}"))?;
    let _ = std::fs::remove_file(&files.response);

    let mut config = String::new();
    for h in headers {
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
    config.push_str(&format!("url = {}\n", curl_config_quote(url)));

    let mut child = Command::new("/usr/bin/curl")
        .args(["-sS", "--fail", "-X", "POST"])
        .args(["--max-time", &format!("{timeout_secs:.1}")])
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot spawn curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(config.as_bytes())
            .map_err(|e| format!("cannot write curl config: {e}"))?;
    }
    Ok((KillOnDropChild::new(child), files))
}

fn curl_post_sync(
    url: &str,
    headers: &[String],
    body: &[u8],
    timeout_secs: f64,
) -> Result<String, String> {
    let body_path = private_temp_path("auth-body");
    write_private_file(&body_path, body).map_err(|e| format!("cannot write auth body: {e}"))?;

    let mut config = String::new();
    for h in headers {
        config.push_str(&format!("header = {}\n", curl_config_quote(h)));
    }
    config.push_str(&format!(
        "data-binary = {}\n",
        curl_config_quote(&format!("@{}", body_path.display()))
    ));
    config.push_str(&format!("url = {}\n", curl_config_quote(url)));

    let mut child = Command::new("/usr/bin/curl")
        .args(["-sS", "--fail", "-X", "POST"])
        .args(["--max-time", &format!("{timeout_secs:.1}")])
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            let _ = std::fs::remove_file(&body_path);
            format!("cannot spawn curl: {e}")
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(config.as_bytes());
    }
    let output = child.wait_with_output();
    let _ = std::fs::remove_file(&body_path);
    let output = output.map_err(|e| format!("curl failed: {e}"))?;
    if !output.status.success() {
        return Err(format!("token refresh exited with {}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

// ── Shared prompt context formatting ────────────────────────────────────────

fn format_shell_context(ctx: &RequestContext) -> String {
    let mut parts = Vec::new();
    parts.push(format!("cwd: {}", ctx.cwd));
    for section in &ctx.sections {
        let lines: Vec<String> = section
            .text
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .take(section.max_lines)
            .map(|l| l.chars().take(160).collect())
            .collect();
        if !lines.is_empty() {
            parts.push(format!("{}:\n{}", section.title, lines.join("\n")));
        }
    }
    if !ctx.history.is_empty() {
        parts.push(format!("Recent shell history:\n{}", ctx.history.join("\n")));
    }
    parts.join("\n\n")
}

fn buffer_with_cursor(buffer: &str, cursor: usize) -> String {
    let idx = floor_char_boundary(buffer, cursor);
    format!("{}{CURSOR_MARKER}{}", &buffer[..idx], &buffer[idx..])
}

fn format_diff_steps(ctx: &RequestContext) -> Vec<String> {
    ctx.edits
        .iter()
        .filter(|e| e.before != e.after)
        .map(|e| {
            format!(
                "@@ -1 +1 @@\n-{}\n+{}",
                e.before.replace('\n', "\n-"),
                e.after.replace('\n', "\n+")
            )
        })
        .collect()
}

fn sanitize_prediction(current: &str, predicted: String) -> Option<String> {
    let line = predicted.trim_end_matches(['\r', '\n']);
    let changed = line.trim_end() != current.trim_end() && !line.trim().is_empty();
    (changed && is_plausible_edit(current, line)).then(|| line.to_string())
}

// ── Antigravity provider ────────────────────────────────────────────────────

const ANTIGRAVITY_URL: &str =
    "https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse";
const ANTIGRAVITY_MODEL: &str = "tab_flash_lite_preview";
const ANTIGRAVITY_PROJECT: &str = "aicode-consumers";
const ANTIGRAVITY_SYSTEM_PROMPT: &str = include_str!("antigravity_system.txt");
const ANTIGRAVITY_TAB_POLICY: &str = "\n\n# What this request is\nThe text block above is a shell command line the USER is typing right now in bash. Any /context.txt shown earlier contains the cwd, files, last command, clipboard, --help text, and recent shell history as read-only context. Make the single most likely next edit to the command line at the cursor and keep it short. If the command already reads as complete, return the block unchanged so there is no suggestion.";
const ANTIGRAVITY_INSTRUCTION: &str = "Please modify the following mentioned text block with the logical next edit: continue the shell command at my cursor, or fix what my last change made stale. The <|cursor|> in the text block represents where my cursor is.";
const ANTIGRAVITY_FIELD_PATH: &str = "/commands.sh";
const ANTIGRAVITY_CONTEXT_PATH: &str = "/context.txt";
const ANTIGRAVITY_USER_AGENT: &str =
    "antigravity/hub/2.31.2 (aidev_client; os_type=darwin; arch=arm64)";
const ANTIGRAVITY_KEYCHAIN_SERVICE: &str = "gemini";
const ANTIGRAVITY_KEYCHAIN_ACCOUNT: &str = "antigravity";

static ANTIGRAVITY_AVAIL_CACHE: Mutex<Option<(bool, u64)>> = Mutex::new(None);

fn has_antigravity_credentials() -> bool {
    if std::env::var("ANTIGRAVITY_ACCESS_TOKEN").is_ok_and(|t| !t.trim().is_empty()) {
        return true;
    }
    let now = now_secs();
    if let Ok(guard) = ANTIGRAVITY_AVAIL_CACHE.lock()
        && let Some((ok, checked_at)) = *guard
        && now.saturating_sub(checked_at) < 30
    {
        return ok;
    }
    let ok = cfg!(target_os = "macos")
        && Command::new("/usr/bin/security")
            .args([
                "find-generic-password",
                "-s",
                ANTIGRAVITY_KEYCHAIN_SERVICE,
                "-a",
                ANTIGRAVITY_KEYCHAIN_ACCOUNT,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
    if let Ok(mut guard) = ANTIGRAVITY_AVAIL_CACHE.lock() {
        *guard = Some((ok, now));
    }
    ok
}

fn antigravity_access_token() -> Result<String, String> {
    if let Ok(tok) = std::env::var("ANTIGRAVITY_ACCESS_TOKEN") {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    read_antigravity_keychain_token()
}

#[derive(Deserialize)]
struct GoKeyringLogin {
    token: GoKeyringToken,
}

#[derive(Deserialize)]
struct GoKeyringToken {
    #[serde(default)]
    access_token: String,
}

fn access_token_from_keyring_value(value: &str) -> Result<String, String> {
    use base64::Engine;
    let trimmed = value.trim();
    let json = match trimmed.strip_prefix("go-keyring-base64:") {
        Some(b64) => {
            let clean: String = b64.chars().filter(|c| !c.is_ascii_whitespace()).collect();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(clean)
                .map_err(|e| format!("antigravity: invalid base64 keyring value: {e}"))?;
            String::from_utf8(bytes).map_err(|e| e.to_string())?
        }
        None => trimmed.to_string(),
    };
    let login: GoKeyringLogin = serde_json::from_str(&json)
        .map_err(|e| format!("antigravity: invalid keyring JSON: {e}"))?;
    if login.token.access_token.is_empty() {
        return Err("antigravity: stored sign-in has no access_token".into());
    }
    Ok(login.token.access_token)
}

fn read_antigravity_keychain_token() -> Result<String, String> {
    if !cfg!(target_os = "macos") {
        return Err(
            "antigravity: set ANTIGRAVITY_ACCESS_TOKEN (Keychain lookup is macOS-only)".into(),
        );
    }
    let out = Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            ANTIGRAVITY_KEYCHAIN_SERVICE,
            "-a",
            ANTIGRAVITY_KEYCHAIN_ACCOUNT,
            "-w",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("antigravity: failed to run security: {e}"))?;
    if !out.status.success() {
        return Err(
            "antigravity: no sign-in found (set ANTIGRAVITY_ACCESS_TOKEN or sign in to Antigravity IDE)".into(),
        );
    }
    access_token_from_keyring_value(&String::from_utf8_lossy(&out.stdout))
}

fn open_json_string(text: &str) -> String {
    let mut s = Value::String(text.to_string()).to_string();
    s.pop();
    s
}

fn antigravity_step(id: usize, text: &str) -> Value {
    json!({ "role": "user", "parts": [{ "text": format!("Step Id: {id}\n{text}") }] })
}

fn build_antigravity_request(ctx: &RequestContext) -> (Value, Option<String>) {
    let mut contents = Vec::new();
    let context = format_shell_context(ctx);
    if !context.is_empty() {
        let lines = context.lines().count();
        contents.push(antigravity_step(
            0,
            &format!(
                "The USER performed the following action:\nShow the contents of file {ANTIGRAVITY_CONTEXT_PATH} from lines 1 to {lines}"
            ),
        ));
        contents.push(antigravity_step(
            0,
            &format!(
                "File Path: `file://{ANTIGRAVITY_CONTEXT_PATH}`\nTotal Lines: {lines}\nTotal Bytes: {}\nShowing lines 1 to {lines}\n{context}\n",
                context.len()
            ),
        ));
    }

    let mut edits = format_diff_steps(ctx);
    if edits.is_empty() && ctx.cursor >= ctx.buffer.len() && !ctx.buffer.is_empty() {
        edits.push(format!("@@ -1 +1 @@\n+{}", ctx.buffer.replace('\n', "\n+")));
    }
    for (i, hunk) in edits.iter().rev().take(8).rev().enumerate() {
        contents.push(antigravity_step(
            i + 1,
            &format!(
                "The following changes were made by the USER to: {ANTIGRAVITY_FIELD_PATH}.\n[diff_block_start]\n{hunk}\n[diff_block_end]"
            ),
        ));
    }

    let marked = buffer_with_cursor(&ctx.buffer, ctx.cursor);
    let unfinished = (floor_char_boundary(&ctx.buffer, ctx.cursor) == ctx.buffer.len())
        .then(|| ctx.buffer.clone());
    let line_count = ctx.buffer.split('\n').count();
    let caret_line = ctx.buffer[..floor_char_boundary(&ctx.buffer, ctx.cursor)]
        .matches('\n')
        .count()
        + 1;

    contents.push(antigravity_step(
        0,
        &format!(
            "<USER_REQUEST>\n{ANTIGRAVITY_INSTRUCTION}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe user's current state is as follows:\nActive Document: {ANTIGRAVITY_FIELD_PATH} (LANGUAGE_SHELL)\nCursor is on line: {caret_line}\n\n@[{ANTIGRAVITY_FIELD_PATH}:L1-L{line_count}] is a [Text Block]:\n{marked}\n</ADDITIONAL_METADATA>"
        ),
    ));

    let prefill = format!(
        "<replace_file_content>\n{{\n\t\"TargetFile\": \"{ANTIGRAVITY_FIELD_PATH}\",\n\t\"CodeMarkdownLanguage\": \"bash\",\n\t\"Instruction\": \"{ANTIGRAVITY_INSTRUCTION}\",\n\t\"ReplacementChunks\": [\n\t\t{{\n\t\t\t\"TargetContent\": {},\n\t\t\t\"ReplacementContent{}",
        Value::String(ctx.buffer.clone()),
        unfinished
            .as_deref()
            .map(|text| format!("\": {}", open_json_string(text)))
            .unwrap_or_default()
    );
    contents.push(json!({ "role": "model", "parts": [{ "text": prefill }] }));

    let session_id = format!(
        "-{}",
        uuid::Uuid::now_v7().as_u128() % 9_000_000_000_000_000_000
    );
    let request_id = format!("tab/{}", uuid::Uuid::now_v7());
    let model = std::env::var("ANTIGRAVITY_MODEL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| ANTIGRAVITY_MODEL.to_string());
    let project = std::env::var("ANTIGRAVITY_PROJECT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| ANTIGRAVITY_PROJECT.to_string());

    let body = json!({
        "project": project,
        "requestId": request_id,
        "model": model,
        "userAgent": "antigravity",
        "requestType": "tab",
        "request": {
            "contents": contents,
            "systemInstruction": {
                "role": "user",
                "parts": [{ "text": format!("{ANTIGRAVITY_SYSTEM_PROMPT}{ANTIGRAVITY_TAB_POLICY}") }]
            },
            "generationConfig": {
                "maxOutputTokens": 2048,
                "topP": 0.01,
                "thinkingConfig": { "includeThoughts": false, "thinkingBudget": 0 }
            },
            "sessionId": session_id
        }
    });
    (body, unfinished)
}

fn spawn_antigravity(
    ctx: &RequestContext,
) -> Result<(KillOnDropChild, TempFiles, ProviderState), String> {
    let token = antigravity_access_token()?;
    let (body, unfinished) = build_antigravity_request(ctx);
    let url = std::env::var("ANTIGRAVITY_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| ANTIGRAVITY_URL.to_string());
    let headers = vec![
        format!("authorization: Bearer {token}"),
        "content-type: application/json".to_string(),
        format!("user-agent: {ANTIGRAVITY_USER_AGENT}"),
    ];
    let (child, files) = spawn_curl_post(
        "antigravity",
        &url,
        &headers,
        body.to_string().as_bytes(),
        TIMEOUT_SECS,
    )?;
    Ok((child, files, ProviderState::Antigravity { unfinished }))
}

#[derive(Deserialize)]
struct AgStreamChunk {
    error: Option<Value>,
    response: Option<AgChunkResponse>,
}

#[derive(Deserialize)]
struct AgChunkResponse {
    #[serde(default)]
    candidates: Vec<AgCandidate>,
}

#[derive(Deserialize)]
struct AgCandidate {
    content: Option<AgContent>,
}

#[derive(Deserialize)]
struct AgContent {
    #[serde(default)]
    parts: Vec<AgPart>,
}

#[derive(Deserialize)]
struct AgPart {
    #[serde(default)]
    text: String,
}

fn parse_antigravity_sse(
    raw: &str,
    unfinished: Option<&str>,
    current: &str,
) -> Result<Option<String>, String> {
    let mut out = String::new();
    let mut chunks = 0;
    for line in raw.lines() {
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        let Ok(chunk) = serde_json::from_str::<AgStreamChunk>(data) else {
            continue;
        };
        if chunk.error.is_some() {
            return Err("antigravity stream error".into());
        }
        chunks += 1;
        for cand in chunk
            .response
            .into_iter()
            .flat_map(|r| r.candidates)
            .take(1)
        {
            for part in cand.content.into_iter().flat_map(|c| c.parts) {
                out.push_str(&part.text);
            }
        }
    }
    if chunks == 0 {
        return Ok(None);
    }
    let json_string = |s: &str| {
        serde_json::Deserializer::from_str(s)
            .into_iter::<String>()
            .next()?
            .ok()
    };
    let replacement = if let Some(prefix) = unfinished {
        json_string(&format!("\"{out}")).map(|rest| format!("{prefix}{rest}"))
    } else {
        out.trim_start()
            .strip_prefix('"')
            .map(str::trim_start)
            .and_then(|rest| rest.strip_prefix(':'))
            .map(str::trim_start)
            .and_then(json_string)
    };
    let Some(replacement) = replacement else {
        return Ok(None);
    };
    let cleaned = replacement.replace(CURSOR_MARKER, "");
    Ok(sanitize_prediction(current, cleaned))
}

// ── Codex provider ──────────────────────────────────────────────────────────

const DEFAULT_CODEX_URL: &str = "https://chatgpt.com/backend-api/codex";
const DEFAULT_OPENAI_RESPONSES_URL: &str = "https://api.openai.com/v1";
const DEFAULT_CODEX_MODEL: &str = "gpt-6-luna";
const DEFAULT_CODEX_REASONING_EFFORT: &str = "low";
const OPENAI_OAUTH_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const CODEX_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CODEX_ORIGINATOR: &str = "codex_cli_rs";
const CODEX_BETA_HEADER: &str = "responses=experimental";
const CODEX_TURN_METADATA_HEADER: &str = r#"{"thread_source":"composer_predictions","turn_trigger":"composer_predictions","generation_trigger":"composer_prediction"}"#;
const CODEX_REFRESH_MARGIN_SECS: u64 = 60;

const CODEX_INSTRUCTIONS: &str = "\
You predict the next edit to a bash command line inside <|editable|>...<|/editable|>.
The <|cursor|> marker shows the user's cursor position.
Return ONLY the updated command line (without <|cursor|> or <|editable|> tags or markdown fences).
Keep edits minimal and faithful to the user's intent, history, cwd, files, and --help context.
If the command already looks complete or no edit is helpful, return the exact original command line unchanged.";

static CODEX_SESSION_COUNTER: AtomicU64 = AtomicU64::new(1);
static CODEX_AUTH_CACHE: Mutex<Option<CodexAuth>> = Mutex::new(None);

#[derive(Debug, Clone)]
enum CodexAuth {
    ChatGptOAuth {
        access_token: String,
        refresh_token: Option<String>,
        account_id: Option<String>,
        expires_at: Option<u64>,
    },
    ApiKey {
        api_key: String,
    },
}

impl CodexAuth {
    fn bearer_token(&self) -> &str {
        match self {
            Self::ChatGptOAuth { access_token, .. } => access_token,
            Self::ApiKey { api_key } => api_key,
        }
    }

    fn is_api_key(&self) -> bool {
        matches!(self, Self::ApiKey { .. })
    }

    fn is_expiring_soon(&self, now: u64) -> bool {
        match self {
            Self::ChatGptOAuth {
                expires_at: Some(exp),
                ..
            } => now.saturating_add(CODEX_REFRESH_MARGIN_SECS) >= *exp,
            _ => false,
        }
    }
}

#[derive(Deserialize)]
struct CodexAuthFile {
    #[serde(default)]
    auth_mode: Option<String>,
    #[serde(default, rename = "OPENAI_API_KEY")]
    openai_api_key: Option<String>,
    #[serde(default)]
    tokens: Option<CodexAuthTokens>,
}

#[derive(Deserialize)]
struct CodexAuthTokens {
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    account_id: Option<String>,
}

#[derive(Deserialize)]
struct OAuthRefreshResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: Option<u64>,
}

fn codex_auth_path() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("CODEX_HOME") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("auth.json"));
        }
    }
    dirs::home_dir().map(|h| h.join(".codex/auth.json"))
}

fn has_codex_credentials() -> bool {
    for var in ["CODEX_ACCESS_TOKEN", "CODEX_API_KEY", "OPENAI_API_KEY"] {
        if std::env::var(var).is_ok_and(|t| !t.trim().is_empty()) {
            return true;
        }
    }
    codex_auth_path().is_some_and(|p| p.exists())
}

fn extract_chatgpt_account_id(token: &str) -> Option<String> {
    use base64::Engine;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    claims
        .get("https://api.openai.com/auth")?
        .get("chatgpt_account_id")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn parse_codex_auth_file(raw: &str) -> Result<CodexAuth, String> {
    let parsed: CodexAuthFile =
        serde_json::from_str(raw).map_err(|e| format!("codex: invalid auth.json: {e}"))?;
    let api_key = parsed
        .openai_api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let tokens = parsed.tokens;
    let access_token = tokens
        .as_ref()
        .and_then(|t| t.access_token.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if (parsed.auth_mode.as_deref() == Some("apikey")
        || (access_token.is_none() && api_key.is_some()))
        && let Some(key) = api_key
    {
        return Ok(CodexAuth::ApiKey { api_key: key });
    }
    let access_token = access_token
        .ok_or("codex: auth.json contains neither tokens.access_token nor OPENAI_API_KEY")?;
    let refresh_token = tokens
        .as_ref()
        .and_then(|t| t.refresh_token.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let id_token = tokens
        .as_ref()
        .and_then(|t| t.id_token.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let account_id = tokens
        .as_ref()
        .and_then(|t| t.account_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| extract_chatgpt_account_id(&access_token))
        .or_else(|| id_token.and_then(extract_chatgpt_account_id));
    let expires_at = jwt_exp(&access_token);
    Ok(CodexAuth::ChatGptOAuth {
        access_token,
        refresh_token,
        account_id,
        expires_at,
    })
}

fn load_codex_auth() -> Result<CodexAuth, String> {
    if let Ok(tok) = std::env::var("CODEX_ACCESS_TOKEN") {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return Ok(CodexAuth::ChatGptOAuth {
                access_token: trimmed.to_string(),
                refresh_token: None,
                account_id: extract_chatgpt_account_id(trimmed),
                expires_at: jwt_exp(trimmed),
            });
        }
    }
    for var in ["CODEX_API_KEY", "OPENAI_API_KEY"] {
        if let Ok(key) = std::env::var(var) {
            let trimmed = key.trim();
            if !trimmed.is_empty() {
                return Ok(CodexAuth::ApiKey {
                    api_key: trimmed.to_string(),
                });
            }
        }
    }
    let path = codex_auth_path().ok_or("codex: cannot locate ~/.codex/auth.json")?;
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("codex: cannot read {}: {e}", path.display()))?;
    parse_codex_auth_file(&raw)
}

fn get_codex_auth() -> Result<CodexAuth, String> {
    let now = now_secs();
    if let Ok(guard) = CODEX_AUTH_CACHE.lock()
        && let Some(cached) = guard.as_ref()
        && !cached.is_expiring_soon(now)
    {
        return Ok(cached.clone());
    }
    let mut auth = load_codex_auth()?;
    if auth.is_expiring_soon(now)
        && let CodexAuth::ChatGptOAuth {
            refresh_token: Some(ref rt),
            ref account_id,
            ..
        } = auth
    {
        let payload = json!({
            "client_id": CODEX_OAUTH_CLIENT_ID,
            "grant_type": "refresh_token",
            "refresh_token": rt,
            "scope": "openid profile email",
        });
        let headers = vec!["content-type: application/json".to_string()];
        if let Ok(raw) = curl_post_sync(
            OPENAI_OAUTH_TOKEN_URL,
            &headers,
            payload.to_string().as_bytes(),
            10.0,
        ) && let Ok(parsed) = serde_json::from_str::<OAuthRefreshResponse>(&raw)
            && let Some(new_access) = parsed.access_token.filter(|s| !s.trim().is_empty())
        {
            let new_refresh = parsed
                .refresh_token
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| rt.clone());
            let new_account = account_id
                .clone()
                .or_else(|| extract_chatgpt_account_id(&new_access))
                .or_else(|| {
                    parsed
                        .id_token
                        .as_deref()
                        .and_then(extract_chatgpt_account_id)
                });
            let new_exp = jwt_exp(&new_access)
                .or_else(|| parsed.expires_in.map(|secs| now.saturating_add(secs)));
            auth = CodexAuth::ChatGptOAuth {
                access_token: new_access,
                refresh_token: Some(new_refresh),
                account_id: new_account,
                expires_at: new_exp,
            };
        }
    }
    if let Ok(mut guard) = CODEX_AUTH_CACHE.lock() {
        *guard = Some(auth.clone());
    }
    Ok(auth)
}

fn normalize_codex_responses_url(base: &str, is_api_key: bool) -> String {
    let trimmed = base.trim_end_matches('/');
    if trimmed.ends_with("/responses") {
        trimmed.to_string()
    } else if is_api_key && trimmed == DEFAULT_CODEX_URL {
        format!("{DEFAULT_OPENAI_RESPONSES_URL}/responses")
    } else {
        format!("{trimmed}/responses")
    }
}

fn build_codex_prompt(ctx: &RequestContext) -> String {
    let mut sections = Vec::new();
    let context = format_shell_context(ctx);
    if !context.is_empty() {
        sections.push(context);
    }
    let edits = format_diff_steps(ctx);
    if !edits.is_empty() {
        sections.push(format!("Recent edits:\n{}", edits.join("\n---\n")));
    }
    sections.push(format!(
        "<|editable|>\n{}\n<|/editable|>",
        buffer_with_cursor(&ctx.buffer, ctx.cursor)
    ));
    sections.join("\n\n")
}

fn spawn_codex(
    ctx: &RequestContext,
) -> Result<(KillOnDropChild, TempFiles, ProviderState), String> {
    let auth = get_codex_auth()?;
    let base_url = std::env::var("CODEX_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CODEX_URL.to_string());
    let url = normalize_codex_responses_url(&base_url, auth.is_api_key());
    let model = std::env::var("CODEX_MODEL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CODEX_MODEL.to_string());
    let seq = CODEX_SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
    let session_id = format!("hikou-codex-{}-{seq}", now_secs());

    let mut headers = vec![
        format!("authorization: Bearer {}", auth.bearer_token()),
        "content-type: application/json".to_string(),
        "accept: text/event-stream".to_string(),
        format!("session_id: {session_id}"),
    ];
    if let CodexAuth::ChatGptOAuth { account_id, .. } = &auth {
        headers.push(format!("openai-beta: {CODEX_BETA_HEADER}"));
        headers.push(format!("originator: {CODEX_ORIGINATOR}"));
        headers.push(format!(
            "x-codex-turn-metadata: {CODEX_TURN_METADATA_HEADER}"
        ));
        if let Some(acct) = account_id.as_deref().filter(|s| !s.is_empty()) {
            headers.push(format!("chatgpt-account-id: {acct}"));
        }
    }

    let body = json!({
        "model": model,
        "instructions": CODEX_INSTRUCTIONS,
        "input": [{
            "role": "user",
            "content": [{
                "type": "input_text",
                "text": build_codex_prompt(ctx),
            }]
        }],
        "tools": [],
        "tool_choice": "auto",
        "parallel_tool_calls": false,
        "reasoning": { "effort": DEFAULT_CODEX_REASONING_EFFORT },
        "text": { "verbosity": "low" },
        "store": false,
        "stream": true,
    });
    let (child, files) = spawn_curl_post(
        "codex",
        &url,
        &headers,
        body.to_string().as_bytes(),
        TIMEOUT_SECS,
    )?;
    Ok((child, files, ProviderState::Codex))
}

fn extract_response_object_text(resp: &Value) -> Option<String> {
    if let Some(t) = resp.get("output_text").and_then(Value::as_str) {
        return Some(t.to_string());
    }
    let output = resp.get("output")?.as_array()?;
    let mut parts = Vec::new();
    for item in output {
        let Some(content) = item.get("content").and_then(Value::as_array) else {
            continue;
        };
        for c in content {
            let ctype = c.get("type").and_then(Value::as_str).unwrap_or("");
            if matches!(ctype, "output_text" | "text" | "")
                && let Some(t) = c.get("text").and_then(Value::as_str)
            {
                parts.push(t);
            }
        }
    }
    (!parts.is_empty()).then(|| parts.concat())
}

fn clean_codex_block(raw: &str) -> String {
    let mut s = raw.replace(CURSOR_MARKER, "");
    if let Some(idx) = s.find("<|editable|>") {
        let after = &s[idx + "<|editable|>".len()..];
        let inner = after.split("<|/editable|>").next().unwrap_or(after);
        s = inner
            .strip_prefix("\r\n")
            .or_else(|| inner.strip_prefix('\n'))
            .unwrap_or(inner)
            .strip_suffix('\n')
            .unwrap_or(inner)
            .to_string();
    } else {
        s = s.replace("<|/editable|>", "");
    }
    let trimmed_start = s.trim_start();
    if trimmed_start.starts_with("```") {
        let after_open = trimmed_start
            .split_once('\n')
            .map(|(_, rest)| rest)
            .unwrap_or("");
        return after_open
            .trim_end()
            .strip_suffix("```")
            .unwrap_or(after_open)
            .trim_end_matches(['\r', '\n'])
            .to_string();
    }
    s
}

fn parse_codex_response(raw: &str, exited: bool, current: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let text = if trimmed.starts_with('{') {
        if !exited {
            return Ok(None);
        }
        let val: Value =
            serde_json::from_str(trimmed).map_err(|e| format!("codex: invalid JSON: {e}"))?;
        if !val["error"].is_null() {
            return Err("codex: API error".into());
        }
        extract_response_object_text(&val).unwrap_or_default()
    } else {
        let mut deltas = String::new();
        let mut done_texts = Vec::new();
        let mut completed_text = None;
        for line in raw.lines() {
            let Some(data) = line.trim().strip_prefix("data:").map(str::trim) else {
                continue;
            };
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(ev) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            match ev.get("type").and_then(Value::as_str) {
                Some("error") => return Err("codex: stream error".into()),
                Some("response.failed") => return Err("codex: response failed".into()),
                Some("response.output_text.delta") => {
                    if let Some(d) = ev.get("delta").and_then(Value::as_str) {
                        deltas.push_str(d);
                    }
                }
                Some("response.output_text.done") => {
                    if let Some(t) = ev.get("text").and_then(Value::as_str) {
                        done_texts.push(t.to_string());
                    }
                }
                Some("response.completed") => {
                    if let Some(resp) = ev.get("response") {
                        completed_text = extract_response_object_text(resp);
                    }
                }
                _ => {}
            }
        }
        if !done_texts.is_empty() {
            done_texts.join("")
        } else if let Some(t) = completed_text {
            t
        } else if exited && !deltas.is_empty() {
            deltas
        } else {
            return Ok(None);
        }
    };
    Ok(sanitize_prediction(current, clean_codex_block(&text)))
}

// ── Claude Haiku provider ───────────────────────────────────────────────────

/// Matches `DEFAULT_TEXT_GENERATION_MODEL_BY_PROVIDER[CLAUDE_DRIVER_KIND]` in t3code.
const DEFAULT_CLAUDE_MODEL: &str = "claude-haiku-5-5";
const CLAUDE_JSON_SCHEMA: &str = r#"{"type":"object","properties":{"command":{"type":"string"}},"required":["command"],"additionalProperties":false}"#;

fn claude_binary() -> String {
    std::env::var("CLAUDE_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "claude".to_string())
}

fn find_in_path(bin: &str) -> Option<PathBuf> {
    let path = Path::new(bin);
    if path.components().count() > 1 {
        return path.is_file().then(|| path.to_path_buf());
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(bin))
        .find(|candidate| candidate.is_file())
}

fn has_claude_cli() -> bool {
    find_in_path(&claude_binary()).is_some()
}

fn build_claude_prompt(ctx: &RequestContext) -> String {
    let mut sections = Vec::new();
    sections.push(
        "Predict the next edit to the bash command line below. The <|cursor|> marker shows the cursor position. Return the updated command line in the `command` field (without <|cursor|>). If the command is already complete or no edit is helpful, return the original command line unchanged.".to_string(),
    );
    let context = format_shell_context(ctx);
    if !context.is_empty() {
        sections.push(context);
    }
    let edits = format_diff_steps(ctx);
    if !edits.is_empty() {
        sections.push(format!("Recent edits:\n{}", edits.join("\n---\n")));
    }
    sections.push(format!(
        "Command line:\n{}",
        buffer_with_cursor(&ctx.buffer, ctx.cursor)
    ));
    sections.join("\n\n")
}

fn spawn_claude(
    ctx: &RequestContext,
) -> Result<(KillOnDropChild, TempFiles, ProviderState), String> {
    let bin = claude_binary();
    let model = std::env::var("CLAUDE_TAB_MODEL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CLAUDE_MODEL.to_string());
    let prompt = build_claude_prompt(ctx);

    let files = TempFiles {
        body: private_temp_path("claude-prompt"),
        response: private_temp_path("claude-response"),
    };
    write_private_file(&files.body, prompt.as_bytes())
        .map_err(|e| format!("claude: cannot write prompt: {e}"))?;
    let stdin_file =
        std::fs::File::open(&files.body).map_err(|e| format!("claude: cannot open prompt: {e}"))?;
    let stdout_file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&files.response)
            .map_err(|e| format!("claude: cannot create response file: {e}"))?
    };

    // Follows t3code's ClaudeTextGeneration.ts invocation for lightweight JSON calls,
    // using temp_dir so Claude Code does not pollute ~/.claude/projects per shell cwd.
    let child = Command::new(&bin)
        .current_dir(std::env::temp_dir())
        .args([
            "-p",
            "--output-format",
            "json",
            "--json-schema",
            CLAUDE_JSON_SCHEMA,
            "--model",
            &model,
            "--effort",
            "low",
            "--settings",
            r#"{"disableAllHooks":true}"#,
            "--tools",
            "",
            "--disable-slash-commands",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--permission-mode",
            "dontAsk",
        ])
        .stdin(Stdio::from(stdin_file))
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("claude: cannot spawn {bin}: {e}"))?;

    Ok((KillOnDropChild::new(child), files, ProviderState::Claude))
}

fn parse_claude_response(raw: &str, current: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let val: Value =
        serde_json::from_str(trimmed).map_err(|e| format!("claude: invalid JSON output: {e}"))?;
    let envelope = if let Some(arr) = val.as_array() {
        arr.iter()
            .rev()
            .find(|m| m.get("type").and_then(Value::as_str) == Some("result"))
    } else {
        Some(&val)
    };
    let Some(env) = envelope else {
        return Ok(None);
    };
    if env.get("is_error").and_then(Value::as_bool) == Some(true) {
        return Err("claude: CLI returned error".into());
    }
    let cmd = env
        .get("structured_output")
        .and_then(|o| o.get("command"))
        .and_then(Value::as_str)
        .map(|s| s.replace(CURSOR_MARKER, ""));
    let Some(cmd) = cmd else {
        return Ok(None);
    };
    Ok(sanitize_prediction(current, cmd))
}

// ── Unified dispatch ────────────────────────────────────────────────────────

pub(crate) fn spawn_non_cursor(
    provider: ResolvedProvider,
    ctx: &RequestContext,
) -> Result<(KillOnDropChild, TempFiles, ProviderState), String> {
    match provider {
        ResolvedProvider::Cursor => Err("cursor is handled by cursor_tab".into()),
        ResolvedProvider::Antigravity => spawn_antigravity(ctx),
        ResolvedProvider::Codex => spawn_codex(ctx),
        ResolvedProvider::Claude => spawn_claude(ctx),
    }
}

pub(crate) fn parse_non_cursor(
    state: &ProviderState,
    raw: &[u8],
    exited: bool,
    current: &str,
) -> Result<Option<String>, String> {
    let text = String::from_utf8_lossy(raw);
    match state {
        ProviderState::Cursor => Err("cursor is handled by cursor_tab".into()),
        ProviderState::Antigravity { unfinished } => {
            parse_antigravity_sse(&text, unfinished.as_deref(), current)
        }
        ProviderState::Codex => parse_codex_response(&text, exited, current),
        ProviderState::Claude => {
            if !exited {
                return Ok(None);
            }
            parse_claude_response(&text, current)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor_tab::{BufferEdit, ContextSection};

    fn sample_ctx(buffer: &str, cursor: usize) -> RequestContext {
        RequestContext {
            cwd: "/tmp/demo".into(),
            sections: vec![ContextSection {
                title: "files in cwd".into(),
                text: "Cargo.toml src/".into(),
                max_lines: 6,
            }],
            history: vec!["git status".into(), "cargo check".into()],
            buffer: buffer.into(),
            cursor,
            edits: vec![BufferEdit {
                before: "git st".into(),
                after: buffer.into(),
                time_ms: 100,
            }],
        }
    }

    #[test]
    fn antigravity_builds_prefilled_request_and_parses_sse() {
        let ctx = sample_ctx("git sta", 7);
        let (req, unfinished) = build_antigravity_request(&ctx);
        assert_eq!(req["requestType"], "tab");
        assert_eq!(req["project"], ANTIGRAVITY_PROJECT);
        assert_eq!(unfinished.as_deref(), Some("git sta"));

        let sse = format!(
            "data: {}\n\ndata: {}\n\n",
            json!({"response": {"candidates": [{"content": {"parts": [{"text": "tus --short\""}]}}]}}),
            json!({"response": {"candidates": [{"content": {"parts": [{"text": "\n}"}]}}]}}),
        );
        assert_eq!(
            parse_antigravity_sse(&sse, unfinished.as_deref(), "git sta").unwrap(),
            Some("git status --short".into())
        );
    }

    #[test]
    fn antigravity_parses_full_replacement_when_cursor_midline() {
        let ctx = sample_ctx("gti status", 2);
        let (_, unfinished) = build_antigravity_request(&ctx);
        assert_eq!(unfinished, None);
        let sse = format!(
            "data: {}\n\n",
            json!({"response": {"candidates": [{"content": {"parts": [{"text": "\": \"git<|cursor|> status\"\n}"}]}}]}}),
        );
        assert_eq!(
            parse_antigravity_sse(&sse, None, "gti status").unwrap(),
            Some("git status".into())
        );
    }

    #[test]
    fn codex_normalizes_urls_and_parses_sse_and_json() {
        assert_eq!(
            normalize_codex_responses_url(DEFAULT_CODEX_URL, false),
            "https://chatgpt.com/backend-api/codex/responses"
        );
        assert_eq!(
            normalize_codex_responses_url(DEFAULT_CODEX_URL, true),
            "https://api.openai.com/v1/responses"
        );

        let sse = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"<|editable|>git sta\"}\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"tus<|/editable|>\"}\n",
            "data: [DONE]\n",
        );
        // Incomplete while still streaming.
        assert_eq!(parse_codex_response(sse, false, "git sta").unwrap(), None);
        // Complete once exited.
        assert_eq!(
            parse_codex_response(sse, true, "git sta").unwrap(),
            Some("git status".into())
        );

        let done_sse = "data: {\"type\":\"response.output_text.done\",\"text\":\"```bash\\ngit status -s\\n```\"}\n";
        assert_eq!(
            parse_codex_response(done_sse, false, "git sta").unwrap(),
            Some("git status -s".into())
        );

        let json_body = r#"{"output_text":"git status"}"#;
        assert_eq!(
            parse_codex_response(json_body, true, "git sta").unwrap(),
            Some("git status".into())
        );
    }

    #[test]
    fn claude_parses_structured_envelope_and_array() {
        let single = r#"{"structured_output":{"command":"git status --short"}}"#;
        assert_eq!(
            parse_claude_response(single, "git sta").unwrap(),
            Some("git status --short".into())
        );

        let arr = r#"[{"type":"assistant"},{"type":"result","structured_output":{"command":"git status<|cursor|>"}}]"#;
        assert_eq!(
            parse_claude_response(arr, "git sta").unwrap(),
            Some("git status".into())
        );

        let err = r#"{"is_error":true,"result":"rate limited"}"#;
        assert!(parse_claude_response(err, "git sta").is_err());
    }

    #[test]
    fn keyring_value_decodes_base64_and_plain_json() {
        use base64::Engine;
        let json = r#"{"token":{"access_token":"at-123"}}"#;
        let encoded = format!(
            "go-keyring-base64:{}",
            base64::engine::general_purpose::STANDARD.encode(json)
        );
        assert_eq!(access_token_from_keyring_value(&encoded).unwrap(), "at-123");
        assert_eq!(access_token_from_keyring_value(json).unwrap(), "at-123");
    }

    #[test]
    fn codex_auth_file_parses_api_key_and_oauth() {
        let api = r#"{"auth_mode":"apikey","OPENAI_API_KEY":"sk-test"}"#;
        assert!(matches!(
            parse_codex_auth_file(api).unwrap(),
            CodexAuth::ApiKey { api_key } if api_key == "sk-test"
        ));

        let oauth = r#"{"tokens":{"access_token":"tok","refresh_token":"ref","account_id":"acc"}}"#;
        assert!(matches!(
            parse_codex_auth_file(oauth).unwrap(),
            CodexAuth::ChatGptOAuth { access_token, refresh_token, account_id, .. }
                if access_token == "tok"
                    && refresh_token.as_deref() == Some("ref")
                    && account_id.as_deref() == Some("acc")
        ));
    }

    #[test]
    fn explicit_provider_resolution_returns_requested_kind() {
        assert_eq!(
            resolve_provider(AiProvider::Cursor),
            ResolvedProvider::Cursor
        );
        assert_eq!(
            resolve_provider(AiProvider::Antigravity),
            ResolvedProvider::Antigravity
        );
        assert_eq!(resolve_provider(AiProvider::Codex), ResolvedProvider::Codex);
        assert_eq!(
            resolve_provider(AiProvider::Claude),
            ResolvedProvider::Claude
        );
    }
}
