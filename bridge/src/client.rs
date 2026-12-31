//! Upstream `auto.install/1` HTTP/1.1 client and Auto Store state machine.
//!
//! Security boundaries:
//! - Accepts only an injected loopback origin `http://127.0.0.1:<port>` (1..=65535);
//!   never falls back to default port 17851 (which overlaps AutoCharts).
//! - Session credential stays strictly inside this process: sent only in the
//!   `Authorization: Bearer <cred>` header on GET requests and in the JSON body
//!   on POST requests. Never placed in URLs, logs, or UI-facing JSON responses.
//! - Zero writes occur when session config is missing, invalid, unreachable, or
//!   mismatched, or when a plan is expired, invalidated, or requests elevation.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::icons::{icon_src_for_app, icon_stem_for_app};
use crate::json::Value;

pub const INTERFACE: &str = "auto.install/1";
pub const SCHEMA_VERSION: i64 = 1;
pub const FORBIDDEN_DEFAULT_PORT: u16 = 17851;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Config {
    pub service_url: String,
    pub session_cred: String,
    pub timeout: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            service_url: String::new(),
            session_cred: String::new(),
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

impl Config {
    pub fn from_env() -> Self {
        Self {
            service_url: std::env::var("AUTO_STORE_SERVICE_URL").unwrap_or_default(),
            session_cred: std::env::var("AUTO_STORE_SESSION_CRED").unwrap_or_default(),
            ..Self::default()
        }
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn validate_service_url(raw: &str) -> Result<(String, u16), String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("missing_config".into());
    }
    let Some(rest) = trimmed.strip_prefix("http://127.0.0.1:") else {
        return Err("invalid_url".into());
    };
    if rest.is_empty() || rest.len() > 5 || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid_url".into());
    }
    let port: u16 = rest.parse().map_err(|_| "invalid_url".to_string())?;
    if port == 0 {
        return Err("invalid_url".into());
    }
    Ok((format!("http://127.0.0.1:{port}"), port))
}

pub fn percent_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

pub fn percent_decode_query(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err("truncated percent escape".into());
                }
                let hi = hex_val(bytes[i + 1])?;
                let lo = hex_val(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "invalid UTF-8 in query".into())
}

fn hex_val(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err("invalid percent escape".into()),
    }
}

pub fn redact(text: &str, cred: &str) -> String {
    if cred.is_empty() {
        return text.to_string();
    }
    text.replace(cred, "<redacted>")
}

pub fn format_bytes_label(bytes: Option<i64>) -> String {
    match bytes {
        None => "未知".into(),
        Some(n) if n < 0 => "未知".into(),
        Some(n) if n < 1024 => format!("{n} B"),
        Some(n) if n < 1024 * 1024 => format!("{:.1} KiB", n as f64 / 1024.0),
        Some(n) if n < 1024 * 1024 * 1024 => {
            format!("{:.1} MiB", n as f64 / (1024.0 * 1024.0))
        }
        Some(n) => format!("{:.2} GiB", n as f64 / (1024.0 * 1024.0 * 1024.0)),
    }
}

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = data.windows(2).position(|w| w == b"\r\n") else {
            return Err("truncated chunk size".into());
        };
        let line = std::str::from_utf8(&data[..pos]).map_err(|_| "invalid chunk size utf8")?;
        let hex_part = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex_part, 16).map_err(|_| "bad chunk size")?;
        data = &data[pos + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len() < size + 2 {
            return Err("truncated chunk payload".into());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

pub fn send_http(
    port: u16,
    method: &str,
    target: &str,
    bearer: Option<&str>,
    json_body: Option<&str>,
    timeout: Duration,
) -> Result<HttpResponse, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("connect failed: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let mut req = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n"
    );
    if let Some(tok) = bearer {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if let Some(body) = json_body {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        req.push_str(body);
    } else {
        req.push_str("\r\n");
    }

    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write failed: {e}"))?;
    let _ = stream.flush();

    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len() + n > MAX_RESPONSE_BYTES {
                    return Err("upstream response exceeded size limit".into());
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("read failed: {e}")),
        }
    }

    let Some(head_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("malformed HTTP response: missing header terminator".into());
    };
    let head = std::str::from_utf8(&raw[..head_end]).map_err(|_| "invalid response headers")?;
    let mut lines = head.lines();
    let status_line = lines.next().ok_or("missing status line")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or("invalid status code")?;

    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            } else if key == "content-length" {
                content_length = val.parse().ok();
            }
        }
    }

    let body_bytes = &raw[head_end + 4..];
    let decoded = if is_chunked {
        decode_chunked(body_bytes)?
    } else if let Some(len) = content_length {
        if body_bytes.len() < len {
            return Err("truncated HTTP response body".into());
        }
        body_bytes[..len].to_vec()
    } else {
        body_bytes.to_vec()
    };

    let body = String::from_utf8(decoded).map_err(|_| "invalid UTF-8 in response body")?;
    Ok(HttpResponse { status, body })
}

#[derive(Clone, Debug)]
pub struct CatalogEntryView {
    pub id: String,
    pub title: String,
    pub title_zh: String,
    pub summary: String,
    pub card_summary: String,
    pub icon: String,
    pub icon_src: String,
    pub icon_light_url: String,
    pub icon_dark_url: String,
    pub category: String,
    pub release_notes: String,
    pub item_kind: String,
    pub availability: String,
    pub provider: String,
    pub package_id: String,
    pub scope: String,
    pub version: String,
    pub installed_version: String,
    pub previous_version: String,
    pub ownership: String,
    pub actions: Vec<String>,
    pub reason: String,
    pub can_install: bool,
    pub can_update: bool,
    pub can_uninstall: bool,
    pub action_note: String,
    pub install_state: String,
    pub active_task_id: String,
}

pub fn truncate_card_summary(raw: &str, max_cols: usize) -> String {
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let col_width = |c: char| if (c as u32) >= 0x1100 { 2usize } else { 1usize };
    let total_cols: usize = normalized.chars().map(col_width).sum();
    if total_cols <= max_cols {
        return normalized;
    }
    let limit = max_cols.saturating_sub(3);
    let mut used = 0usize;
    let mut end_idx = 0usize;
    for (idx, ch) in normalized.char_indices() {
        let w = col_width(ch);
        if used + w > limit {
            break;
        }
        used += w;
        end_idx = idx + ch.len_utf8();
    }
    let prefix = normalized[..end_idx].trim_end();
    format!("{prefix}...")
}

pub fn icon_http_url(base: &str, theme: &str, stem: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.is_empty() || stem.is_empty() || !matches!(theme, "light" | "dark") {
        return String::new();
    }
    format!("{base}/api/store/icon/{theme}/{stem}.png")
}

pub fn fallback_category_for_id(id: &str) -> &'static str {
    match id {
        "auto-scape" => "browser",
        "auto-edit" | "auto-jade" => "editor",
        "auto-explorer" | "auto-store" | "auto-input" | "auto-term" | "auto-calc"
        | "auto-launcher" => "system",
        _ => "",
    }
}

pub fn fallback_title_zh_for_id(id: &str) -> &'static str {
    match id {
        "auto-scape" => "AutoScape 浏览器",
        "auto-edit" => "AutoEdit 编辑器",
        "auto-jade" => "玉简编辑",
        "auto-explorer" => "文件管理器",
        "auto-store" => "Auto Store · 软件中心",
        "auto-input" => "AutoInput 输入法",
        _ => "",
    }
}

pub fn short_catalog_revision(rev: &str) -> String {
    let trimmed = rev.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stripped = trimmed
        .strip_prefix("no-host-catalog:")
        .unwrap_or(trimmed);
    if let Some((prefix, suffix)) = stripped.rsplit_once('-') {
        if suffix.len() >= 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
            return format!("{prefix} ({})", &suffix[..8]);
        }
    }
    if stripped.chars().count() <= 32 {
        stripped.to_string()
    } else {
        let end: String = stripped.chars().take(29).collect();
        format!("{end}...")
    }
}

pub fn current_host_platform() -> String {
    let os = match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "macos",
        "linux" => "linux",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        other => other,
    };
    format!("{os}/{arch}")
}

impl CatalogEntryView {
    pub fn to_value(&self) -> Value {
        let mut o = Value::object();
        o.insert("id", Value::Str(self.id.clone()));
        o.insert("title", Value::Str(self.title.clone()));
        o.insert("title_zh", Value::Str(self.title_zh.clone()));
        o.insert("summary", Value::Str(self.summary.clone()));
        o.insert("card_summary", Value::Str(self.card_summary.clone()));
        o.insert("icon", Value::Str(self.icon.clone()));
        o.insert("icon_src", Value::Str(self.icon_src.clone()));
        o.insert("icon_light_url", Value::Str(self.icon_light_url.clone()));
        o.insert("icon_dark_url", Value::Str(self.icon_dark_url.clone()));
        o.insert("category", Value::Str(self.category.clone()));
        o.insert("release_notes", Value::Str(self.release_notes.clone()));
        o.insert("item_kind", Value::Str(self.item_kind.clone()));
        o.insert("availability", Value::Str(self.availability.clone()));
        o.insert("provider", Value::Str(self.provider.clone()));
        o.insert("package_id", Value::Str(self.package_id.clone()));
        o.insert("scope", Value::Str(self.scope.clone()));
        o.insert("version", Value::Str(self.version.clone()));
        o.insert("installed_version", Value::Str(self.installed_version.clone()));
        o.insert("previous_version", Value::Str(self.previous_version.clone()));
        o.insert("ownership", Value::Str(self.ownership.clone()));
        o.insert(
            "actions",
            Value::Array(self.actions.iter().map(|s| Value::Str(s.clone())).collect()),
        );
        o.insert("reason", Value::Str(self.reason.clone()));
        o.insert("can_install", Value::Bool(self.can_install));
        o.insert("can_update", Value::Bool(self.can_update));
        o.insert("can_uninstall", Value::Bool(self.can_uninstall));
        o.insert("action_note", Value::Str(self.action_note.clone()));
        o.insert("install_state", Value::Str(self.install_state.clone()));
        o.insert("active_task_id", Value::Str(self.active_task_id.clone()));
        o
    }
}

#[derive(Clone, Debug)]
pub struct InventoryEntryView {
    pub provider: String,
    pub package_id: String,
    pub source: String,
    pub scope: String,
    pub version: String,
    pub previous_version: String,
    pub ownership: String,
    pub install_path: String,
}

impl InventoryEntryView {
    fn is_store_app(&self) -> bool {
        self.provider == "auto-pacs"
            && self.scope == "user"
            && self.ownership == "managed"
            && !self.package_id.trim().is_empty()
    }

    pub fn to_value(&self) -> Value {
        let mut o = Value::object();
        o.insert("provider", Value::Str(self.provider.clone()));
        o.insert("package_id", Value::Str(self.package_id.clone()));
        o.insert("source", Value::Str(self.source.clone()));
        o.insert("scope", Value::Str(self.scope.clone()));
        o.insert("version", Value::Str(self.version.clone()));
        o.insert("previous_version", Value::Str(self.previous_version.clone()));
        o.insert("ownership", Value::Str(self.ownership.clone()));
        o.insert("install_path", Value::Str(self.install_path.clone()));
        o
    }
}

#[derive(Clone, Debug)]
pub struct PlanView {
    pub plan_id: String,
    pub id: String,
    pub title: String,
    pub op: String,
    pub provider: String,
    pub package_id: String,
    pub scope: String,
    pub source: String,
    pub target_version: String,
    pub current_version: String,
    pub install_path: String,
    pub estimated_download_bytes: Option<i64>,
    pub download_size_label: String,
    pub requires_elevation: bool,
    pub catalog_revision: String,
    pub state_token: String,
    pub expires_at_ms: i64,
    pub expired: bool,
    pub idempotency_key: String,
    pub from_retry_task: String,
}

impl PlanView {
    pub fn to_value(&self) -> Value {
        let mut o = Value::object();
        o.insert("plan_id", Value::Str(self.plan_id.clone()));
        o.insert("id", Value::Str(self.id.clone()));
        o.insert("title", Value::Str(self.title.clone()));
        o.insert("op", Value::Str(self.op.clone()));
        o.insert("provider", Value::Str(self.provider.clone()));
        o.insert("package_id", Value::Str(self.package_id.clone()));
        o.insert("scope", Value::Str(self.scope.clone()));
        o.insert("source", Value::Str(self.source.clone()));
        o.insert("target_version", Value::Str(self.target_version.clone()));
        o.insert("current_version", Value::Str(self.current_version.clone()));
        o.insert("install_path", Value::Str(self.install_path.clone()));
        o.insert(
            "estimated_download_bytes",
            self.estimated_download_bytes
                .map(Value::Int)
                .unwrap_or(Value::Null),
        );
        o.insert(
            "download_size_label",
            Value::Str(self.download_size_label.clone()),
        );
        o.insert("requires_elevation", Value::Bool(self.requires_elevation));
        o.insert("catalog_revision", Value::Str(self.catalog_revision.clone()));
        o.insert("state_token", Value::Str(self.state_token.clone()));
        o.insert("expires_at_ms", Value::Int(self.expires_at_ms));
        o.insert("expired", Value::Bool(self.expired));
        o.insert("idempotency_key", Value::Str(self.idempotency_key.clone()));
        o.insert("from_retry_task", Value::Str(self.from_retry_task.clone()));
        o
    }
}

#[derive(Clone, Debug)]
pub struct TaskView {
    pub task_id: String,
    pub plan_id: String,
    pub id: String,
    pub op: String,
    pub state: String,
    pub target_provider: String,
    pub target_package_id: String,
    pub target_scope: String,
    pub target_source: String,
    pub target_version: String,
    pub install_path: String,
    pub failure_code: String,
    pub failure_message: String,
    pub retryable: bool,
    pub recovered: bool,
    pub progress_stage: String,
    pub progress_percent: i64,
    pub progress_label: String,
    pub delta_summary: String,
    pub reconciled_label: String,
    pub verified: bool,
}

impl TaskView {
    pub fn to_value(&self) -> Value {
        let mut o = Value::object();
        o.insert("task_id", Value::Str(self.task_id.clone()));
        o.insert("plan_id", Value::Str(self.plan_id.clone()));
        o.insert("id", Value::Str(self.id.clone()));
        o.insert("op", Value::Str(self.op.clone()));
        o.insert("state", Value::Str(self.state.clone()));
        o.insert("target_provider", Value::Str(self.target_provider.clone()));
        o.insert("target_package_id", Value::Str(self.target_package_id.clone()));
        o.insert("target_scope", Value::Str(self.target_scope.clone()));
        o.insert("target_source", Value::Str(self.target_source.clone()));
        o.insert("target_version", Value::Str(self.target_version.clone()));
        o.insert("install_path", Value::Str(self.install_path.clone()));
        o.insert("failure_code", Value::Str(self.failure_code.clone()));
        o.insert("failure_message", Value::Str(self.failure_message.clone()));
        o.insert("retryable", Value::Bool(self.retryable));
        o.insert("recovered", Value::Bool(self.recovered));
        o.insert("progress_stage", Value::Str(self.progress_stage.clone()));
        o.insert("progress_percent", Value::Int(self.progress_percent));
        o.insert("progress_label", Value::Str(self.progress_label.clone()));
        o.insert("delta_summary", Value::Str(self.delta_summary.clone()));
        o.insert("reconciled_label", Value::Str(self.reconciled_label.clone()));
        o.insert("verified", Value::Bool(self.verified));
        o
    }
}

struct PendingUninstall {
    task_id: String,
    package_id: String,
    title: String,
    missed_checks: u8,
}

#[derive(Default)]
struct InnerState {
    session_state: String,
    session_ready: bool,
    session_error_code: String,
    session_error_message: String,
    service_base: String,
    bridge_base_url: String,
    service_port: Option<u16>,
    query: String,
    active_filter: String,
    active_category: String,
    latest_query_rev: u64,
    applied_query_rev: u64,
    catalog_revision: String,
    catalog_top_provider: String,
    catalog_error: String,
    entries: Vec<CatalogEntryView>,
    selected_id: String,
    active_plan: Option<PlanView>,
    plan_epoch: u64,
    last_task_id: String,
    pending_uninstalls: Vec<PendingUninstall>,
    inventory_state_token: String,
    inventory_error: String,
    inventory: Vec<InventoryEntryView>,
    tasks_error: String,
    tasks: Vec<TaskView>, // newest first, including per-app status lookups
    status_message: String,
    upstream_plan_calls: u64,
    upstream_submit_calls: u64,
    upstream_retry_calls: u64,
}

impl InnerState {
    // Only report receipts accepted by this window. Opening the store, loading
    // history, or refreshing a task must never replay a previous success.
    fn take_uninstall_notice(&mut self) -> Option<(bool, String)> {
        for (index, pending) in self.pending_uninstalls.iter_mut().enumerate() {
            let task = self.tasks.iter().find(|t| {
                t.task_id == pending.task_id
                    && t.op == "uninstall"
                    && t.target_package_id == pending.package_id
                    && t.target_provider == "auto-pacs"
                    && t.target_scope == "user"
            });
            let name = &pending.title;
            let notice = match task.filter(|_| self.tasks_error.is_empty()) {
                Some(t) if t.state == "succeeded" && t.verified && self.inventory_error.is_empty() => {
                    (true, format!("{name} 卸载成功"))
                }
                Some(t) if matches!(t.state.as_str(), "failed" | "interrupted" | "cancelled") => {
                    (false, format!("{name} 未能卸载，请查看任务列表"))
                }
                Some(t) if matches!(t.state.as_str(), "queued" | "preparing" | "running" | "reconciling") => {
                    pending.missed_checks = 0;
                    continue;
                }
                // A terminal task can arrive before the inventory change. Allow
                // several more reads, even when there are no running tasks.
                _ => {
                    pending.missed_checks += 1;
                    if pending.missed_checks < 5 {
                        continue;
                    }
                    (false, format!("{name} 卸载结果待核实，请刷新任务列表"))
                }
            };
            self.pending_uninstalls.remove(index);
            return Some(notice);
        }
        None
    }
}

#[derive(Clone)]
pub struct StoreClient {
    config: Config,
    inner: Arc<Mutex<InnerState>>,
}

fn describe_entry_action(
    provider: &str,
    scope: &str,
    availability: &str,
    ownership: &str,
    actions: &[String],
    reason: &str,
    installed_version: &str,
    target_version: &str,
) -> (bool, bool, String) {
    let has_install = actions.iter().any(|a| a == "install");
    let has_update = actions.iter().any(|a| a == "update");
    if ownership == "system" {
        return (false, false, "系统预装项（只读）".into());
    }
    if ownership == "external" {
        return (false, false, "外部管理应用（只读）".into());
    }
    if availability == "unsupported" {
        if reason == "platform_unsupported" {
            return (false, false, "当前系统暂不支持（仅发布其他平台包）".into());
        }
        return (false, false, format!("当前平台不支持{}", reason_suffix(reason)));
    }
    if availability == "unavailable" {
        return (false, false, format!("暂不可用{}", reason_suffix(reason)));
    }
    if provider != "auto-pacs" {
        if provider.is_empty() {
            return (false, false, "缺少来源信息，仅支持 auto-pacs 用户应用".into());
        }
        return (
            false,
            false,
            format!("来源为 {provider}（只读，仅写入 auto-pacs 用户应用）"),
        );
    }
    if scope != "user" {
        return (false, false, format!("范围为 {scope}（仅支持用户级安装与更新）"));
    }
    if ownership == "managed" && !installed_version.is_empty() {
        if has_update && !target_version.is_empty() && target_version != installed_version {
            return (
                false,
                true,
                "有新版本可更新（更新期间不影响正在运行的旧版）".into(),
            );
        }
        return (false, false, "已是最新版本".into());
    }
    if !has_install {
        return (false, false, format!("无安装动作{}", reason_suffix(reason)));
    }
    (true, false, "可通过 auto-pacs 用户级安装".into())
}

fn reason_suffix(reason: &str) -> String {
    if reason.is_empty() {
        String::new()
    } else {
        format!("：{reason}")
    }
}

fn parse_catalog_entry(v: &Value) -> CatalogEntryView {
    let id = v.get_str("id").unwrap_or("").to_string();
    let title = v.get_str("title").unwrap_or(&id).to_string();
    let title_zh_raw = v.get_str("title_zh").unwrap_or("").trim();
    let title_zh = if title_zh_raw.is_empty() {
        fallback_title_zh_for_id(&id).to_string()
    } else {
        title_zh_raw.to_string()
    };
    let summary = v.get_str("summary").unwrap_or("").to_string();
    let card_summary = truncate_card_summary(&summary, 46);
    let icon_raw = v.get_str("icon").unwrap_or("").trim();
    let icon = if icon_raw.is_empty() {
        "package".to_string()
    } else {
        icon_raw.to_string()
    };
    let icon_src = icon_src_for_app(&id);
    let category_raw = v.get_str("category").unwrap_or("").trim();
    let category = if category_raw.is_empty() {
        fallback_category_for_id(&id).to_string()
    } else {
        category_raw.to_string()
    };
    let release_notes = v.get_str("release_notes").unwrap_or("").to_string();
    let item_kind = v.get_str("item_kind").unwrap_or("").to_string();
    let availability = v.get_str("availability").unwrap_or("").to_string();
    let reason = v.get_str("reason").unwrap_or("").to_string();

    let mapping = v.get("mapping");
    let provider = mapping
        .and_then(|m| m.get_str("provider"))
        .unwrap_or("")
        .to_string();
    let package_id = mapping
        .and_then(|m| m.get_str("package_id"))
        .unwrap_or(&id)
        .to_string();
    let scope = mapping
        .and_then(|m| m.get_str("scope"))
        .unwrap_or("")
        .to_string();
    let version = mapping
        .and_then(|m| m.get_str("version"))
        .unwrap_or("")
        .to_string();

    let installed = v.get("installed").filter(|x| !x.is_null());
    let installed_version = installed
        .and_then(|i| i.get_str("version"))
        .unwrap_or("")
        .to_string();
    let previous_version = installed
        .and_then(|i| i.get_str("previous_version"))
        .unwrap_or("")
        .to_string();
    let ownership = installed
        .and_then(|i| i.get_str("ownership"))
        .unwrap_or("")
        .to_string();

    let actions: Vec<String> = v
        .get_array("actions")
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    let (can_install, can_update, action_note) = describe_entry_action(
        &provider,
        &scope,
        &availability,
        &ownership,
        &actions,
        &reason,
        &installed_version,
        &version,
    );

    let can_uninstall = provider == "auto-pacs"
        && scope == "user"
        && ownership == "managed"
        && !installed_version.is_empty()
        && actions.iter().any(|a| a == "uninstall");

    let install_state = if can_update {
        "update_available".to_string()
    } else if !installed_version.is_empty() {
        "installed".to_string()
    } else if can_install {
        "available".to_string()
    } else {
        "unavailable".to_string()
    };

    CatalogEntryView {
        id,
        title,
        title_zh,
        summary,
        card_summary,
        icon,
        icon_src,
        icon_light_url: String::new(),
        icon_dark_url: String::new(),
        category,
        release_notes,
        item_kind,
        availability,
        provider,
        package_id,
        scope,
        version,
        installed_version,
        previous_version,
        ownership,
        actions,
        reason,
        can_install,
        can_update,
        can_uninstall,
        action_note,
        install_state,
        active_task_id: String::new(),
    }
}

fn parse_inventory_entry(v: &Value) -> InventoryEntryView {
    InventoryEntryView {
        provider: v.get_str("provider").unwrap_or("").to_string(),
        package_id: v.get_str("package_id").unwrap_or("").to_string(),
        source: v.get_str("source").unwrap_or("").to_string(),
        scope: v.get_str("scope").unwrap_or("").to_string(),
        version: v.get_str("version").unwrap_or("").to_string(),
        previous_version: v.get_str("previous_version").unwrap_or("").to_string(),
        ownership: v.get_str("ownership").unwrap_or("").to_string(),
        install_path: v.get_str("install_path").unwrap_or("").to_string(),
    }
}

fn parse_plan_view(v: &Value, from_retry_task: &str, current_ms: i64) -> PlanView {
    let plan_id = v.get_str("plan_id").unwrap_or("").to_string();
    let target = v.get("target");
    let provider = target
        .and_then(|t| t.get_str("provider"))
        .unwrap_or("")
        .to_string();
    let package_id = target
        .and_then(|t| t.get_str("package_id"))
        .unwrap_or("")
        .to_string();
    let scope = target
        .and_then(|t| t.get_str("scope"))
        .unwrap_or("")
        .to_string();
    let source = target
        .and_then(|t| t.get_str("source"))
        .unwrap_or("")
        .to_string();
    let estimated_download_bytes = v.get_i64("estimated_download_bytes");
    let download_size_label = format_bytes_label(estimated_download_bytes);
    let expires_at_ms = v.get_i64("expires_at_ms").unwrap_or(0);
    let expired = expires_at_ms > 0 && current_ms >= expires_at_ms;
    let idempotency_key = if plan_id.is_empty() {
        String::new()
    } else {
        format!("store-confirm-{plan_id}")
    };

    PlanView {
        plan_id,
        id: v.get_str("id").unwrap_or("").to_string(),
        title: v.get_str("title").unwrap_or("").to_string(),
        op: v.get_str("op").unwrap_or("install").to_string(),
        provider,
        package_id,
        scope,
        source,
        target_version: v.get_str("target_version").unwrap_or("").to_string(),
        current_version: v.get_str("current_version").unwrap_or("").to_string(),
        install_path: v.get_str("install_path").unwrap_or("").to_string(),
        estimated_download_bytes,
        download_size_label,
        requires_elevation: v.get_bool("requires_elevation").unwrap_or(false),
        catalog_revision: v.get_str("catalog_revision").unwrap_or("").to_string(),
        state_token: v.get_str("state_token").unwrap_or("").to_string(),
        expires_at_ms,
        expired,
        idempotency_key,
        from_retry_task: from_retry_task.to_string(),
    }
}

pub fn format_task_progress(
    stage: &str,
    downloaded_bytes: i64,
    total_bytes: i64,
    percent: Option<i64>,
) -> String {
    match stage {
        "downloading" => {
            let pct_text = percent
                .filter(|p| (0..=100).contains(p))
                .map(|p| format!(" {p}%"))
                .unwrap_or_default();
            if total_bytes > 0 {
                format!(
                    "下载中{pct_text} ({} / {})",
                    format_bytes_label(Some(downloaded_bytes)),
                    format_bytes_label(Some(total_bytes))
                )
            } else if downloaded_bytes > 0 {
                format!("下载中{pct_text} ({})", format_bytes_label(Some(downloaded_bytes)))
            } else {
                format!("下载中{pct_text}")
            }
        }
        "verifying" => "校验签名与摘要…".into(),
        "extracting" => "解压中…".into(),
        "activating" => "正在激活…".into(),
        "checking_index" => "检查索引…".into(),
        _ => String::new(),
    }
}

fn parse_count_after(text: &str, marker: &str) -> Option<i64> {
    let idx = text.find(marker)?;
    let rest = &text[idx + marker.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

pub fn format_delta_summary(stdout_tail: &str) -> String {
    if !stdout_tail.contains("Incremental update reused ") {
        return String::new();
    }
    let reused = parse_count_after(stdout_tail, "reused ").unwrap_or(0);
    let patched = parse_count_after(stdout_tail, "patched ").unwrap_or(0);
    let downloaded = parse_count_after(stdout_tail, "downloaded ").unwrap_or(0);
    if let Some(wire_idx) = stdout_tail.find("(wire ") {
        let rest = &stdout_tail[wire_idx + 6..];
        if let Some(end_idx) = rest.find(')') {
            let inner = &rest[..end_idx];
            // "<wire> / <full> bytes, saved <pct>%"
            if let Some((size_part, saved_part)) = inner.split_once(" bytes, saved ") {
                let pct = saved_part.trim_end_matches('%').trim();
                if let Some((w_str, f_str)) = size_part.split_once(" / ") {
                    let wire = w_str.trim().parse::<i64>().ok();
                    let full = f_str.trim().parse::<i64>().ok();
                    if patched > 0 {
                        return format!(
                            "增量省流 {pct}% · 差分 {patched} 项 · 复用 {reused} 项 · 下载 {} / {}",
                            format_bytes_label(wire),
                            format_bytes_label(full)
                        );
                    }
                    return format!(
                        "增量省流 {pct}% · 本地复用 {reused} 项 · 下载 {} / {}",
                        format_bytes_label(wire),
                        format_bytes_label(full)
                    );
                }
            }
        }
    }
    if patched > 0 {
        format!("增量更新 · 差分 {patched} 项 · 本地复用 {reused} 项 · 拉取 {downloaded} 项")
    } else {
        format!("增量更新 · 本地复用 {reused} 项 · 拉取 {downloaded} 项")
    }
}

fn parse_task_view(v: &Value, inventory: &[InventoryEntryView]) -> TaskView {
    let task_id = v.get_str("task_id").unwrap_or("").to_string();
    let plan_id = v.get_str("plan_id").unwrap_or("").to_string();
    let id = v.get_str("id").unwrap_or("").to_string();
    let op = v.get_str("op").unwrap_or("install").to_string();
    let state = v.get_str("state").unwrap_or("").to_string();
    let target = v.get("target");
    let target_provider = target
        .and_then(|t| t.get_str("provider"))
        .unwrap_or("")
        .to_string();
    let target_package_id = target
        .and_then(|t| t.get_str("package_id"))
        .unwrap_or(&id)
        .to_string();
    let target_scope = target
        .and_then(|t| t.get_str("scope"))
        .unwrap_or("")
        .to_string();
    let target_source = target
        .and_then(|t| t.get_str("source"))
        .unwrap_or("")
        .to_string();
    // Successful removal has no "after" entry. Display what was removed.
    let snapshot = if op == "uninstall" {
        v.get("before")
    } else {
        v.get("after")
    };
    let target_version = snapshot
        .and_then(|a| a.get_str("version"))
        .or_else(|| v.get_str("target_version"))
        .unwrap_or("")
        .to_string();
    let install_path = snapshot
        .and_then(|a| a.get_str("install_path"))
        .or_else(|| v.get_str("install_path"))
        .unwrap_or("")
        .to_string();
    let failure = v.get("failure").filter(|x| !x.is_null());
    let failure_code = failure
        .and_then(|f| f.get_str("code"))
        .unwrap_or("")
        .to_string();
    let failure_message = failure
        .and_then(|f| f.get_str("message"))
        .unwrap_or("")
        .to_string();
    let retryable = failure
        .and_then(|f| f.get_bool("retryable"))
        .unwrap_or(false);
    let recovered = v.get_bool("recovered").unwrap_or(false);

    let progress = v.get("progress").filter(|x| !x.is_null());
    let progress_stage = progress
        .and_then(|p| p.get_str("stage"))
        .unwrap_or("")
        .to_string();
    let downloaded_bytes = progress
        .and_then(|p| p.get_i64("downloaded_bytes"))
        .unwrap_or(0);
    let total_bytes = progress
        .and_then(|p| p.get_i64("total_bytes"))
        .unwrap_or(0);
    let progress_percent_opt = progress.and_then(|p| p.get_i64("percent"));
    let progress_percent = progress_percent_opt.unwrap_or(-1);
    let progress_label = format_task_progress(
        &progress_stage,
        downloaded_bytes,
        total_bytes,
        progress_percent_opt,
    );
    let stdout_tail = v
        .get("outcome")
        .and_then(|o| o.get_str("stdout_tail"))
        .unwrap_or("");
    let delta_summary = format_delta_summary(stdout_tail);

    let (reconciled_label, verified) = reconcile_task_for_op(
        &op,
        &state,
        &target_provider,
        &target_package_id,
        &target_scope,
        &target_version,
        &install_path,
        inventory,
    );

    TaskView {
        task_id,
        plan_id,
        id,
        op,
        state,
        target_provider,
        target_package_id,
        target_scope,
        target_source,
        target_version,
        install_path,
        failure_code,
        failure_message,
        retryable,
        recovered,
        progress_stage,
        progress_percent,
        progress_label,
        delta_summary,
        reconciled_label,
        verified,
    }
}

pub fn reconcile_task_for_op(
    op: &str,
    state: &str,
    provider: &str,
    package_id: &str,
    scope: &str,
    version: &str,
    install_path: &str,
    inventory: &[InventoryEntryView],
) -> (String, bool) {
    if op == "uninstall" {
        return match state {
            "succeeded" => {
                let matched = inventory.iter().any(|item| {
                    item.provider == provider
                        && item.package_id == package_id
                        && item.scope == scope
                });
                if !matched {
                    ("卸载完成".into(), true)
                } else {
                    ("待核实".into(), false)
                }
            }
            "failed" => ("卸载失败".into(), false),
            _ => reconcile_task(state, provider, package_id, scope, version, install_path, inventory),
        };
    }
    let (label, verified) =
        reconcile_task(state, provider, package_id, scope, version, install_path, inventory);
    if op == "update" {
        return match state {
            "succeeded" if verified => ("更新完成".into(), true),
            "failed" => ("更新失败".into(), false),
            _ => (label, verified),
        };
    }
    (label, verified)
}

pub fn reconcile_task(
    state: &str,
    provider: &str,
    package_id: &str,
    scope: &str,
    version: &str,
    install_path: &str,
    inventory: &[InventoryEntryView],
) -> (String, bool) {
    match state {
        "succeeded" => {
            let matched = inventory.iter().any(|item| {
                let id_ok = item.provider == provider
                    && item.package_id == package_id
                    && item.scope == scope;
                let ver_ok = version.is_empty() || item.version == version;
                let path_ok = install_path.is_empty()
                    || item.install_path.is_empty()
                    || item.install_path == install_path;
                id_ok && ver_ok && path_ok
            });
            if matched {
                ("安装完成".into(), true)
            } else {
                ("待核实".into(), false)
            }
        }
        "failed" => ("安装失败".into(), false),
        "interrupted" => ("任务中断".into(), false),
        "queued" => ("排队中".into(), false),
        "preparing" => ("准备中".into(), false),
        "running" => ("执行中".into(), false),
        "reconciling" => ("回读核对中".into(), false),
        other => (format!("未知状态: {other}"), false),
    }
}

fn parse_upstream_error(body: &str, status: u16, cred: &str) -> (String, String) {
    if let Ok(v) = crate::json::parse(body) {
        let code = v
            .get_str("code")
            .or_else(|| v.get("error").and_then(|e| e.get_str("code")))
            .unwrap_or("upstream_error")
            .to_string();
        let message = v
            .get_str("message")
            .or_else(|| v.get("error").and_then(|e| e.get_str("message")))
            .unwrap_or("服务返回错误")
            .to_string();
        let message = redact(&message, cred);
        if code == "state_changed" {
            if let Some(path) = message.strip_prefix("launcher path is already occupied: ") {
                return (code, format!("启动器路径已被其他文件占用，未覆盖 {path}"));
            }
        }
        return (code, message);
    }
    (
        format!("http_{status}"),
        redact(&format!("服务返回 HTTP {status}"), cred),
    )
}

fn err_response(http_status: u16, code: &str, message: &str) -> Value {
    let mut o = Value::object();
    o.insert("ok", Value::Bool(false));
    o.insert("http_status", Value::Int(http_status as i64));
    o.insert("code", Value::Str(code.to_string()));
    o.insert("message", Value::Str(message.to_string()));
    o
}

impl StoreClient {
    #[cfg(test)]
    pub fn new(config: Config) -> Self {
        Self::new_with_base(config, String::new())
    }

    pub fn new_with_base(config: Config, bridge_base_url: String) -> Self {
        let mut inner = InnerState::default();
        inner.session_state = "unchecked".into();
        inner.active_filter = "all".into();
        inner.bridge_base_url = bridge_base_url;
        inner.status_message = "正在核对安装服务".into();
        Self {
            config,
            inner: Arc::new(Mutex::new(inner)),
        }
    }

    pub fn check_session(&self) -> Value {
        let cred = self.config.session_cred.clone();
        let (base, port) = match validate_service_url(&self.config.service_url) {
            Ok(pair) => pair,
            Err(code) => {
                let msg = if code == "missing_config" {
                    "未注入可信安装服务地址（AUTO_STORE_SERVICE_URL）"
                } else {
                    "服务地址非法：仅接受 http://127.0.0.1:<端口>"
                };
                let mut st = self.inner.lock().unwrap();
                st.session_ready = false;
                st.session_state = code.clone();
                st.session_error_code = code.clone();
                st.session_error_message = msg.into();
                st.service_base.clear();
                st.service_port = None;
                st.status_message = msg.into();
                let mut out = err_response(0, &code, msg);
                out.insert("state", Value::Str(code));
                out.insert("base_url", Value::Str(String::new()));
                out.insert("interface", Value::Str(String::new()));
                out.insert("schema_version", Value::Int(0));
                return out;
            }
        };

        if cred.trim().is_empty() || cred.contains('\r') || cred.contains('\n') {
            let msg = if cred.trim().is_empty() {
                "未注入会话凭据（AUTO_STORE_SESSION_CRED）"
            } else {
                "会话凭据格式非法（禁止包含换行符）"
            };
            let code = if cred.trim().is_empty() {
                "missing_cred"
            } else {
                "invalid_cred"
            };
            let mut st = self.inner.lock().unwrap();
            st.session_ready = false;
            st.session_state = code.into();
            st.session_error_code = code.into();
            st.session_error_message = msg.into();
            st.service_base = base.clone();
            st.service_port = Some(port);
            st.status_message = msg.into();
            let mut out = err_response(0, code, msg);
            out.insert("state", Value::Str(code.into()));
            out.insert("base_url", Value::Str(base));
            out.insert("interface", Value::Str(String::new()));
            out.insert("schema_version", Value::Int(0));
            return out;
        }

        let resp = match send_http(port, "GET", "/api/health", None, None, self.config.timeout) {
            Ok(r) => r,
            Err(e) => {
                let msg = redact(&format!("无法连接安装服务：{e}"), &cred);
                let mut st = self.inner.lock().unwrap();
                st.session_ready = false;
                st.session_state = "service_unreachable".into();
                st.session_error_code = "service_unreachable".into();
                st.session_error_message = msg.clone();
                st.service_base = base.clone();
                st.service_port = Some(port);
                st.status_message = msg.clone();
                let mut out = err_response(0, "service_unreachable", &msg);
                out.insert("state", Value::Str("service_unreachable".into()));
                out.insert("base_url", Value::Str(base));
                out.insert("interface", Value::Str(String::new()));
                out.insert("schema_version", Value::Int(0));
                return out;
            }
        };

        let parsed = crate::json::parse(&resp.body);
        let (iface, schema, status_txt) = match &parsed {
            Ok(v) => (
                v.get_str("interface").unwrap_or("").to_string(),
                v.get_i64("schema_version").unwrap_or(0),
                v.get_str("status").unwrap_or("").to_string(),
            ),
            Err(_) => (String::new(), 0, String::new()),
        };

        if resp.status != 200 || iface != INTERFACE || schema != SCHEMA_VERSION || status_txt != "ok" {
            let msg = format!(
                "安装服务协议不匹配：HTTP {} interface={} schema={}",
                resp.status, iface, schema
            );
            let mut st = self.inner.lock().unwrap();
            st.session_ready = false;
            st.session_state = "protocol_mismatch".into();
            st.session_error_code = "protocol_mismatch".into();
            st.session_error_message = msg.clone();
            st.service_base = base.clone();
            st.service_port = Some(port);
            st.status_message = msg.clone();
            let mut out = err_response(resp.status, "protocol_mismatch", &msg);
            out.insert("state", Value::Str("protocol_mismatch".into()));
            out.insert("base_url", Value::Str(base));
            out.insert("interface", Value::Str(iface));
            out.insert("schema_version", Value::Int(schema));
            return out;
        }

        let mut st = self.inner.lock().unwrap();
        st.session_ready = true;
        st.session_state = "ready".into();
        st.session_error_code.clear();
        st.session_error_message.clear();
        st.service_base = base.clone();
        st.service_port = Some(port);
        st.status_message = format!("已连接 {INTERFACE}（{base}）");

        let mut out = Value::object();
        out.insert("ok", Value::Bool(true));
        out.insert("http_status", Value::Int(200));
        out.insert("state", Value::Str("ready".into()));
        out.insert("base_url", Value::Str(base));
        out.insert("interface", Value::Str(iface));
        out.insert("schema_version", Value::Int(schema));
        out.insert("code", Value::Str(String::new()));
        out.insert("message", Value::Str(String::new()));
        out
    }

    fn require_ready_port(&self) -> Result<(u16, String), Value> {
        let ready = {
            let st = self.inner.lock().unwrap();
            (st.session_ready, st.service_port, st.session_state.clone(), st.session_error_message.clone())
        };
        if ready.0 {
            if let Some(port) = ready.1 {
                return Ok((port, self.config.session_cred.clone()));
            }
        }
        let session = self.check_session();
        if session.get_bool("ok") == Some(true) {
            let st = self.inner.lock().unwrap();
            if let Some(port) = st.service_port {
                return Ok((port, self.config.session_cred.clone()));
            }
        }
        Err(session)
    }

    pub fn query_catalog(&self, query: &str, explicit_rev: Option<u64>) -> Value {
        let (port, cred) = match self.require_ready_port() {
            Ok(p) => p,
            Err(err) => {
                let mut st = self.inner.lock().unwrap();
                st.catalog_error = err.get_str("message").unwrap_or("服务不可用").to_string();
                return err;
            }
        };

        let rev = {
            let mut st = self.inner.lock().unwrap();
            let next_rev = explicit_rev.unwrap_or(st.latest_query_rev + 1);
            if next_rev >= st.latest_query_rev {
                st.latest_query_rev = next_rev;
                st.query = query.to_string();
            }
            next_rev
        };

        let encoded_iface = percent_encode_query(INTERFACE);
        let encoded_q = percent_encode_query(query);
        let target = format!("/api/catalog?interface_version={encoded_iface}&q={encoded_q}");
        let resp = match send_http(port, "GET", &target, Some(&cred), None, self.config.timeout) {
            Ok(r) => r,
            Err(e) => {
                let msg = redact(&format!("目录请求失败：{e}"), &cred);
                let mut st = self.inner.lock().unwrap();
                let stale = rev < st.latest_query_rev;
                if !stale {
                    st.catalog_error = msg.clone();
                    st.status_message = msg.clone();
                }
                let mut out = err_response(0, "read_failed", &msg);
                out.insert("rev", Value::Int(rev as i64));
                out.insert("stale", Value::Bool(stale));
                return out;
            }
        };

        if resp.status != 200 {
            let (code, msg) = parse_upstream_error(&resp.body, resp.status, &cred);
            let mut st = self.inner.lock().unwrap();
            let stale = rev < st.latest_query_rev;
            if !stale {
                st.catalog_error = format!("{code}: {msg}");
                st.status_message = format!("目录不可用（{code}）");
            }
            let mut out = err_response(resp.status, &code, &msg);
            out.insert("rev", Value::Int(rev as i64));
            out.insert("stale", Value::Bool(stale));
            return out;
        }

        let parsed = match crate::json::parse(&resp.body) {
            Ok(v) => v,
            Err(e) => {
                let msg = redact(&format!("目录响应解析失败：{e}"), &cred);
                let mut st = self.inner.lock().unwrap();
                let stale = rev < st.latest_query_rev;
                if !stale {
                    st.catalog_error = msg.clone();
                }
                let mut out = err_response(200, "invalid_schema", &msg);
                out.insert("rev", Value::Int(rev as i64));
                out.insert("stale", Value::Bool(stale));
                return out;
            }
        };

        let catalog_revision = parsed
            .get_str("catalog_revision")
            .unwrap_or("")
            .to_string();
        let top_provider = parsed.get_str("provider").unwrap_or("").to_string();
        let echoed_q = parsed.get_str("query").unwrap_or(query).to_string();
        let entries: Vec<CatalogEntryView> = parsed
            .get_array("entries")
            .map(|arr| arr.iter().map(parse_catalog_entry).collect())
            .unwrap_or_default();

        let stale = {
            let mut st = self.inner.lock().unwrap();
            if rev < st.latest_query_rev {
                true
            } else {
                // Catalog revision change invalidates any active confirmation and bumps plan_epoch.
                if !st.catalog_revision.is_empty()
                    && !catalog_revision.is_empty()
                    && st.catalog_revision != catalog_revision
                {
                    st.active_plan = None;
                    st.plan_epoch += 1;
                    st.status_message = "目录已变更，旧确认已失效，请重新预览".into();
                }
                st.applied_query_rev = rev;
                st.catalog_revision = catalog_revision.clone();
                st.catalog_top_provider = top_provider.clone();
                st.catalog_error.clear();
                st.entries = entries.clone();
                if !st.selected_id.is_empty()
                    && !st.entries.iter().any(|e| e.id == st.selected_id)
                {
                    st.selected_id.clear();
                    st.active_plan = None;
                    st.plan_epoch += 1;
                }
                false
            }
        };

        let mut out = Value::object();
        out.insert("ok", Value::Bool(true));
        out.insert("http_status", Value::Int(200));
        out.insert("rev", Value::Int(rev as i64));
        out.insert("stale", Value::Bool(stale));
        out.insert("catalog_revision", Value::Str(catalog_revision));
        out.insert("provider", Value::Str(top_provider));
        out.insert("query", Value::Str(echoed_q));
        out.insert(
            "entries",
            Value::Array(entries.iter().map(CatalogEntryView::to_value).collect()),
        );
        out
    }

    pub fn refresh_inventory(&self) -> Value {
        let (port, cred) = match self.require_ready_port() {
            Ok(p) => p,
            Err(err) => {
                let mut st = self.inner.lock().unwrap();
                st.inventory_error = err.get_str("message").unwrap_or("服务不可用").to_string();
                return err;
            }
        };
        let target = format!(
            "/api/inventory?interface_version={}",
            percent_encode_query(INTERFACE)
        );
        let resp = match send_http(port, "GET", &target, Some(&cred), None, self.config.timeout) {
            Ok(r) => r,
            Err(e) => {
                let msg = redact(&format!("已安装清单读取失败：{e}"), &cred);
                let mut st = self.inner.lock().unwrap();
                st.inventory_error = msg.clone();
                return err_response(0, "read_failed", &msg);
            }
        };
        if resp.status != 200 {
            let (code, msg) = parse_upstream_error(&resp.body, resp.status, &cred);
            let mut st = self.inner.lock().unwrap();
            st.inventory_error = format!("{code}: {msg}");
            return err_response(resp.status, &code, &msg);
        }
        let parsed = match crate::json::parse(&resp.body) {
            Ok(v) => v,
            Err(e) => {
                let msg = redact(&format!("盘点响应解析失败：{e}"), &cred);
                let mut st = self.inner.lock().unwrap();
                st.inventory_error = msg.clone();
                return err_response(200, "invalid_schema", &msg);
            }
        };
        let state_token = parsed.get_str("state_token").unwrap_or("").to_string();
        let Some(raw_entries) = parsed.get_array("entries") else {
            let msg = "已安装清单缺少 entries，无法核实安装状态";
            self.inner.lock().unwrap().inventory_error = msg.into();
            return err_response(200, "invalid_schema", msg);
        };
        let entries: Vec<_> = raw_entries.iter().map(parse_inventory_entry).collect();
        {
            let mut st = self.inner.lock().unwrap();
            st.inventory_state_token = state_token.clone();
            st.inventory = entries.clone();
            st.inventory_error.clear();
            // Re-reconcile any loaded tasks against the fresh inventory snapshot.
            let inv = st.inventory.clone();
            for task in &mut st.tasks {
                let (label, verified) = reconcile_task_for_op(
                    &task.op,
                    &task.state,
                    &task.target_provider,
                    &task.target_package_id,
                    &task.target_scope,
                    &task.target_version,
                    &task.install_path,
                    &inv,
                );
                task.reconciled_label = label;
                task.verified = verified;
            }
        }
        let mut out = Value::object();
        out.insert("ok", Value::Bool(true));
        out.insert("http_status", Value::Int(200));
        out.insert("state_token", Value::Str(state_token));
        out.insert(
            "entries",
            Value::Array(entries.iter().map(InventoryEntryView::to_value).collect()),
        );
        out
    }

    pub fn refresh_tasks(&self) -> Value {
        let (port, cred) = match self.require_ready_port() {
            Ok(p) => p,
            Err(err) => {
                let mut st = self.inner.lock().unwrap();
                st.tasks_error = err.get_str("message").unwrap_or("服务不可用").to_string();
                return err;
            }
        };
        let target = format!(
            "/api/tasks?interface_version={}",
            percent_encode_query(INTERFACE)
        );
        let resp = match send_http(port, "GET", &target, Some(&cred), None, self.config.timeout) {
            Ok(r) => r,
            Err(e) => {
                let msg = redact(&format!("任务列表读取失败：{e}"), &cred);
                let mut st = self.inner.lock().unwrap();
                st.tasks_error = msg.clone();
                return err_response(0, "read_failed", &msg);
            }
        };
        if resp.status != 200 {
            let (code, msg) = parse_upstream_error(&resp.body, resp.status, &cred);
            let mut st = self.inner.lock().unwrap();
            st.tasks_error = format!("{code}: {msg}");
            return err_response(resp.status, &code, &msg);
        }
        let parsed = match crate::json::parse(&resp.body) {
            Ok(v) => v,
            Err(e) => {
                let msg = redact(&format!("任务响应解析失败：{e}"), &cred);
                let mut st = self.inner.lock().unwrap();
                st.tasks_error = msg.clone();
                return err_response(200, "invalid_schema", &msg);
            }
        };
        // AutoMan appends tasks. Reverse first so the stable sort also places
        // later submissions first for equal or missing creation timestamps.
        // Updating progress on an older task must not move it above a new one.
        let mut raw_tasks: Vec<_> = parsed
            .get_array("tasks")
            .unwrap_or(&[])
            .iter()
            .rev()
            .collect();
        raw_tasks.sort_by_key(|task| std::cmp::Reverse(task.get_u64("created_at_ms")));
        let tasks = {
            let mut st = self.inner.lock().unwrap();
            let list: Vec<TaskView> = raw_tasks
                .into_iter()
                .map(|t| parse_task_view(t, &st.inventory))
                .collect();
            st.tasks = list.clone();
            st.tasks_error.clear();
            list
        };
        let mut out = Value::object();
        out.insert("ok", Value::Bool(true));
        out.insert("http_status", Value::Int(200));
        out.insert(
            "tasks",
            Value::Array(tasks.iter().map(TaskView::to_value).collect()),
        );
        out
    }

    pub fn get_task(&self, task_id: &str) -> Value {
        if task_id.trim().is_empty() {
            return err_response(400, "invalid_argument", "task_id 不能为空");
        }
        let (port, cred) = match self.require_ready_port() {
            Ok(p) => p,
            Err(err) => return err,
        };
        let target = format!(
            "/api/tasks/{}?interface_version={}",
            percent_encode_query(task_id),
            percent_encode_query(INTERFACE)
        );
        let resp = match send_http(port, "GET", &target, Some(&cred), None, self.config.timeout) {
            Ok(r) => r,
            Err(e) => {
                return err_response(0, "read_failed", &redact(&e, &cred));
            }
        };
        if resp.status != 200 {
            let (code, msg) = parse_upstream_error(&resp.body, resp.status, &cred);
            return err_response(resp.status, &code, &msg);
        }
        let parsed = match crate::json::parse(&resp.body) {
            Ok(v) => v,
            Err(e) => return err_response(200, "invalid_schema", &redact(&e, &cred)),
        };
        let inv = self.inner.lock().unwrap().inventory.clone();
        let task = parse_task_view(&parsed, &inv);
        let mut out = Value::object();
        out.insert("ok", Value::Bool(true));
        out.insert("http_status", Value::Int(200));
        out.insert("task", task.to_value());
        out
    }

    pub fn select_item(&self, id: &str) -> Value {
        let mut st = self.inner.lock().unwrap();
        if st.selected_id != id {
            st.selected_id = id.to_string();
            // Switching target strictly invalidates any prior or in-flight plan preview.
            st.active_plan = None;
            st.plan_epoch += 1;
            st.status_message = if id.is_empty() {
                "已返回发现列表".into()
            } else {
                format!("已打开详情（未提交）：{id}")
            };
        }
        self.build_view_locked(&st)
    }

    pub fn cancel_plan(&self) -> Value {
        let mut st = self.inner.lock().unwrap();
        st.active_plan = None;
        st.plan_epoch += 1;
        st.status_message = "已取消确认（未产生安装任务）".into();
        self.build_view_locked(&st)
    }

    fn plan_target_allowed(plan: &PlanView) -> bool {
        (plan.op == "install" || plan.op == "update" || plan.op == "uninstall")
            && plan.provider == "auto-pacs"
            && plan.scope == "user"
    }

    fn plan_status_message(plan: &PlanView, is_retry: bool) -> String {
        if !Self::plan_target_allowed(plan) {
            return format!(
                "仅允许 auto-pacs 用户级安装、更新或卸载（收到 op={} provider={} scope={}），已阻止提交",
                plan.op, plan.provider, plan.scope
            );
        }
        if plan.requires_elevation {
            return "该计划需要提权：禁止意外提权，已阻止提交".into();
        }
        if plan.expired {
            return "计划已过期，请重新预览".into();
        }
        if is_retry {
            format!("已生成重试预览 {}（须再次确认后才会提交）", plan.plan_id)
        } else if plan.op == "uninstall" {
            format!(
                "已生成卸载计划：{}（仅移除程序目录与启动器，保留所有用户数据；确认后提交）",
                plan.plan_id
            )
        } else if plan.op == "update" {
            format!("已生成更新计划：{}（确认后才会提交）", plan.plan_id)
        } else {
            format!("已生成安装计划：{}（确认后才会提交）", plan.plan_id)
        }
    }

    pub fn request_plan(&self, id: &str) -> Value {
        self.request_plan_for_op(id, "install")
    }

    pub fn request_plan_for_op(&self, id: &str, op: &str) -> Value {
        if id.trim().is_empty() {
            return err_response(400, "invalid_argument", "id 不能为空");
        }
        let op = match op.trim() {
            "update" => "update",
            "uninstall" => "uninstall",
            "install" => "install",
            other => {
                return err_response(
                    400,
                    "invalid_argument",
                    &format!("不支持的操作 `{other}`（仅支持 install、update 或 uninstall）"),
                )
            }
        };
        let (port, cred) = match self.require_ready_port() {
            Ok(p) => p,
            Err(err) => return err,
        };
        let epoch = {
            let mut st = self.inner.lock().unwrap();
            let managed_inv = st.inventory.iter().any(|inv| inv.is_store_app() && inv.package_id == id);
            if let Some(entry) = st.entries.iter().find(|e| e.id == id) {
                let allowed = match op {
                    "update" => entry.can_update,
                    "uninstall" => entry.can_uninstall || managed_inv,
                    _ => entry.can_install,
                };
                if !allowed {
                    return err_response(403, "unsupported_action", &entry.action_note);
                }
            } else if op == "uninstall" && !managed_inv {
                return err_response(
                    404,
                    "not_installed",
                    &format!("应用 {id} 尚未作为受管 AutoPacs 应用安装，无法卸载"),
                );
            }
            st.active_plan = None;
            st.plan_epoch += 1;
            st.upstream_plan_calls += 1;
            st.plan_epoch
        };
        let mut body = Value::object();
        body.insert("interface_version", Value::Str(INTERFACE.into()));
        body.insert("cred", Value::Str(cred.clone()));
        body.insert("id", Value::Str(id.to_string()));
        body.insert("op", Value::Str(op.into()));
        body.insert("scope", Value::Str("user".into()));
        let resp = match send_http(
            port,
            "POST",
            "/api/plan",
            None,
            Some(&body.to_json()),
            self.config.timeout,
        ) {
            Ok(r) => r,
            Err(e) => {
                let msg = redact(&format!("预览请求失败：{e}"), &cred);
                let mut st = self.inner.lock().unwrap();
                if st.plan_epoch == epoch {
                    st.status_message = msg.clone();
                }
                return err_response(0, "read_failed", &msg);
            }
        };
        if resp.status != 200 {
            let (code, msg) = parse_upstream_error(&resp.body, resp.status, &cred);
            let mut st = self.inner.lock().unwrap();
            if st.plan_epoch == epoch {
                st.status_message = format!("预览失败：{msg}");
            }
            return err_response(resp.status, &code, &msg);
        }
        let parsed = match crate::json::parse(&resp.body) {
            Ok(v) => v,
            Err(e) => return err_response(200, "invalid_schema", &redact(&e, &cred)),
        };
        let plan = parse_plan_view(&parsed, "", now_ms());
        let mut st = self.inner.lock().unwrap();
        if st.plan_epoch != epoch {
            return err_response(409, "plan_invalidated", "目标已切换或确认已取消，旧预览已丢弃");
        }
        if !st.catalog_revision.is_empty()
            && !plan.catalog_revision.is_empty()
            && plan.catalog_revision != st.catalog_revision
        {
            st.status_message = "目录已变更，旧确认已失效，请重新预览".into();
            return err_response(409, "state_changed", "目录修订已变更，请重新预览");
        }
        if !Self::plan_target_allowed(&plan) {
            let msg = Self::plan_status_message(&plan, false);
            st.status_message = msg.clone();
            return err_response(403, "unsupported_action", &msg);
        }
        st.status_message = Self::plan_status_message(&plan, false);
        st.selected_id = plan.id.clone();
        st.active_plan = Some(plan.clone());
        let mut out = Value::object();
        out.insert("ok", Value::Bool(true));
        out.insert("http_status", Value::Int(200));
        out.insert("plan", plan.to_value());
        out
    }

    pub fn submit_plan(&self, plan_id: &str, requested_key: Option<&str>) -> Value {
        if plan_id.trim().is_empty() {
            return err_response(400, "invalid_argument", "plan_id 不能为空");
        }
        let (port, cred) = match self.require_ready_port() {
            Ok(p) => p,
            Err(err) => return err,
        };
        let (key, plan) = {
            let mut st = self.inner.lock().unwrap();
            let Some(plan) = st.active_plan.clone() else {
                st.status_message = "没有有效的预览计划，请重新预览".into();
                return err_response(409, "plan_invalidated", "没有有效的预览计划，请重新预览");
            };
            if plan.plan_id != plan_id {
                st.status_message = "确认计划与当前目标不匹配，请重新预览".into();
                return err_response(409, "plan_invalidated", "确认计划与当前目标不匹配，请重新预览");
            }
            if !Self::plan_target_allowed(&plan) {
                let msg = Self::plan_status_message(&plan, false);
                st.active_plan = None;
                st.status_message = msg.clone();
                return err_response(403, "unsupported_action", &msg);
            }
            if !st.catalog_revision.is_empty()
                && !plan.catalog_revision.is_empty()
                && plan.catalog_revision != st.catalog_revision
            {
                st.active_plan = None;
                st.status_message = "目录已变更，旧确认已失效，请重新预览".into();
                return err_response(409, "state_changed", "目录修订已变更，旧确认已失效，请重新预览");
            }
            if plan.requires_elevation {
                st.status_message = "禁止接收意外提权，未提交安装".into();
                return err_response(403, "elevation_refused", "禁止接收意外提权，未提交安装");
            }
            let current = now_ms();
            if plan.expires_at_ms > 0 && current >= plan.expires_at_ms {
                if let Some(active) = st.active_plan.as_mut() {
                    active.expired = true;
                }
                st.status_message = "计划已过期，请重新预览".into();
                return err_response(409, "plan_expired", "计划已过期，请重新预览");
            }
            // Reuse stable idempotency key bound to this confirmation!
            let stable_key = match requested_key.filter(|k| !k.trim().is_empty()) {
                Some(k) => k.to_string(),
                None => plan.idempotency_key.clone(),
            };
            st.upstream_submit_calls += 1;
            (stable_key, plan)
        };

        let mut body = Value::object();
        body.insert("interface_version", Value::Str(INTERFACE.into()));
        body.insert("cred", Value::Str(cred.clone()));
        body.insert("plan_id", Value::Str(plan_id.to_string()));
        body.insert("idempotency_key", Value::Str(key.clone()));

        let resp = match send_http(
            port,
            "POST",
            "/api/submit",
            None,
            Some(&body.to_json()),
            self.config.timeout,
        ) {
            Ok(r) => r,
            Err(e) => {
                // Keep active_plan + idempotency_key so the user can safely check/retry without duplicate task.
                let msg = redact(&format!("提交回执中断，请核对任务列表或重试同一确认：{e}"), &cred);
                let mut st = self.inner.lock().unwrap();
                st.status_message = msg.clone();
                let mut out = err_response(0, "receipt_lost", &msg);
                out.insert("idempotency_key", Value::Str(key));
                return out;
            }
        };
        if resp.status != 200 {
            let (code, msg) = parse_upstream_error(&resp.body, resp.status, &cred);
            let mut st = self.inner.lock().unwrap();
            if code == "state_changed" || code == "plan_expired" {
                st.active_plan = None;
            }
            st.status_message = format!("提交被拒绝：{msg}");
            return err_response(resp.status, &code, &msg);
        }
        let parsed = match crate::json::parse(&resp.body) {
            Ok(v) => v,
            Err(e) => return err_response(200, "invalid_schema", &redact(&e, &cred)),
        };
        let task_id = parsed.get_str("task_id").unwrap_or("").to_string();
        if task_id.is_empty() {
            let msg = "提交回执缺少任务编号，请核对任务列表";
            self.inner.lock().unwrap().status_message = msg.into();
            return err_response(200, "invalid_schema", msg);
        }
        let receipt_status = parsed.get_str("status").unwrap_or("created").to_string();
        let task_state = parsed.get_str("state").unwrap_or("queued").to_string();
        {
            let mut st = self.inner.lock().unwrap();
            st.last_task_id = task_id.clone();
            st.active_plan = None;
            if plan.op == "uninstall" {
                let title = if plan.title.is_empty() { plan.id } else { plan.title };
                st.status_message = format!("正在卸载 {title}…");
                st.pending_uninstalls.push(PendingUninstall {
                    task_id: task_id.clone(),
                    package_id: plan.package_id,
                    title,
                    missed_checks: 0,
                });
            } else {
                st.status_message = format!("已受理任务 {task_id}（{receipt_status} · {task_state}）");
            }
        }
        let _ = self.refresh_inventory();
        let _ = self.refresh_tasks();

        let mut out = Value::object();
        out.insert("ok", Value::Bool(true));
        out.insert("http_status", Value::Int(200));
        out.insert("task_id", Value::Str(task_id));
        out.insert("status", Value::Str(receipt_status));
        out.insert("state", Value::Str(task_state));
        out.insert("idempotency_key", Value::Str(key));
        out
    }

    /// Calls `POST /api/retry` to produce a NEW preview plan ONLY. Never submits.
    pub fn retry_preview(&self, task_id: &str) -> Value {
        if task_id.trim().is_empty() {
            return err_response(400, "invalid_argument", "task_id 不能为空");
        }
        let (port, cred) = match self.require_ready_port() {
            Ok(p) => p,
            Err(err) => return err,
        };
        let epoch = {
            let mut st = self.inner.lock().unwrap();
            st.active_plan = None;
            st.plan_epoch += 1;
            st.upstream_retry_calls += 1;
            st.plan_epoch
        };
        let mut body = Value::object();
        body.insert("interface_version", Value::Str(INTERFACE.into()));
        body.insert("cred", Value::Str(cred.clone()));
        body.insert("task_id", Value::Str(task_id.to_string()));
        let resp = match send_http(
            port,
            "POST",
            "/api/retry",
            None,
            Some(&body.to_json()),
            self.config.timeout,
        ) {
            Ok(r) => r,
            Err(e) => {
                let msg = redact(&format!("重试预览失败：{e}"), &cred);
                let mut st = self.inner.lock().unwrap();
                if st.plan_epoch == epoch {
                    st.status_message = msg.clone();
                }
                return err_response(0, "read_failed", &msg);
            }
        };
        if resp.status != 200 {
            let (code, msg) = parse_upstream_error(&resp.body, resp.status, &cred);
            let mut st = self.inner.lock().unwrap();
            if st.plan_epoch == epoch {
                st.status_message = format!("无法重试：{msg}");
            }
            return err_response(resp.status, &code, &msg);
        }
        let parsed = match crate::json::parse(&resp.body) {
            Ok(v) => v,
            Err(e) => return err_response(200, "invalid_schema", &redact(&e, &cred)),
        };
        let plan = parse_plan_view(&parsed, task_id, now_ms());
        let mut st = self.inner.lock().unwrap();
        if st.plan_epoch != epoch {
            return err_response(409, "plan_invalidated", "目标已切换或确认已取消，旧重试预览已丢弃");
        }
        if !Self::plan_target_allowed(&plan) {
            let msg = Self::plan_status_message(&plan, true);
            st.status_message = msg.clone();
            return err_response(403, "unsupported_action", &msg);
        }
        st.selected_id = plan.id.clone();
        st.active_plan = Some(plan.clone());
        st.status_message = Self::plan_status_message(&plan, true);
        let mut out = Value::object();
        out.insert("ok", Value::Bool(true));
        out.insert("http_status", Value::Int(200));
        out.insert("plan", plan.to_value());
        out
    }

    /// App-store-like one-click install:
    /// 1. Rejects non-ready, unsupported, or already-installed items with 0 submits.
    /// 2. Calls `POST /api/plan` so AutoMan selects the package matching the current host OS/arch.
    /// 3. Auto-submits idempotently ONLY if every PLAN-001 safety guard passes
    ///    (target whitelist, no elevation, not expired). Otherwise leaves `active_plan`
    ///    populated so the UI opens the Plan Review warning with 0 submit calls.
    pub fn quick_install(&self, id: &str) -> Value {
        if id.trim().is_empty() {
            return err_response(400, "invalid_argument", "应用 ID 不能为空");
        }
        if let Err(err) = self.require_ready_port() {
            return err;
        }
        {
            let mut st = self.inner.lock().unwrap();
            if let Some(entry) = st.entries.iter().find(|e| e.id == id).cloned() {
                if !entry.can_install {
                    let msg = "当前条目不支持一键安装";
                    st.status_message = msg.into();
                    return err_response(400, "unsupported_action", msg);
                }
                let already = !entry.installed_version.is_empty()
                    || st.inventory.iter().any(|inv| {
                        inv.provider == entry.provider
                            && inv.package_id == entry.package_id
                            && inv.scope == entry.scope
                    });
                if already {
                    st.status_message = format!("{} 已安装", entry.title);
                    let mut out = Value::object();
                    out.insert("ok", Value::Bool(true));
                    out.insert("http_status", Value::Int(200));
                    out.insert("status", Value::Str("already_installed".into()));
                    return out;
                }
            }
        }

        let _ = self.select_item(id);
        let plan_res = self.request_plan(id);
        if plan_res.get_bool("ok") != Some(true) {
            return plan_res;
        }

        let (plan_id, blocked_msg) = {
            let st = self.inner.lock().unwrap();
            let current = now_ms();
            match st.active_plan.as_ref() {
                Some(plan) => {
                    let expired = plan.expired || (plan.expires_at_ms > 0 && current >= plan.expires_at_ms);
                    let ok = Self::plan_target_allowed(plan)
                        && !plan.requires_elevation
                        && !expired
                        && !plan.plan_id.is_empty();
                    if ok {
                        (plan.plan_id.clone(), None)
                    } else {
                        (String::new(), Some(st.status_message.clone()))
                    }
                }
                None => (String::new(), Some(st.status_message.clone())),
            }
        };

        if let Some(msg) = blocked_msg {
            return err_response(400, "confirmation_blocked", &msg);
        }

        let sub_res = self.submit_plan(&plan_id, None);
        if sub_res.get_bool("ok") == Some(true) {
            let platform = current_host_platform();
            let task_id = sub_res.get_str("task_id").unwrap_or("").to_string();
            let mut st = self.inner.lock().unwrap();
            let verified = !task_id.is_empty()
                && st
                    .tasks
                    .iter()
                    .any(|t| t.task_id == task_id && t.verified);
            if verified {
                st.status_message = format!("已自动匹配 {platform} 安装包并完成安装");
            } else {
                st.status_message = format!("已为 {platform} 自动匹配安装包并开始安装（任务 {task_id}）");
            }
        }
        sub_res
    }

    /// One-click update for a single managed AutoPacs application with a newer version.
    /// Runs in an isolated `versions/<ver>/` directory so running older versions stay safe.
    pub fn quick_update(&self, id: &str) -> Value {
        if id.trim().is_empty() {
            return err_response(400, "invalid_argument", "应用 ID 不能为空");
        }
        if let Err(err) = self.require_ready_port() {
            return err;
        }
        let (target_title, target_version) = {
            let mut st = self.inner.lock().unwrap();
            match st.entries.iter().find(|e| e.id == id).cloned() {
                Some(entry) if entry.can_update => (entry.title, entry.version),
                Some(_) => {
                    let msg = "当前应用没有可安装的新版本";
                    st.status_message = msg.into();
                    return err_response(400, "unsupported_action", msg);
                }
                None => {
                    let msg = format!("未在目录中找到应用 {id}");
                    st.status_message = msg.clone();
                    return err_response(404, "unknown_id", &msg);
                }
            }
        };

        let _ = self.select_item(id);
        let plan_res = self.request_plan_for_op(id, "update");
        if plan_res.get_bool("ok") != Some(true) {
            return plan_res;
        }

        let (plan_id, blocked_msg) = {
            let st = self.inner.lock().unwrap();
            let current = now_ms();
            match st.active_plan.as_ref() {
                Some(plan) => {
                    let expired =
                        plan.expired || (plan.expires_at_ms > 0 && current >= plan.expires_at_ms);
                    let ok = Self::plan_target_allowed(plan)
                        && !plan.requires_elevation
                        && !expired
                        && !plan.plan_id.is_empty();
                    if ok {
                        (plan.plan_id.clone(), None)
                    } else {
                        (String::new(), Some(st.status_message.clone()))
                    }
                }
                None => (String::new(), Some(st.status_message.clone())),
            }
        };
        if let Some(msg) = blocked_msg {
            return err_response(400, "confirmation_blocked", &msg);
        }

        let sub_res = self.submit_plan(&plan_id, None);
        if sub_res.get_bool("ok") == Some(true) {
            let q = self.inner.lock().unwrap().query.clone();
            let _ = self.query_catalog(&q, None);
            let _ = self.refresh_inventory();
            let _ = self.refresh_tasks();
            let task_id = sub_res.get_str("task_id").unwrap_or("").to_string();
            let mut st = self.inner.lock().unwrap();
            let verified = !task_id.is_empty()
                && st
                    .tasks
                    .iter()
                    .any(|t| t.task_id == task_id && t.verified);
            if verified {
                st.status_message = format!("已更新 {target_title} 至 v{target_version} · 重启打开新版");
            } else {
                st.status_message = format!("正在后台更新 {target_title}（不影响运行中的旧版）");
            }
        }
        sub_res
    }

    /// Sequentially trigger updates for every entry currently marked `can_update`.
    pub fn update_all(&self) -> Value {
        if let Err(err) = self.require_ready_port() {
            return err;
        }
        let ids: Vec<String> = {
            let st = self.inner.lock().unwrap();
            st.entries
                .iter()
                .filter(|e| e.can_update)
                .map(|e| e.id.clone())
                .collect()
        };
        if ids.is_empty() {
            let mut st = self.inner.lock().unwrap();
            st.status_message = "所有已安装应用均已是最新版本".into();
            let mut out = Value::object();
            out.insert("ok", Value::Bool(true));
            out.insert("http_status", Value::Int(200));
            out.insert("updated", Value::Int(0));
            out.insert("failed", Value::Int(0));
            return out;
        }
        let mut updated = 0i64;
        let mut failed = 0i64;
        let mut last_err = String::new();
        for id in ids {
            let res = self.quick_update(&id);
            if res.get_bool("ok") == Some(true) {
                updated += 1;
            } else {
                failed += 1;
                last_err = res.get_str("message").unwrap_or("更新失败").to_string();
            }
        }
        {
            let mut st = self.inner.lock().unwrap();
            st.status_message = if failed == 0 {
                format!("已提交 {updated} 项应用更新 · 重启对应应用即可使用新版")
            } else {
                format!("已提交 {updated} 项更新，{failed} 项失败：{last_err}")
            };
        }
        let mut out = Value::object();
        out.insert("ok", Value::Bool(failed == 0));
        out.insert("http_status", Value::Int(if failed == 0 { 200 } else { 400 }));
        out.insert("updated", Value::Int(updated));
        out.insert("failed", Value::Int(failed));
        out
    }

    /// Roll back a managed AutoPacs application to its recorded previous version via `POST /api/rollback`.
    pub fn rollback_app(&self, id: &str) -> Value {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return err_response(400, "invalid_argument", "应用 ID 不能为空");
        }
        let (port, cred) = match self.require_ready_port() {
            Ok(p) => p,
            Err(err) => return err,
        };
        let mut body = Value::object();
        body.insert("interface_version", Value::Str(INTERFACE.into()));
        body.insert("cred", Value::Str(cred.clone()));
        body.insert("id", Value::Str(trimmed.to_string()));
        let resp = match send_http(
            port,
            "POST",
            "/api/rollback",
            None,
            Some(&body.to_json()),
            self.config.timeout,
        ) {
            Ok(r) => r,
            Err(e) => {
                let msg = redact(&format!("回滚失败：{e}"), &cred);
                let mut st = self.inner.lock().unwrap();
                st.status_message = msg.clone();
                return err_response(0, "rollback_failed", &msg);
            }
        };
        if resp.status != 200 {
            let (code, msg) = parse_upstream_error(&resp.body, resp.status, &cred);
            let mut st = self.inner.lock().unwrap();
            st.status_message = format!("回滚失败：{msg}");
            return err_response(resp.status, &code, &msg);
        }
        let parsed = match crate::json::parse(&resp.body) {
            Ok(v) => v,
            Err(e) => return err_response(200, "invalid_schema", &redact(&e, &cred)),
        };
        let to_version = parsed.get_str("to_version").unwrap_or("").to_string();
        let from_version = parsed.get_str("from_version").unwrap_or("").to_string();
        let q = self.inner.lock().unwrap().query.clone();
        let _ = self.query_catalog(&q, None);
        let _ = self.refresh_inventory();
        let _ = self.refresh_tasks();
        {
            let mut st = self.inner.lock().unwrap();
            st.status_message = format!("已回滚 {trimmed} 至 v{to_version} · 重启打开该版本");
        }
        let mut out = Value::object();
        out.insert("ok", Value::Bool(true));
        out.insert("http_status", Value::Int(200));
        out.insert("id", Value::Str(trimmed.to_string()));
        out.insert("from_version", Value::Str(from_version));
        out.insert("to_version", Value::Str(to_version));
        out
    }

    /// Launch an installed managed AutoPacs application through `POST /api/launch`.
    pub fn launch_app(&self, id: &str) -> Value {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return err_response(400, "invalid_argument", "应用 ID 不能为空");
        }
        let (port, cred) = match self.require_ready_port() {
            Ok(p) => p,
            Err(err) => return err,
        };
        {
            let mut st = self.inner.lock().unwrap();
            let installed = st.inventory.iter().any(|inv| {
                inv.is_store_app() && inv.package_id == trimmed
            });
            if !installed {
                let msg = format!("应用 {trimmed} 尚未作为受管 AutoPacs 应用安装，无法打开");
                st.status_message = msg.clone();
                return err_response(404, "not_installed", &msg);
            }
        }
        let mut body = Value::object();
        body.insert("interface_version", Value::Str(INTERFACE.into()));
        body.insert("cred", Value::Str(cred.clone()));
        body.insert("id", Value::Str(trimmed.to_string()));
        let resp = match send_http(
            port,
            "POST",
            "/api/launch",
            None,
            Some(&body.to_json()),
            self.config.timeout,
        ) {
            Ok(r) => r,
            Err(e) => {
                let msg = redact(&format!("打开失败：{e}"), &cred);
                let mut st = self.inner.lock().unwrap();
                st.status_message = msg.clone();
                return err_response(0, "launch_failed", &msg);
            }
        };
        if resp.status != 200 {
            let (code, msg) = parse_upstream_error(&resp.body, resp.status, &cred);
            let mut st = self.inner.lock().unwrap();
            st.status_message = format!("打开失败：{msg}");
            return err_response(resp.status, &code, &msg);
        }
        let parsed = match crate::json::parse(&resp.body) {
            Ok(v) => v,
            Err(e) => return err_response(200, "invalid_schema", &redact(&e, &cred)),
        };
        let pid = parsed.get_i64("pid").unwrap_or(0);
        let entrypoint = parsed.get_str("entrypoint").unwrap_or("").to_string();
        {
            let mut st = self.inner.lock().unwrap();
            st.status_message = if pid > 0 {
                format!("已打开 {trimmed}（PID {pid}）")
            } else {
                format!("已打开 {trimmed}")
            };
        }
        let mut out = Value::object();
        out.insert("ok", Value::Bool(true));
        out.insert("http_status", Value::Int(200));
        out.insert("id", Value::Str(trimmed.to_string()));
        out.insert("pid", Value::Int(pid));
        out.insert("entrypoint", Value::Str(entrypoint));
        out
    }

    pub fn set_filter(&self, filter: &str) -> Value {
        let normalized = match filter.trim() {
            "updates" | "installable" | "installed" | "other" => filter.trim().to_string(),
            _ => "all".to_string(),
        };
        {
            let mut st = self.inner.lock().unwrap();
            st.active_filter = normalized;
        }
        self.view()
    }

    pub fn set_category(&self, category: &str) -> Value {
        let normalized = match category.trim() {
            "browser" | "editor" | "system" => category.trim().to_string(),
            _ => "all".to_string(),
        };
        {
            let mut st = self.inner.lock().unwrap();
            st.active_category = normalized;
        }
        self.view()
    }

    pub fn poll_status(&self) -> Value {
        if !self.inner.lock().unwrap().session_ready {
            return self.view();
        }
        let _ = self.refresh_inventory();
        let _ = self.refresh_tasks();
        let (query, active, notice) = {
            let mut st = self.inner.lock().unwrap();
            let active = st.tasks.iter().any(|t| {
                matches!(t.state.as_str(), "queued" | "preparing" | "running" | "reconciling")
            });
            let notice = st.take_uninstall_notice();
            if notice.is_some() && st.status_message.starts_with("正在卸载 ") {
                st.status_message = format!("已连接 {INTERFACE}（{}）", st.service_base);
            }
            (st.query.clone(), active, notice)
        };
        if !active || matches!(notice, Some((true, _))) {
            let _ = self.query_catalog(&query, None);
        }
        let mut view = self.view();
        if let Some((success, message)) = notice {
            view.insert("uninstall_notice", Value::Str(message));
            view.insert("uninstall_success", Value::Bool(success));
        }
        view
    }

    pub fn reload_all(&self) -> Value {
        let _ = self.check_session();
        let ready = self.inner.lock().unwrap().session_ready;
        if ready {
            let q = self.inner.lock().unwrap().query.clone();
            let _ = self.query_catalog(&q, None);
            let _ = self.refresh_inventory();
            let _ = self.refresh_tasks();
            let updates = self.inner.lock().unwrap().entries.iter().filter(|e| e.can_update).count();
            if updates > 0 {
                let mut st = self.inner.lock().unwrap();
                if st.catalog_error.is_empty() && st.inventory_error.is_empty() && st.tasks_error.is_empty() {
                    st.status_message = format!("检查完成：发现 {updates} 个应用可更新");
                }
            }
        }
        self.view()
    }

    pub fn view(&self) -> Value {
        let st = self.inner.lock().unwrap();
        self.build_view_locked(&st)
    }

    fn build_view_locked(&self, st: &InnerState) -> Value {
        let current = now_ms();
        let mut out = Value::object();
        out.insert("session_ready", Value::Bool(st.session_ready));
        out.insert("session_state", Value::Str(st.session_state.clone()));
        out.insert("session_error_code", Value::Str(st.session_error_code.clone()));
        out.insert(
            "session_error_message",
            Value::Str(st.session_error_message.clone()),
        );
        out.insert("service_base", Value::Str(st.service_base.clone()));
        out.insert("query", Value::Str(st.query.clone()));
        out.insert("query_rev", Value::Int(st.latest_query_rev as i64));
        out.insert("catalog_revision", Value::Str(st.catalog_revision.clone()));
        out.insert(
            "catalog_revision_short",
            Value::Str(short_catalog_revision(&st.catalog_revision)),
        );
        out.insert("catalog_error", Value::Str(st.catalog_error.clone()));
        out.insert("selected_id", Value::Str(st.selected_id.clone()));
        out.insert("last_task_id", Value::Str(st.last_task_id.clone()));
        // task_id is populated only by the current submission receipt.
        out.insert("task_id", Value::Str(String::new()));
        // Only the current action response carries a code and message.
        out.insert("code", Value::Str(String::new()));
        out.insert("message", Value::Str(String::new()));
        out.insert("uninstall_pending", Value::Bool(!st.pending_uninstalls.is_empty()));
        out.insert("uninstall_notice", Value::Str(String::new()));
        out.insert("uninstall_success", Value::Bool(false));
        out.insert("inventory_error", Value::Str(st.inventory_error.clone()));
        out.insert("tasks_error", Value::Str(st.tasks_error.clone()));
        out.insert("status_message", Value::Str(st.status_message.clone()));
        out.insert("host_platform", Value::Str(current_host_platform()));
        out.insert("upstream_plan_calls", Value::Int(st.upstream_plan_calls as i64));
        out.insert("upstream_submit_calls", Value::Int(st.upstream_submit_calls as i64));
        out.insert("upstream_retry_calls", Value::Int(st.upstream_retry_calls as i64));

        let all_entries: Vec<CatalogEntryView> = st
            .entries
            .iter()
            .map(|e| {
                let mut view = e.clone();
                let stem = icon_stem_for_app(&view.id);
                view.icon_light_url = icon_http_url(&st.bridge_base_url, "light", stem);
                view.icon_dark_url = icon_http_url(&st.bridge_base_url, "dark", stem);
                if !view.icon_dark_url.is_empty() {
                    view.icon_src = view.icon_dark_url.clone();
                }
                let inv_match = st.inventory.iter().find(|inv| {
                    inv.provider == view.provider
                        && inv.package_id == view.package_id
                        && inv.scope == view.scope
                });
                let latest_task = st.tasks.iter().find(|t| {
                    t.id == view.id
                        || (!view.package_id.is_empty()
                            && t.target_package_id == view.package_id
                            && t.target_provider == view.provider)
                });
                let latest_active = latest_task.filter(|t| {
                    matches!(
                        t.state.as_str(),
                        "queued" | "preparing" | "running" | "reconciling"
                    )
                });
                if let Some(inv) = inv_match {
                    if !inv.version.is_empty() {
                        view.installed_version = inv.version.clone();
                    }
                    if !inv.previous_version.is_empty() || view.previous_version.is_empty() {
                        view.previous_version = inv.previous_version.clone();
                    }
                    if view.ownership.is_empty() {
                        view.ownership = inv.ownership.clone();
                    }
                }
                if view.provider != "auto-pacs" || view.scope != "user"
                    || matches!(view.ownership.as_str(), "system" | "external")
                    || inv_match.is_some_and(|inv| !inv.is_store_app())
                {
                    view.can_install = false;
                    view.can_update = false;
                    view.can_uninstall = false;
                    view.install_state = "unavailable".into();
                } else if let Some(t) = latest_active {
                    view.install_state = if t.op == "update" {
                        "updating".into()
                    } else if t.op == "uninstall" {
                        "uninstalling".into()
                    } else {
                        "installing".into()
                    };
                    view.active_task_id = t.task_id.clone();
                } else if inv_match.is_some() || !view.installed_version.is_empty() {
                    let managed = inv_match
                        .map(|inv| inv.ownership == "managed")
                        .unwrap_or(view.ownership == "managed");
                    let has_update = managed
                        && view.provider == "auto-pacs"
                        && view.scope == "user"
                        && view.availability == "supported"
                        && view.actions.iter().any(|a| a == "update")
                        && !view.version.is_empty()
                        && !view.installed_version.is_empty()
                        && view.version != view.installed_version;
                    view.can_update = has_update;
                    view.can_uninstall = managed
                        && view.provider == "auto-pacs"
                        && view.scope == "user"
                        && (view.actions.iter().any(|a| a == "uninstall") || inv_match.is_some());
                    view.install_state = if has_update {
                        "update_available".into()
                    } else {
                        "installed".into()
                    };
                } else if let Some(t) = latest_task {
                    match t.state.as_str() {
                        "succeeded" if t.op == "uninstall" && t.verified => {
                            view.install_state = if view.can_install { "available" } else { "unavailable" }.into();
                        }
                        "succeeded" if t.verified => {
                            view.install_state = "installed".into();
                            view.active_task_id = t.task_id.clone();
                        }
                        "succeeded" => {
                            view.install_state = "verifying".into();
                            view.active_task_id = t.task_id.clone();
                        }
                        "failed" | "interrupted" => {
                            view.install_state = "failed".into();
                            if t.retryable {
                                view.active_task_id = t.task_id.clone();
                            }
                        }
                        _ => {}
                    }
                } else if view.can_install {
                    view.install_state = "available".into();
                } else {
                    view.install_state = "unavailable".into();
                }
                view
            })
            .collect();

        let active_filter = match st.active_filter.as_str() {
            "updates" | "installable" | "installed" | "other" => st.active_filter.as_str(),
            _ => "all",
        };
        let active_category = match st.active_category.as_str() {
            "browser" | "editor" | "system" => st.active_category.as_str(),
            _ => "all",
        };
        let count_all = all_entries.len();
        let count_updates = all_entries
            .iter()
            .filter(|e| matches!(e.install_state.as_str(), "update_available" | "updating"))
            .count();
        let count_installable = all_entries
            .iter()
            .filter(|e| {
                matches!(
                    e.install_state.as_str(),
                    "available" | "installing" | "verifying" | "failed"
                )
            })
            .count();
        let count_installed = all_entries
            .iter()
            .filter(|e| {
                matches!(
                    e.install_state.as_str(),
                    "installed" | "update_available" | "updating"
                )
            })
            .count();
        let count_other = all_entries
            .iter()
            .filter(|e| e.install_state == "unavailable")
            .count();
        let cat_count_browser = all_entries.iter().filter(|e| e.category == "browser").count();
        let cat_count_editor = all_entries.iter().filter(|e| e.category == "editor").count();
        let cat_count_system = all_entries.iter().filter(|e| e.category == "system").count();
        let visible_entries: Vec<Value> = all_entries
            .iter()
            .filter(|e| match active_filter {
                "updates" => matches!(e.install_state.as_str(), "update_available" | "updating"),
                "installable" => matches!(
                    e.install_state.as_str(),
                    "available" | "installing" | "verifying" | "failed"
                ),
                "installed" => matches!(
                    e.install_state.as_str(),
                    "installed" | "update_available" | "updating"
                ),
                "other" => e.install_state == "unavailable",
                _ => true,
            })
            .filter(|e| match active_category {
                "all" => true,
                cat => e.category == cat,
            })
            .map(CatalogEntryView::to_value)
            .collect();

        let active_tasks: Vec<&TaskView> = st
            .tasks
            .iter()
            .filter(|t| {
                matches!(
                    t.state.as_str(),
                    "queued" | "preparing" | "running" | "reconciling"
                )
            })
            .collect();
        let tasks_count = st.tasks.len() as i64;
        let active_tasks_count = active_tasks.len() as i64;
        // AutoMan also inventories third-party system packages. Keep its complete
        // snapshot for reconciliation, but only expose entries managed by this store.
        // This list is independent of search results and online catalog availability.
        let store_inventory: Vec<_> = st.inventory.iter()
            .filter(|inv| inv.is_store_app())
            .map(|inv| {
                let mut entry = inv.to_value();
                let stem = icon_stem_for_app(&inv.package_id);
                for theme in ["light", "dark"] {
                    entry.insert(
                        format!("icon_{theme}_url"),
                        Value::Str(icon_http_url(&st.bridge_base_url, theme, stem)),
                    );
                }
                entry
            })
            .collect();
        let installed_count = store_inventory.len() as i64;
        let updates_count = count_updates as i64;
        let tasks_count_label = if tasks_count > 0 {
            tasks_count.to_string()
        } else {
            String::new()
        };
        let installed_count_label = if installed_count > 0 {
            installed_count.to_string()
        } else {
            String::new()
        };
        let updates_count_label = if updates_count > 0 {
            updates_count.to_string()
        } else {
            String::new()
        };
        let active_task_summary = if active_tasks_count == 1 {
            let t = active_tasks[0];
            let base = if t.op == "update" {
                format!("正在更新 {}", t.id)
            } else if t.op == "uninstall" {
                format!("正在卸载 {}", t.id)
            } else {
                format!("正在安装 {}", t.id)
            };
            if t.progress_label.is_empty() {
                format!("{base}…")
            } else {
                format!("{base} · {}", t.progress_label)
            }
        } else if active_tasks_count > 1 {
            format!("正在执行 {active_tasks_count} 项任务…")
        } else {
            String::new()
        };

        // One compatible AutoPacs app per category, in catalog order within
        // each priority. Active filters on Discover do not affect these picks.
        let mut picks: Vec<_> = all_entries.iter().filter(|e| {
            e.provider == "auto-pacs" && e.scope == "user"
                && e.availability == "supported" && !e.package_id.is_empty()
                && !matches!(e.ownership.as_str(), "external" | "system")
                && e.install_state != "unavailable"
        }).collect();
        picks.sort_by_key(|e| !e.can_update);
        let mut categories = std::collections::HashSet::new();
        picks.retain(|e| categories.insert(e.category.as_str()));
        let featured = picks.first().copied();
        out.insert(
            "featured_entries",
            Value::Array(picks.into_iter().map(CatalogEntryView::to_value).collect()),
        );

        out.insert("active_filter", Value::Str(active_filter.to_string()));
        out.insert("active_category", Value::Str(active_category.to_string()));
        out.insert("cat_all_label", Value::Str(format!("全部品类 ({count_all})")));
        out.insert("cat_browser_label", Value::Str(format!("浏览器 ({cat_count_browser})")));
        out.insert("cat_editor_label", Value::Str(format!("编辑器 ({cat_count_editor})")));
        out.insert("cat_system_label", Value::Str(format!("系统工具 ({cat_count_system})")));
        out.insert(
            "entries",
            Value::Array(all_entries.iter().map(CatalogEntryView::to_value).collect()),
        );
        out.insert("visible_entries", Value::Array(visible_entries));
        out.insert("tasks_count", Value::Int(tasks_count));
        out.insert("active_tasks_count", Value::Int(active_tasks_count));
        out.insert("installed_count", Value::Int(installed_count));
        out.insert("updates_count", Value::Int(updates_count));
        out.insert("tasks_count_label", Value::Str(tasks_count_label));
        out.insert("installed_count_label", Value::Str(installed_count_label));
        out.insert("updates_count_label", Value::Str(updates_count_label));
        out.insert("active_task_summary", Value::Str(active_task_summary));
        out.insert("filter_all_label", Value::Str(format!("全部 ({count_all})")));
        out.insert(
            "filter_updates_label",
            Value::Str(format!("可更新 ({count_updates})")),
        );
        out.insert(
            "filter_installable_label",
            Value::Str(format!("官方可装 ({count_installable})")),
        );
        out.insert(
            "filter_installed_label",
            Value::Str(format!("已安装 ({count_installed})")),
        );
        out.insert(
            "filter_other_label",
            Value::Str(format!("其他来源 ({count_other})")),
        );
        out.insert("has_featured", Value::Bool(featured.is_some()));
        out.insert(
            "featured_id",
            Value::Str(featured.map(|e| e.id.clone()).unwrap_or_default()),
        );
        out.insert(
            "featured_title",
            Value::Str(featured.map(|e| e.title.clone()).unwrap_or_default()),
        );
        out.insert(
            "featured_title_zh",
            Value::Str(featured.map(|e| e.title_zh.clone()).unwrap_or_default()),
        );
        out.insert(
            "featured_summary",
            Value::Str(featured.map(|e| e.summary.clone()).unwrap_or_default()),
        );
        let brand = icon_stem_for_app("auto-store");
        out.insert(
            "brand_icon_light_url",
            Value::Str(icon_http_url(&st.bridge_base_url, "light", brand)),
        );
        out.insert(
            "brand_icon_dark_url",
            Value::Str(icon_http_url(&st.bridge_base_url, "dark", brand)),
        );
        out.insert(
            "featured_icon",
            Value::Str(
                featured
                    .map(|e| e.icon.clone())
                    .unwrap_or_else(|| "package".to_string()),
            ),
        );
        out.insert(
            "featured_icon_src",
            Value::Str(featured.map(|e| e.icon_src.clone()).unwrap_or_default()),
        );
        out.insert(
            "featured_icon_light_url",
            Value::Str(featured.map(|e| e.icon_light_url.clone()).unwrap_or_default()),
        );
        out.insert(
            "featured_icon_dark_url",
            Value::Str(featured.map(|e| e.icon_dark_url.clone()).unwrap_or_default()),
        );
        out.insert(
            "featured_category",
            Value::Str(featured.map(|e| e.category.clone()).unwrap_or_default()),
        );
        out.insert(
            "featured_release_notes",
            Value::Str(featured.map(|e| e.release_notes.clone()).unwrap_or_default()),
        );
        out.insert(
            "featured_version",
            Value::Str(featured.map(|e| e.version.clone()).unwrap_or_default()),
        );
        out.insert(
            "featured_provider",
            Value::Str(featured.map(|e| e.provider.clone()).unwrap_or_default()),
        );
        out.insert(
            "featured_can_install",
            Value::Bool(featured.map(|e| e.can_install).unwrap_or(false)),
        );
        out.insert(
            "featured_can_update",
            Value::Bool(featured.map(|e| e.can_update).unwrap_or(false)),
        );
        out.insert(
            "featured_installed_version",
            Value::Str(featured.map(|e| e.installed_version.clone()).unwrap_or_default()),
        );
        out.insert(
            "featured_previous_version",
            Value::Str(featured.map(|e| e.previous_version.clone()).unwrap_or_default()),
        );
        out.insert(
            "featured_install_state",
            Value::Str(featured.map(|e| e.install_state.clone()).unwrap_or_default()),
        );
        out.insert(
            "featured_active_task_id",
            Value::Str(featured.map(|e| e.active_task_id.clone()).unwrap_or_default()),
        );
        out.insert("inventory", Value::Array(store_inventory));
        out.insert(
            "tasks",
            Value::Array(st.tasks.iter().map(TaskView::to_value).collect()),
        );

        let selected = all_entries
            .iter()
            .find(|e| e.id == st.selected_id)
            .cloned();
        out.insert(
            "has_selected",
            Value::Bool(selected.is_some()),
        );
        out.insert(
            "selected_title",
            Value::Str(selected.as_ref().map(|e| e.title.clone()).unwrap_or_default()),
        );
        out.insert(
            "selected_title_zh",
            Value::Str(selected.as_ref().map(|e| e.title_zh.clone()).unwrap_or_default()),
        );
        out.insert(
            "selected_summary",
            Value::Str(selected.as_ref().map(|e| e.summary.clone()).unwrap_or_default()),
        );
        out.insert(
            "selected_icon",
            Value::Str(
                selected
                    .as_ref()
                    .map(|e| e.icon.clone())
                    .unwrap_or_else(|| "package".to_string()),
            ),
        );
        out.insert(
            "selected_icon_src",
            Value::Str(
                selected
                    .as_ref()
                    .map(|e| e.icon_src.clone())
                    .unwrap_or_default(),
            ),
        );
        out.insert(
            "selected_icon_light_url",
            Value::Str(
                selected
                    .as_ref()
                    .map(|e| e.icon_light_url.clone())
                    .unwrap_or_default(),
            ),
        );
        out.insert(
            "selected_icon_dark_url",
            Value::Str(
                selected
                    .as_ref()
                    .map(|e| e.icon_dark_url.clone())
                    .unwrap_or_default(),
            ),
        );
        out.insert(
            "selected_category",
            Value::Str(selected.as_ref().map(|e| e.category.clone()).unwrap_or_default()),
        );
        out.insert(
            "selected_release_notes",
            Value::Str(selected.as_ref().map(|e| e.release_notes.clone()).unwrap_or_default()),
        );
        out.insert(
            "selected_provider",
            Value::Str(selected.as_ref().map(|e| e.provider.clone()).unwrap_or_default()),
        );
        out.insert(
            "selected_package_id",
            Value::Str(selected.as_ref().map(|e| e.package_id.clone()).unwrap_or_default()),
        );
        out.insert(
            "selected_scope",
            Value::Str(selected.as_ref().map(|e| e.scope.clone()).unwrap_or_default()),
        );
        out.insert(
            "selected_version",
            Value::Str(selected.as_ref().map(|e| e.version.clone()).unwrap_or_default()),
        );
        out.insert(
            "selected_can_install",
            Value::Bool(selected.as_ref().map(|e| e.can_install).unwrap_or(false)),
        );
        out.insert(
            "selected_can_update",
            Value::Bool(selected.as_ref().map(|e| e.can_update).unwrap_or(false)),
        );
        out.insert(
            "selected_can_uninstall",
            Value::Bool(selected.as_ref().map(|e| e.can_uninstall).unwrap_or(false)),
        );
        out.insert(
            "selected_installed_version",
            Value::Str(
                selected
                    .as_ref()
                    .map(|e| e.installed_version.clone())
                    .unwrap_or_default(),
            ),
        );
        out.insert(
            "selected_previous_version",
            Value::Str(
                selected
                    .as_ref()
                    .map(|e| e.previous_version.clone())
                    .unwrap_or_default(),
            ),
        );
        out.insert(
            "selected_action_note",
            Value::Str(selected.as_ref().map(|e| e.action_note.clone()).unwrap_or_default()),
        );
        out.insert(
            "selected_install_state",
            Value::Str(selected.as_ref().map(|e| e.install_state.clone()).unwrap_or_default()),
        );
        out.insert(
            "selected_active_task_id",
            Value::Str(selected.as_ref().map(|e| e.active_task_id.clone()).unwrap_or_default()),
        );

        let plan = st.active_plan.clone().map(|mut p| {
            if p.expires_at_ms > 0 && current >= p.expires_at_ms {
                p.expired = true;
            }
            p
        });
        out.insert("has_plan", Value::Bool(plan.is_some()));
        out.insert("plan_id", Value::Str(plan.as_ref().map(|p| p.plan_id.clone()).unwrap_or_default()));
        out.insert("plan_op", Value::Str(plan.as_ref().map(|p| p.op.clone()).unwrap_or_default()));
        out.insert("plan_target_id", Value::Str(plan.as_ref().map(|p| p.id.clone()).unwrap_or_default()));
        out.insert("plan_title", Value::Str(plan.as_ref().map(|p| p.title.clone()).unwrap_or_default()));
        out.insert("plan_provider", Value::Str(plan.as_ref().map(|p| p.provider.clone()).unwrap_or_default()));
        out.insert("plan_source", Value::Str(plan.as_ref().map(|p| p.source.clone()).unwrap_or_default()));
        out.insert("plan_catalog_revision", Value::Str(plan.as_ref().map(|p| p.catalog_revision.clone()).unwrap_or_default()));
        out.insert("plan_version", Value::Str(plan.as_ref().map(|p| p.target_version.clone()).unwrap_or_default()));
        out.insert("plan_current_version", Value::Str(plan.as_ref().map(|p| p.current_version.clone()).unwrap_or_default()));
        out.insert("plan_install_path", Value::Str(plan.as_ref().map(|p| p.install_path.clone()).unwrap_or_default()));
        out.insert("plan_download_bytes", Value::Int(plan.as_ref().and_then(|p| p.estimated_download_bytes).unwrap_or(-1)));
        out.insert("plan_size_label", Value::Str(plan.as_ref().map(|p| p.download_size_label.clone()).unwrap_or_default()));
        out.insert("plan_requires_elevation", Value::Bool(plan.as_ref().map(|p| p.requires_elevation).unwrap_or(false)));
        out.insert("plan_expired", Value::Bool(plan.as_ref().map(|p| p.expired).unwrap_or(false)));
        out.insert(
            "plan_can_confirm",
            Value::Bool(
                plan.as_ref()
                    .map(|p| {
                        Self::plan_target_allowed(p)
                            && !p.requires_elevation
                            && !p.expired
                            && !p.plan_id.is_empty()
                    })
                    .unwrap_or(false),
            ),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn validates_loopback_urls_and_never_defaults() {
        assert!(validate_service_url("").is_err());
        assert!(validate_service_url("https://127.0.0.1:17861").is_err());
        assert!(validate_service_url("http://example.com:17861").is_err());
        assert!(validate_service_url("http://127.0.0.1:0").is_err());
        assert!(validate_service_url("http://127.0.0.1:17861/extra").is_err());
        assert_eq!(
            validate_service_url("http://127.0.0.1:17861"),
            Ok(("http://127.0.0.1:17861".into(), 17861))
        );
    }

    #[test]
    fn percent_encodes_utf8_and_plus_round_trip() {
        let raw = "中文 编辑器 C++";
        let enc = percent_encode_query(raw);
        assert!(enc.contains("%2B%2B"));
        assert!(enc.contains("%20"));
        assert!(!enc.contains('+'));
        assert_eq!(percent_decode_query(&enc).unwrap(), raw);
    }

    #[test]
    fn reconciles_succeeded_task_strictly_against_inventory() {
        let inv = vec![InventoryEntryView {
            provider: "auto-pacs".into(),
            package_id: "demo-a".into(),
            source: "fixture".into(),
            scope: "user".into(),
            version: "1.0.0".into(),
            previous_version: String::new(),
            ownership: "managed".into(),
            install_path: "/tmp/apps/demo-a".into(),
        }];
        assert_eq!(
            reconcile_task("succeeded", "auto-pacs", "demo-a", "user", "1.0.0", "/tmp/apps/demo-a", &inv),
            ("安装完成".into(), true)
        );
        // Version mismatch must NEVER show success.
        assert_eq!(
            reconcile_task("succeeded", "auto-pacs", "demo-a", "user", "2.0.0", "/tmp/apps/demo-a", &inv),
            ("待核实".into(), false)
        );
        // Missing inventory entry must NEVER show success.
        assert_eq!(
            reconcile_task("succeeded", "auto-pacs", "demo-b", "user", "1.0.0", "", &inv),
            ("待核实".into(), false)
        );
    }

    #[test]
    fn stale_catalog_response_does_not_overwrite_newer_query() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let cred = "ephemeral-secret-token-xyz";
        let cred_clone = cred.to_string();

        let handle = thread::spawn(move || {
            for idx in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = if idx == 0 {
                    r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string()
                } else if req.contains("first") {
                    assert!(req.contains(&format!("Authorization: Bearer {cred_clone}")));
                    assert!(!req.contains("cred="));
                    thread::sleep(Duration::from_millis(120));
                    r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"winget","query":"first","entries":[{"id":"old","title":"Old","mapping":{"provider":"auto-pacs","package_id":"old","scope":"user","version":"1.0"},"actions":["install"],"availability":"supported"}]}"#.to_string()
                } else {
                    assert!(req.contains(&format!("Authorization: Bearer {cred_clone}")));
                    assert!(!req.contains("cred="));
                    r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"winget","query":"second","entries":[{"id":"new","title":"New","mapping":{"provider":"auto-pacs","package_id":"new","scope":"user","version":"2.0"},"actions":["install"],"availability":"supported"}]}"#.to_string()
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: cred.into(),
            timeout: Duration::from_secs(5),
        });
        assert_eq!(client.check_session().get_bool("ok"), Some(true));

        let c1 = client.clone();
        let t1 = thread::spawn(move || c1.query_catalog("first", Some(1)));
        thread::sleep(Duration::from_millis(30));
        let r2 = client.query_catalog("second", Some(2));
        let r1 = t1.join().unwrap();

        assert_eq!(r2.get_bool("stale"), Some(false));
        assert_eq!(r1.get_bool("stale"), Some(true));
        let view = client.view();
        assert_eq!(view.get_str("query"), Some("second"));
        let entries = view.get_array("entries").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].get_str("id"), Some("new"));
        // Verify credential never leaks into view.
        assert!(!view.to_json().contains(cred));
        handle.join().unwrap();
    }

    #[test]
    fn blocks_elevation_and_expired_plans_with_zero_submits() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for idx in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let body = match idx {
                    0 => r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string(),
                    1 => format!(
                        r#"{{"plan_id":"p-elev","id":"a","title":"A","op":"install","target":{{"provider":"auto-pacs","package_id":"a","scope":"user","source":"s"}},"requires_elevation":true,"expires_at_ms":{}}}"#,
                        now_ms() + 60_000
                    ),
                    _ => format!(
                        r#"{{"plan_id":"p-exp","id":"a","title":"A","op":"install","target":{{"provider":"auto-pacs","package_id":"a","scope":"user","source":"s"}},"requires_elevation":false,"expires_at_ms":{}}}"#,
                        now_ms() - 1000
                    ),
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(5),
        });
        assert_eq!(client.check_session().get_bool("ok"), Some(true));
        let p1 = client.request_plan("a");
        assert_eq!(p1.get_bool("ok"), Some(true));
        let s1 = client.submit_plan("p-elev", None);
        assert_eq!(s1.get_str("code"), Some("elevation_refused"));

        let p2 = client.request_plan("a");
        assert_eq!(p2.get_bool("ok"), Some(true));
        let s2 = client.submit_plan("p-exp", None);
        assert_eq!(s2.get_str("code"), Some("plan_expired"));

        let view = client.view();
        assert_eq!(view.get_i64("upstream_submit_calls"), Some(0));
        handle.join().unwrap();
    }

    #[test]
    fn rejects_non_pacs_or_system_or_uninstall_plan_and_catalog_rev_drift() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for idx in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let body = match idx {
                    0 => r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string(),
                    1 => r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"rev-1","provider":"winget","query":"","entries":[{"id":"a","title":"A","mapping":{"provider":"auto-pacs","package_id":"a","scope":"user","version":"1.0"},"actions":["install"],"availability":"supported"}]}"#.to_string(),
                    2 => format!(
                        r#"{{"plan_id":"p-bad-prov","id":"a","title":"A","op":"install","target":{{"provider":"winget","package_id":"a","scope":"user","source":"s"}},"catalog_revision":"rev-1","requires_elevation":false,"expires_at_ms":{}}}"#,
                        now_ms() + 60_000
                    ),
                    3 => format!(
                        r#"{{"plan_id":"p-good","id":"a","title":"A","op":"install","target":{{"provider":"auto-pacs","package_id":"a","scope":"user","source":"s"}},"catalog_revision":"rev-1","requires_elevation":false,"expires_at_ms":{}}}"#,
                        now_ms() + 60_000
                    ),
                    _ => r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"rev-2","provider":"winget","query":"","entries":[{"id":"a","title":"A","mapping":{"provider":"auto-pacs","package_id":"a","scope":"user","version":"1.1"},"actions":["install"],"availability":"supported"}]}"#.to_string(),
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(5),
        });
        assert_eq!(client.check_session().get_bool("ok"), Some(true));
        let _ = client.query_catalog("", Some(1));
        let bad = client.request_plan("a");
        assert_eq!(bad.get_str("code"), Some("unsupported_action"));
        assert_eq!(client.view().get_bool("has_plan"), Some(false));

        let good = client.request_plan("a");
        assert_eq!(good.get_bool("ok"), Some(true));
        assert_eq!(client.view().get_bool("has_plan"), Some(true));

        // Catalog revision change invalidates active_plan and blocks submit.
        let _ = client.query_catalog("", Some(2));
        assert_eq!(client.view().get_bool("has_plan"), Some(false));
        let s = client.submit_plan("p-good", None);
        assert_eq!(s.get_str("code"), Some("plan_invalidated"));
        assert_eq!(client.view().get_i64("upstream_submit_calls"), Some(0));
        handle.join().unwrap();
    }

    #[test]
    fn discards_inflight_plan_when_cancelled_or_target_switched() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let body = if idx == 0 {
                    r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string()
                } else {
                    thread::sleep(Duration::from_millis(120));
                    format!(
                        r#"{{"plan_id":"p-late","id":"a","title":"A","op":"install","target":{{"provider":"auto-pacs","package_id":"a","scope":"user","source":"s"}},"requires_elevation":false,"expires_at_ms":{}}}"#,
                        now_ms() + 60_000
                    )
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(5),
        });
        assert_eq!(client.check_session().get_bool("ok"), Some(true));
        let c1 = client.clone();
        let t1 = thread::spawn(move || c1.request_plan("a"));
        thread::sleep(Duration::from_millis(30));
        let _ = client.cancel_plan();
        let late = t1.join().unwrap();
        assert_eq!(late.get_str("code"), Some("plan_invalidated"));
        assert_eq!(client.view().get_bool("has_plan"), Some(false));
        assert_eq!(client.view().get_i64("upstream_submit_calls"), Some(0));
        handle.join().unwrap();
    }

    #[test]
    fn rejects_credential_containing_crlf() {
        let client = StoreClient::new(Config {
            service_url: "http://127.0.0.1:17861".into(),
            session_cred: "tok\r\nX-Inject: 1".into(),
            timeout: Duration::from_secs(5),
        });
        let s = client.check_session();
        assert_eq!(s.get_bool("ok"), Some(false));
        assert_eq!(s.get_str("code"), Some("invalid_cred"));
    }

    #[test]
    fn quick_install_auto_plans_submits_and_marks_installed() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for idx in 0..6 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let body = match idx {
                    0 => r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string(),
                    1 => r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"winget","query":"","entries":[{"id":"auto-scape","title":"AutoScape","mapping":{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","version":"0.1.0"},"actions":["install"],"availability":"supported"}]}"#.to_string(),
                    2 => format!(
                        r#"{{"plan_id":"p-q1","id":"auto-scape","title":"AutoScape","op":"install","target":{{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","source":"stable"}},"catalog_revision":"r1","target_version":"0.1.0","requires_elevation":false,"expires_at_ms":{}}}"#,
                        now_ms() + 60_000
                    ),
                    3 => r#"{"schema_version":1,"interface":"auto.install/1","task_id":"task-q1","status":"created","state":"queued"}"#.to_string(),
                    4 => r#"{"schema_version":1,"interface":"auto.install/1","state_token":"st-2","entries":[{"provider":"auto-pacs","package_id":"auto-scape","source":"stable","scope":"user","version":"0.1.0","ownership":"managed","install_path":"/tmp/apps/auto-scape"}]}"#.to_string(),
                    _ => r#"{"schema_version":1,"interface":"auto.install/1","tasks":[{"task_id":"task-q1","plan_id":"p-q1","id":"auto-scape","op":"install","state":"succeeded","target":{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","source":"stable"},"after":{"version":"0.1.0","install_path":"/tmp/apps/auto-scape"},"failure":null,"recovered":false}]}"#.to_string(),
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(5),
        });
        assert_eq!(client.check_session().get_bool("ok"), Some(true));
        let _ = client.query_catalog("", Some(1));
        let res = client.quick_install("auto-scape");
        assert_eq!(res.get_bool("ok"), Some(true));
        assert_eq!(res.get_str("task_id"), Some("task-q1"));
        let view = client.view();
        assert_eq!(view.get_str("host_platform"), Some(current_host_platform().as_str()));
        assert_eq!(view.get_i64("upstream_plan_calls"), Some(1));
        assert_eq!(view.get_i64("upstream_submit_calls"), Some(1));
        assert_eq!(view.get_bool("has_plan"), Some(false));
        let entries = view.get_array("entries").unwrap();
        assert_eq!(entries[0].get_str("install_state"), Some("installed"));
        handle.join().unwrap();
    }

    #[test]
    fn quick_install_blocks_elevation_and_expired_with_zero_submits() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for idx in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let body = match idx {
                    0 => r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string(),
                    1 => r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"winget","query":"","entries":[{"id":"elev","title":"Elev","mapping":{"provider":"auto-pacs","package_id":"elev","scope":"user","version":"1.0"},"actions":["install"],"availability":"supported"},{"id":"exp","title":"Exp","mapping":{"provider":"auto-pacs","package_id":"exp","scope":"user","version":"1.0"},"actions":["install"],"availability":"supported"}]}"#.to_string(),
                    2 => format!(
                        r#"{{"plan_id":"p-elev","id":"elev","title":"Elev","op":"install","target":{{"provider":"auto-pacs","package_id":"elev","scope":"user","source":"s"}},"catalog_revision":"r1","requires_elevation":true,"expires_at_ms":{}}}"#,
                        now_ms() + 60_000
                    ),
                    _ => format!(
                        r#"{{"plan_id":"p-exp","id":"exp","title":"Exp","op":"install","target":{{"provider":"auto-pacs","package_id":"exp","scope":"user","source":"s"}},"catalog_revision":"r1","requires_elevation":false,"expires_at_ms":{}}}"#,
                        now_ms() - 1000
                    ),
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(5),
        });
        assert_eq!(client.check_session().get_bool("ok"), Some(true));
        let _ = client.query_catalog("", Some(1));

        let r1 = client.quick_install("elev");
        assert_eq!(r1.get_bool("ok"), Some(false));
        assert_eq!(r1.get_str("code"), Some("confirmation_blocked"));
        assert_eq!(client.view().get_bool("has_plan"), Some(true));

        let r2 = client.quick_install("exp");
        assert_eq!(r2.get_bool("ok"), Some(false));
        assert_eq!(r2.get_str("code"), Some("confirmation_blocked"));
        assert_eq!(client.view().get_bool("has_plan"), Some(true));
        assert_eq!(client.view().get_i64("upstream_submit_calls"), Some(0));
        handle.join().unwrap();
    }

    #[test]
    fn quick_install_blocks_non_pacs_with_zero_upstream_calls() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let body = if idx == 0 {
                    r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string()
                } else {
                    r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"winget","query":"","entries":[{"id":"cpp-tool","title":"C++","mapping":{"provider":"winget","package_id":"Vendor.Cpp","scope":"user","version":"1.0"},"actions":["install"],"availability":"supported"}]}"#.to_string()
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(5),
        });
        assert_eq!(client.check_session().get_bool("ok"), Some(true));
        let _ = client.query_catalog("", Some(1));

        let res = client.quick_install("cpp-tool");
        assert_eq!(res.get_bool("ok"), Some(false));
        assert_eq!(res.get_str("code"), Some("unsupported_action"));
        let view = client.view();
        assert_eq!(view.get_i64("upstream_plan_calls"), Some(0));
        assert_eq!(view.get_i64("upstream_submit_calls"), Some(0));
        handle.join().unwrap();
    }

    #[test]
    fn installed_page_counts_only_managed_user_apps_even_offline() {
        let client = StoreClient::new_with_base(
            Config::default(),
            "http://127.0.0.1:24680".into(),
        );
        let inventory = crate::json::parse(r#"[
            {"provider":"winget","scope":"system","ownership":"external","package_id":"auto-edit"},
            {"provider":"winget","scope":"user","ownership":"external","package_id":"auto-calc"},
            {"provider":"auto-pacs","scope":"user","ownership":"external","package_id":"external"},
            {"provider":"auto-pacs","scope":"system","ownership":"managed","package_id":"system"},
            {"provider":"auto-pacs","scope":"user","ownership":"managed","package_id":""},
            {"provider":"auto-pacs","scope":"user","ownership":"managed","package_id":"ash"},
            {"provider":"auto-pacs","scope":"user","ownership":"managed","package_id":"auto-edit"}
        ]"#).unwrap();
        {
            let mut st = client.inner.lock().unwrap();
            st.catalog_error = "offline".into();
            st.inventory = inventory.as_array().unwrap().iter().map(parse_inventory_entry).collect();
        }
        let view = client.set_filter("installed");
        let apps = view.get_array("inventory").unwrap();
        assert_eq!(view.get_i64("installed_count"), Some(2));
        assert_eq!(view.get_str("installed_count_label"), Some("2"));
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].get_str("package_id"), Some("ash"));
        assert_eq!(apps[1].get_str("package_id"), Some("auto-edit"));
        assert_eq!(apps[1].get_str("icon_dark_url"), Some("http://127.0.0.1:24680/api/store/icon/dark/auto-edit.png"));
        assert!(view.get_array("visible_entries").unwrap().is_empty());
        assert_eq!(client.inner.lock().unwrap().inventory.len(), 7);
    }

    #[test]
    fn featured_uses_one_supported_official_app_per_category_without_discover_filters() {
        let client = StoreClient::new(Config::default());
        let catalog = crate::json::parse(r#"[
            {"id":"tool","category":"tools","availability":"supported","mapping":{"provider":"winget","scope":"user"},"installed":{"ownership":"external","version":"1"}},
            {"id":"ext","category":"ext","availability":"supported","mapping":{"provider":"auto-pacs","scope":"user"},"installed":{"ownership":"external","version":"1"}},
            {"id":"auto-edit","category":"editor","availability":"supported","mapping":{"provider":"auto-pacs","scope":"user"},"actions":["install"]},
            {"id":"auto-jade","category":"editor","availability":"supported","mapping":{"provider":"auto-pacs","scope":"user","version":"2"},"installed":{"version":"1","ownership":"managed"},"actions":["update"]},
            {"id":"auto-calc","category":"utilities","availability":"supported","mapping":{"provider":"auto-pacs","scope":"user"},"actions":["install"]}
        ]"#).unwrap();
        client.inner.lock().unwrap().entries = catalog.as_array().unwrap().iter().map(parse_catalog_entry).collect();
        let _ = client.set_category("browser");
        let view = client.set_filter("installed");
        assert!(view.get_array("visible_entries").unwrap().is_empty());
        assert_eq!(view.get_str("filter_installed_label"), Some("已安装 (1)"));
        let picks = view.get_array("featured_entries").unwrap();
        assert_eq!(picks.len(), 2);
        assert_eq!(picks[0].get_str("id"), Some("auto-jade"));
        assert_eq!(picks[1].get_str("id"), Some("auto-calc"));
    }

    #[test]
    fn filter_and_counts_and_featured_spotlight_work() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for idx in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let body = match idx {
                    0 => r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string(),
                    1 => r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"winget","query":"","entries":[{"id":"cpp","title":"C++","summary":"Tool","mapping":{"provider":"winget","package_id":"Vendor.Cpp","scope":"user","version":"0.2"},"actions":["install"],"availability":"supported"},{"id":"auto-scape","title":"AutoScape","summary":"Browser","mapping":{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","version":"0.1.0"},"actions":["install"],"availability":"supported"},{"id":"auto-edit","title":"AutoEdit","summary":"Editor","mapping":{"provider":"auto-pacs","package_id":"auto-edit","scope":"user","version":"0.5.1"},"actions":["install"],"availability":"supported"}]}"#.to_string(),
                    2 => r#"{"schema_version":1,"interface":"auto.install/1","state_token":"st-1","entries":[{"provider":"auto-pacs","package_id":"auto-scape","source":"stable","scope":"user","version":"0.1.0","ownership":"managed","install_path":"/tmp/auto-scape"}]}"#.to_string(),
                    _ => r#"{"schema_version":1,"interface":"auto.install/1","tasks":[]}"#.to_string(),
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(5),
        });
        let v = client.reload_all();
        assert_eq!(v.get_str("featured_id"), Some("auto-scape"));
        assert_eq!(v.get_str("filter_all_label"), Some("全部 (3)"));
        assert_eq!(v.get_str("filter_installable_label"), Some("官方可装 (1)"));
        assert_eq!(v.get_str("filter_installed_label"), Some("已安装 (1)"));
        assert_eq!(v.get_str("filter_other_label"), Some("其他来源 (1)"));
        assert_eq!(v.get_str("installed_count_label"), Some("1"));
        assert_eq!(v.get_array("entries").unwrap().len(), 3);
        assert_eq!(v.get_array("visible_entries").unwrap().len(), 3);

        let v_inst = client.set_filter("installable");
        assert_eq!(v_inst.get_array("visible_entries").unwrap().len(), 1);
        assert_eq!(v_inst.get_array("visible_entries").unwrap()[0].get_str("id"), Some("auto-edit"));
        assert_eq!(v_inst.get_array("entries").unwrap().len(), 3);

        let v_done = client.set_filter("installed");
        assert_eq!(v_done.get_array("visible_entries").unwrap()[0].get_str("id"), Some("auto-scape"));

        let v_other = client.set_filter("other");
        assert_eq!(v_other.get_array("visible_entries").unwrap()[0].get_str("id"), Some("cpp"));
        handle.join().unwrap();
    }

    #[test]
    fn newest_submission_heads_both_task_lists_and_drives_card_state() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).unwrap();
            let body = r#"{"tasks":[
                {"task_id":"legacy-a","id":"demo","state":"failed"},
                {"task_id":"legacy-b","id":"demo","state":"failed"},
                {"task_id":"same-ms","id":"demo","state":"failed","created_at_ms":5000000000},
                {"task_id":"new","id":"demo","op":"uninstall","state":"running","created_at_ms":5000000000},
                {"task_id":"old","id":"demo","state":"failed","created_at_ms":4000000000,"updated_at_ms":6000000000}
            ]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ).unwrap();
        });
        let client = StoreClient::new(Config::default());
        {
            let mut st = client.inner.lock().unwrap();
            st.session_ready = true;
            st.service_port = Some(port);
            let item = crate::json::parse(
                r#"{"id":"demo","availability":"supported","mapping":{"provider":"auto-pacs","package_id":"demo","scope":"user"}}"#,
            ).unwrap();
            st.entries.push(parse_catalog_entry(&item));
        }
        let response = client.refresh_tasks();
        handle.join().unwrap();
        let view = client.view();
        assert_eq!(response.get_array("tasks"), view.get_array("tasks"));
        let ids: Vec<_> = view.get_array("tasks").unwrap().iter()
            .map(|task| task.get_str("task_id").unwrap())
            .collect();
        assert_eq!(ids, ["new", "same-ms", "old", "legacy-b", "legacy-a"]);
        let card = &view.get_array("entries").unwrap()[0];
        assert_eq!(card.get_str("active_task_id"), Some("new"));
        assert_eq!(card.get_str("install_state"), Some("uninstalling"));
    }

    #[test]
    fn poll_status_tracks_inflight_task_to_installed() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for idx in 0..8 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let body = match idx {
                    0 => r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string(),
                    1 => r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"winget","query":"","entries":[{"id":"auto-edit","title":"AutoEdit","summary":"Editor","mapping":{"provider":"auto-pacs","package_id":"auto-edit","scope":"user","version":"0.5.1"},"actions":["install"],"availability":"supported"}]}"#.to_string(),
                    2 => r#"{"schema_version":1,"interface":"auto.install/1","state_token":"st-1","entries":[]}"#.to_string(),
                    3 => r#"{"schema_version":1,"interface":"auto.install/1","tasks":[]}"#.to_string(),
                    4 => r#"{"schema_version":1,"interface":"auto.install/1","state_token":"st-2","entries":[]}"#.to_string(),
                    5 => r#"{"schema_version":1,"interface":"auto.install/1","tasks":[{"task_id":"t-1","plan_id":"p-1","id":"auto-edit","op":"install","state":"running","target":{"provider":"auto-pacs","package_id":"auto-edit","scope":"user","source":"stable"},"after":null,"failure":null,"recovered":false}]}"#.to_string(),
                    6 => r#"{"schema_version":1,"interface":"auto.install/1","state_token":"st-3","entries":[{"provider":"auto-pacs","package_id":"auto-edit","source":"stable","scope":"user","version":"0.5.1","ownership":"managed","install_path":"/tmp/auto-edit"}]}"#.to_string(),
                    _ => r#"{"schema_version":1,"interface":"auto.install/1","tasks":[{"task_id":"t-1","plan_id":"p-1","id":"auto-edit","op":"install","state":"succeeded","target":{"provider":"auto-pacs","package_id":"auto-edit","scope":"user","source":"stable"},"after":{"version":"0.5.1","install_path":"/tmp/auto-edit"},"failure":null,"recovered":false}]}"#.to_string(),
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(5),
        });
        let v0 = client.reload_all();
        assert_eq!(v0.get_i64("active_tasks_count"), Some(0));

        let v1 = client.poll_status();
        assert_eq!(v1.get_i64("active_tasks_count"), Some(1));
        assert_eq!(v1.get_str("active_task_summary"), Some("正在安装 auto-edit…"));
        assert_eq!(v1.get_array("entries").unwrap()[0].get_str("install_state"), Some("installing"));

        let v2 = client.poll_status();
        assert_eq!(v2.get_i64("active_tasks_count"), Some(0));
        assert_eq!(v2.get_str("active_task_summary"), Some(""));
        assert_eq!(v2.get_array("entries").unwrap()[0].get_str("install_state"), Some("installed"));
        handle.join().unwrap();
    }

    #[test]
    fn selected_summary_and_install_state_sync_on_select() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for idx in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let body = match idx {
                    0 => r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string(),
                    1 => r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"winget","query":"","entries":[{"id":"auto-scape","title":"AutoScape","summary":"Fast Auto browser","mapping":{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","version":"0.1.0"},"actions":["install"],"availability":"supported"}]}"#.to_string(),
                    2 => r#"{"schema_version":1,"interface":"auto.install/1","state_token":"st-1","entries":[{"provider":"auto-pacs","package_id":"auto-scape","source":"stable","scope":"user","version":"0.1.0","ownership":"managed","install_path":"/tmp/auto-scape"}]}"#.to_string(),
                    _ => r#"{"schema_version":1,"interface":"auto.install/1","tasks":[]}"#.to_string(),
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(5),
        });
        let _ = client.reload_all();
        let v = client.select_item("auto-scape");
        assert_eq!(v.get_str("selected_summary"), Some("Fast Auto browser"));
        assert_eq!(v.get_str("selected_install_state"), Some("installed"));
        assert_eq!(v.get_str("selected_active_task_id"), Some(""));
        handle.join().unwrap();
    }

    #[test]
    fn launch_app_succeeds_for_managed_pacs_entry() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for idx in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let body = match idx {
                    0 => r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string(),
                    1 => r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"nix","query":"","entries":[]}"#.to_string(),
                    2 => r#"{"schema_version":1,"interface":"auto.install/1","state_token":"st-1","entries":[{"provider":"auto-pacs","package_id":"linux-demo","source":"stable","scope":"user","version":"0.1.0","ownership":"managed","install_path":"/tmp/linux-demo"}]}"#.to_string(),
                    3 => r#"{"schema_version":1,"interface":"auto.install/1","tasks":[]}"#.to_string(),
                    _ => r#"{"schema_version":1,"interface":"auto.install/1","id":"linux-demo","package_id":"linux-demo","provider":"auto-pacs","version":"0.1.0","install_path":"/tmp/linux-demo","entrypoint":"linux-demo","pid":4242}"#.to_string(),
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(5),
        });
        let _ = client.reload_all();
        let res = client.launch_app("linux-demo");
        assert_eq!(res.get_bool("ok"), Some(true));
        assert_eq!(res.get_i64("pid"), Some(4242));
        assert_eq!(
            client.view().get_str("status_message"),
            Some("已打开 linux-demo（PID 4242）")
        );
        handle.join().unwrap();
    }

    #[test]
    fn launch_app_blocks_uninstalled_with_zero_upstream_calls() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for idx in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let body = match idx {
                    0 => r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string(),
                    1 => r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"nix","query":"","entries":[]}"#.to_string(),
                    2 => r#"{"schema_version":1,"interface":"auto.install/1","state_token":"st-1","entries":[]}"#.to_string(),
                    _ => r#"{"schema_version":1,"interface":"auto.install/1","tasks":[]}"#.to_string(),
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(5),
        });
        let _ = client.reload_all();
        let res = client.launch_app("missing-app");
        assert_eq!(res.get_bool("ok"), Some(false));
        assert_eq!(res.get_str("code"), Some("not_installed"));
        handle.join().unwrap();
    }

    #[test]
    fn parse_catalog_entry_propagates_metadata_and_defaults_icon() {
        let rich = crate::json::parse(
            r#"{"id":"auto-explorer","title":"AutoExplorer","title_zh":"文件管理器","summary":"Dual-pane file manager","icon":"folder","category":"system","item_kind":"application","availability":"supported","mapping":{"provider":"auto-pacs","package_id":"auto-explorer","scope":"user","version":"0.1.0"},"actions":["install"]}"#,
        )
        .unwrap();
        let entry = parse_catalog_entry(&rich);
        assert_eq!(entry.title_zh, "文件管理器");
        assert_eq!(entry.icon, "folder");
        assert_eq!(entry.category, "system");

        let minimal = crate::json::parse(
            r#"{"id":"legacy-app","title":"Legacy","summary":"No icon","item_kind":"application","availability":"supported","mapping":{"provider":"auto-pacs","package_id":"legacy-app","scope":"user","version":"1.0.0"},"actions":["install"]}"#,
        )
        .unwrap();
        let fallback = parse_catalog_entry(&minimal);
        assert_eq!(fallback.title_zh, "");
        assert_eq!(fallback.icon, "package");
        assert_eq!(fallback.category, "");
    }

    #[test]
    fn update_detection_quick_update_and_rollback_work() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let responses = [
                // reload_all: health, catalog, inventory, tasks
                r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"nix","query":"","entries":[{"id":"auto-scape","title":"AutoScape","summary":"Browser","mapping":{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","version":"1.1.0"},"installed":{"version":"1.0.0","ownership":"managed"},"actions":["update"],"availability":"supported"}]}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","state_token":"st-1","entries":[{"provider":"auto-pacs","package_id":"auto-scape","source":"stable","scope":"user","version":"1.0.0","ownership":"managed","install_path":"/tmp/auto-scape"}]}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","tasks":[]}"#.to_string(),
                // quick_update: plan(update), submit, refresh inv, refresh tasks, query catalog, refresh inv, refresh tasks
                format!(
                    r#"{{"plan_id":"p-upd","id":"auto-scape","title":"AutoScape","op":"update","target":{{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","source":"stable"}},"catalog_revision":"r1","current_version":"1.0.0","target_version":"1.1.0","requires_elevation":false,"expires_at_ms":{}}}"#,
                    now_ms() + 60_000
                ),
                r#"{"schema_version":1,"interface":"auto.install/1","task_id":"task-u1","status":"created","state":"queued"}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","state_token":"st-2","entries":[{"provider":"auto-pacs","package_id":"auto-scape","source":"stable","scope":"user","version":"1.1.0","previous_version":"1.0.0","ownership":"managed","install_path":"/tmp/auto-scape"}]}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","tasks":[{"task_id":"task-u1","plan_id":"p-upd","id":"auto-scape","op":"update","state":"succeeded","target":{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","source":"stable"},"after":{"version":"1.1.0","install_path":"/tmp/auto-scape"},"failure":null,"recovered":false}]}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"nix","query":"","entries":[{"id":"auto-scape","title":"AutoScape","summary":"Browser","mapping":{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","version":"1.1.0"},"installed":{"version":"1.1.0","previous_version":"1.0.0","ownership":"managed"},"actions":[],"availability":"supported"}]}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","state_token":"st-2","entries":[{"provider":"auto-pacs","package_id":"auto-scape","source":"stable","scope":"user","version":"1.1.0","previous_version":"1.0.0","ownership":"managed","install_path":"/tmp/auto-scape"}]}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","tasks":[{"task_id":"task-u1","plan_id":"p-upd","id":"auto-scape","op":"update","state":"succeeded","target":{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","source":"stable"},"after":{"version":"1.1.0","install_path":"/tmp/auto-scape"},"failure":null,"recovered":false}]}"#.to_string(),
                // rollback_app: POST /api/rollback, catalog, inv, tasks
                r#"{"schema_version":1,"interface":"auto.install/1","id":"auto-scape","package_id":"auto-scape","provider":"auto-pacs","from_version":"1.1.0","to_version":"1.0.0","install_path":"/tmp/auto-scape","entrypoint":"auto-scape"}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"nix","query":"","entries":[{"id":"auto-scape","title":"AutoScape","summary":"Browser","mapping":{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","version":"1.1.0"},"installed":{"version":"1.0.0","previous_version":"1.1.0","ownership":"managed"},"actions":["update"],"availability":"supported"}]}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","state_token":"st-3","entries":[{"provider":"auto-pacs","package_id":"auto-scape","source":"stable","scope":"user","version":"1.0.0","previous_version":"1.1.0","ownership":"managed","install_path":"/tmp/auto-scape"}]}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","tasks":[]}"#.to_string(),
            ];
            for body in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(5),
        });
        let v0 = client.reload_all();
        assert_eq!(v0.get_i64("updates_count"), Some(1));
        assert_eq!(v0.get_str("filter_updates_label"), Some("可更新 (1)"));
        assert_eq!(v0.get_str("status_message"), Some("检查完成：发现 1 个应用可更新"));
        let entry = &v0.get_array("entries").unwrap()[0];
        assert_eq!(entry.get_bool("can_update"), Some(true));
        assert_eq!(entry.get_str("install_state"), Some("update_available"));

        let vu = client.set_filter("updates");
        assert_eq!(vu.get_array("visible_entries").unwrap().len(), 1);

        let upd = client.quick_update("auto-scape");
        assert_eq!(upd.get_bool("ok"), Some(true));
        let v1 = client.view();
        assert_eq!(v1.get_i64("updates_count"), Some(0));
        assert_eq!(
            v1.get_str("status_message"),
            Some("已更新 AutoScape 至 v1.1.0 · 重启打开新版")
        );
        let entry1 = &v1.get_array("entries").unwrap()[0];
        assert_eq!(entry1.get_str("install_state"), Some("installed"));
        assert_eq!(entry1.get_str("previous_version"), Some("1.0.0"));

        let rb = client.rollback_app("auto-scape");
        assert_eq!(rb.get_bool("ok"), Some(true));
        assert_eq!(rb.get_str("to_version"), Some("1.0.0"));
        let v2 = client.view();
        assert_eq!(v2.get_i64("updates_count"), Some(1));
        assert_eq!(
            v2.get_str("status_message"),
            Some("已回滚 auto-scape 至 v1.0.0 · 重启打开该版本")
        );
        handle.join().unwrap();
    }

    #[test]
    fn task_progress_formats_bytes_percent_and_stage_label() {
        let raw = crate::json::parse(
            r#"{"task_id":"t-dl","plan_id":"p-1","id":"demo","op":"install","state":"running","target":{"provider":"auto-pacs","package_id":"demo","scope":"user","source":"stable"},"progress":{"stage":"downloading","downloaded_bytes":524288,"total_bytes":1048576,"percent":50}}"#,
        )
        .unwrap();
        let tv = parse_task_view(&raw, &[]);
        assert_eq!(tv.progress_stage, "downloading");
        assert_eq!(tv.progress_percent, 50);
        assert_eq!(tv.progress_label, "下载中 50% (512.0 KiB / 1.0 MiB)");
        assert_eq!(format_task_progress("verifying", 0, 0, Some(92)), "校验签名与摘要…");
        assert_eq!(format_task_progress("extracting", 0, 0, Some(95)), "解压中…");
        assert_eq!(format_task_progress("activating", 0, 0, Some(98)), "正在激活…");
        assert_eq!(format_task_progress("checking_index", 0, 0, None), "检查索引…");
    }

    #[test]
    fn uninstall_notice_never_replays_history_or_reports_failure_as_success() {
        let target = r#""target":{"provider":"auto-pacs","package_id":"demo","scope":"user"}"#;
        let task = |id: &str, state: &str| {
            let data = format!(
                r#"{{"task_id":"{id}","op":"uninstall","state":"{state}",{target}}}"#
            );
            parse_task_view(&crate::json::parse(&data).unwrap(), &[])
        };
        let mut st = InnerState::default();
        st.tasks.push(task("previous", "succeeded"));
        assert!(st.take_uninstall_notice().is_none());
        st.pending_uninstalls.push(PendingUninstall {
            task_id: "current".into(),
            package_id: "demo".into(),
            title: "Demo".into(),
            missed_checks: 0,
        });
        assert!(st.take_uninstall_notice().is_none());
        st.tasks.push(task("current", "running"));
        assert!(st.take_uninstall_notice().is_none());
        st.tasks[1] = task("current", "failed");
        assert!(!st.take_uninstall_notice().unwrap().0);
        assert!(st.take_uninstall_notice().is_none());
    }

    #[test]
    fn uninstall_notice_requires_fresh_inventory_and_tasks_and_is_consumed_once() {
        let raw = crate::json::parse(
            r#"{"task_id":"new","op":"uninstall","state":"succeeded","target":{"provider":"auto-pacs","package_id":"demo","scope":"user"}}"#
        ).unwrap();
        let mut st = InnerState::default();
        st.tasks.push(parse_task_view(&raw, &[]));
        st.pending_uninstalls.push(PendingUninstall {
            task_id: "new".into(),
            package_id: "demo".into(),
            title: "Demo".into(),
            missed_checks: 0,
        });
        st.inventory_error = "offline".into();
        assert!(st.take_uninstall_notice().is_none());
        st.inventory_error.clear();
        st.tasks_error = "offline".into();
        assert!(st.take_uninstall_notice().is_none());
        st.tasks_error.clear();
        assert_eq!(st.take_uninstall_notice(), Some((true, "Demo 卸载成功".into())));
        assert!(st.take_uninstall_notice().is_none());
    }

    #[test]
    fn uninstall_plan_requires_confirm_and_reconciles_absent_inventory() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let responses = [
                r#"{"interface":"auto.install/1","schema_version":1,"status":"ok"}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","catalog_revision":"r1","provider":"nix","query":"","entries":[{"id":"auto-scape","title":"AutoScape","summary":"Browser","mapping":{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","version":"1.0.0"},"installed":{"version":"1.0.0","ownership":"managed"},"actions":["uninstall"],"availability":"supported"}]}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","state_token":"st-1","entries":[{"provider":"auto-pacs","package_id":"auto-scape","source":"stable","scope":"user","version":"1.0.0","ownership":"managed","install_path":"/tmp/auto-scape"}]}"#.to_string(),
                r#"{"schema_version":1,"interface":"auto.install/1","tasks":[]}"#.to_string(),
                format!(
                    r#"{{"plan_id":"p-un","id":"auto-scape","title":"AutoScape","op":"uninstall","target":{{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","source":"stable"}},"catalog_revision":"r1","current_version":"1.0.0","target_version":"1.0.0","install_path":"/tmp/auto-scape","requires_elevation":false,"expires_at_ms":{}}}"#,
                    now_ms() + 60_000
                ),
            ];
            for body in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let client = StoreClient::new(Config {
            service_url: format!("http://127.0.0.1:{port}"),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(5),
        });
        let v0 = client.reload_all();
        assert_eq!(
            v0.get_array("entries").unwrap()[0].get_bool("can_uninstall"),
            Some(true)
        );
        let plan = client.request_plan_for_op("auto-scape", "uninstall");
        assert_eq!(plan.get_bool("ok"), Some(true));
        let view = client.view();
        assert_eq!(view.get_bool("has_plan"), Some(true));
        assert_eq!(view.get_str("plan_op"), Some("uninstall"));
        assert_eq!(view.get_bool("plan_can_confirm"), Some(true));
        assert_eq!(view.get_i64("upstream_submit_calls"), Some(0));
        assert!(view
            .get_str("status_message")
            .unwrap()
            .contains("保留所有用户数据"));

        let present = vec![InventoryEntryView {
            provider: "auto-pacs".into(),
            package_id: "auto-scape".into(),
            source: "stable".into(),
            scope: "user".into(),
            version: "1.0.0".into(),
            previous_version: String::new(),
            ownership: "managed".into(),
            install_path: "/tmp/auto-scape".into(),
        }];
        assert_eq!(
            reconcile_task_for_op("uninstall", "succeeded", "auto-pacs", "auto-scape", "user", "1.0.0", "/tmp/auto-scape", &present),
            ("待核实".into(), false)
        );
        assert_eq!(
            reconcile_task_for_op("uninstall", "succeeded", "auto-pacs", "auto-scape", "user", "1.0.0", "/tmp/auto-scape", &[]),
            ("卸载完成".into(), true)
        );
        assert_eq!(
            reconcile_task_for_op("uninstall", "failed", "auto-pacs", "auto-scape", "user", "1.0.0", "/tmp/auto-scape", &present),
            ("卸载失败".into(), false)
        );
        handle.join().unwrap();
    }

    #[test]
    fn parse_task_view_extracts_incremental_delta_summary() {
        let patched = crate::json::parse(
            r#"{"task_id":"t-inc1","plan_id":"p-1","id":"auto-store","op":"update","state":"succeeded","target":{"provider":"auto-pacs","package_id":"auto-store","scope":"user","source":"stable"},"outcome":{"program":"auto-pacs","argv":[],"exit_code":0,"stdout_tail":"Incremental update reused 2 files (140000 bytes) locally, patched 1 files (714 bytes), downloaded 1 files (265 bytes) via HTTP Range (wire 2114 / 1807412 bytes, saved 99.9%)."}}"#,
        )
        .unwrap();
        let tv1 = parse_task_view(&patched, &[]);
        assert_eq!(
            tv1.delta_summary,
            "增量省流 99.9% · 差分 1 项 · 复用 2 项 · 下载 2.1 KiB / 1.7 MiB"
        );

        let range_only = crate::json::parse(
            r#"{"task_id":"t-inc2","plan_id":"p-2","id":"demo","op":"update","state":"succeeded","target":{"provider":"auto-pacs","package_id":"demo","scope":"user","source":"stable"},"outcome":{"program":"auto-pacs","argv":[],"exit_code":0,"stdout_tail":"Incremental update reused 3 files (500000 bytes) locally, patched 0 files (0 bytes), downloaded 1 files (1024 bytes) via HTTP Range (wire 2048 / 512000 bytes, saved 99.6%)."}}"#,
        )
        .unwrap();
        let tv2 = parse_task_view(&range_only, &[]);
        assert_eq!(
            tv2.delta_summary,
            "增量省流 99.6% · 本地复用 3 项 · 下载 2.0 KiB / 500.0 KiB"
        );

        let full = crate::json::parse(
            r#"{"task_id":"t-full","plan_id":"p-3","id":"demo","op":"install","state":"succeeded","target":{"provider":"auto-pacs","package_id":"demo","scope":"user","source":"stable"},"outcome":{"program":"auto-pacs","argv":[],"exit_code":0,"stdout_tail":"Downloaded ZIP removed."}}"#,
        )
        .unwrap();
        assert_eq!(parse_task_view(&full, &[]).delta_summary, "");
    }

    #[test]
    fn category_filter_and_release_notes_work() {
        let client = StoreClient::new(Config {
            service_url: "http://127.0.0.1:17999".into(),
            session_cred: "tok".into(),
            timeout: Duration::from_secs(2),
        });
        {
            let mut st = client.inner.lock().unwrap();
            let raw_b = crate::json::parse(
                r#"{"id":"auto-scape","title":"AutoScape","category":"browser","release_notes":"新增标签分组","availability":"supported","mapping":{"provider":"auto-pacs","package_id":"auto-scape","scope":"user","version":"0.2.0"},"actions":["install"]}"#,
            ).unwrap();
            let raw_e = crate::json::parse(
                r#"{"id":"auto-edit","title":"AutoEdit","category":"editor","release_notes":"优化大文件打开","availability":"supported","mapping":{"provider":"auto-pacs","package_id":"auto-edit","scope":"user","version":"0.6.0"},"actions":["install"]}"#,
            ).unwrap();
            let raw_s = crate::json::parse(
                r#"{"id":"auto-explorer","title":"AutoExplorer","category":"system","availability":"supported","mapping":{"provider":"auto-pacs","package_id":"auto-explorer","scope":"user","version":"0.1.0"},"actions":["install"]}"#,
            ).unwrap();
            st.entries = vec![
                parse_catalog_entry(&raw_b),
                parse_catalog_entry(&raw_e),
                parse_catalog_entry(&raw_s),
            ];
        }
        let v_all = client.view();
        assert_eq!(v_all.get_str("cat_all_label"), Some("全部品类 (3)"));
        assert_eq!(v_all.get_str("cat_browser_label"), Some("浏览器 (1)"));
        assert_eq!(v_all.get_str("cat_editor_label"), Some("编辑器 (1)"));
        assert_eq!(v_all.get_str("cat_system_label"), Some("系统工具 (1)"));
        assert_eq!(v_all.get_str("featured_release_notes"), Some("新增标签分组"));

        let v_ed = client.set_category("editor");
        assert_eq!(v_ed.get_str("active_category"), Some("editor"));
        let vis = v_ed.get_array("visible_entries").unwrap();
        assert_eq!(vis.len(), 1);
        assert_eq!(vis[0].get_str("id"), Some("auto-edit"));
        assert_eq!(vis[0].get_str("release_notes"), Some("优化大文件打开"));

        let v_sel = client.select_item("auto-scape");
        assert_eq!(v_sel.get_str("selected_release_notes"), Some("新增标签分组"));
    }

    #[test]
    fn truncates_long_ascii_and_cjk_card_summaries_with_ellipsis() {
        assert_eq!(truncate_card_summary("AutoEdit portable editor", 46), "AutoEdit portable editor");
        let long_en = "AutoExplorer 0.1.0 for Windows x64: a dual-pane file manager with navigation, search, preview, transfers, and downloads.";
        let cut_en = truncate_card_summary(long_en, 46);
        assert!(cut_en.ends_with("..."), "got {cut_en}");
        assert!(cut_en.len() <= 46, "len={} cut={cut_en}", cut_en.len());

        let long_zh = "这是一段非常非常长的中文软件介绍文字用来验证在双栏网格卡片里能够按视觉宽度截断并且追加省略号";
        let cut_zh = truncate_card_summary(long_zh, 46);
        assert!(cut_zh.ends_with("..."), "got {cut_zh}");
        let cols: usize = cut_zh.chars().map(|c| if (c as u32) >= 0x1100 { 2 } else { 1 }).sum();
        assert!(cols <= 46, "cols={cols} cut={cut_zh}");
    }

    #[test]
    fn maps_official_apps_to_hd_iconfile_and_category_fallbacks() {
        let raw = crate::json::parse(
            r#"{"id":"auto-explorer","title":"AutoExplorer","summary":"AutoExplorer 0.1.0 for Windows x64: a dual-pane file manager with navigation, search, preview, transfers, and downloads.","availability":"unsupported","actions":[],"reason":"platform_unsupported"}"#,
        ).unwrap();
        let entry = parse_catalog_entry(&raw);
        assert_eq!(entry.icon_src, "iconfile:file-manager");
        assert_eq!(entry.category, "system");
        assert_eq!(entry.title_zh, "文件管理器");
        assert!(entry.card_summary.ends_with("..."));
        assert_eq!(icon_stem_for_app("auto-edit"), "auto-edit");
        assert_eq!(icon_stem_for_app("auto-scape"), "browser");
        assert_eq!(icon_stem_for_app("auto-store"), "widgets-gallery");
        assert_eq!(icon_stem_for_app("unknown-third-party"), "");

        let client = StoreClient::new_with_base(
            Config {
                service_url: "http://127.0.0.1:17999".into(),
                session_cred: "tok".into(),
                timeout: Duration::from_secs(2),
            },
            "http://127.0.0.1:24680".into(),
        );
        {
            let mut st = client.inner.lock().unwrap();
            st.entries = vec![entry];
        }
        let v = client.select_item("auto-explorer");
        assert_eq!(
            v.get_str("brand_icon_light_url"),
            Some("http://127.0.0.1:24680/api/store/icon/light/widgets-gallery.png")
        );
        assert_eq!(
            v.get_str("brand_icon_dark_url"),
            Some("http://127.0.0.1:24680/api/store/icon/dark/widgets-gallery.png")
        );
        // Unsupported apps have icons in Discover but are never official picks.
        assert_eq!(v.get_bool("has_featured"), Some(false));
        assert!(v.get_array("featured_entries").unwrap().is_empty());
        assert_eq!(
            v.get_str("selected_icon_dark_url"),
            Some("http://127.0.0.1:24680/api/store/icon/dark/file-manager.png")
        );
        let entries = v.get_array("entries").unwrap();
        assert_eq!(
            entries[0].get_str("icon_light_url"),
            Some("http://127.0.0.1:24680/api/store/icon/light/file-manager.png")
        );
        assert_eq!(
            entries[0].get_str("icon_dark_url"),
            Some("http://127.0.0.1:24680/api/store/icon/dark/file-manager.png")
        );
    }

    #[test]
    fn formats_short_catalog_revision() {
        assert_eq!(
            short_catalog_revision("no-host-catalog:pacs-stable-3-934cd2a67e5a4e83c1492ed7c9ee80376db8a335be36d67fd669df46fa4d6630"),
            "pacs-stable-3 (934cd2a6)"
        );
        assert_eq!(short_catalog_revision("pacs-stable-seq-2"), "pacs-stable-seq-2");
        assert_eq!(short_catalog_revision(""), "");
    }
}
