//! `auto-store-bridge`: local loopback HTTP bridge between the Auto Store AV UI
//! (`AUTO_UI_BACK_TOPOLOGY=service`) and the trusted `auto-install-ui-host`.
//!
//! Environment inputs (injected by trusted launcher only):
//! - `AUTO_STORE_SERVICE_URL`: `http://127.0.0.1:<port>` (required for ready state)
//! - `AUTO_STORE_SESSION_CRED`: ephemeral session credential (kept in memory only)
//! - `AUTO_STORE_BRIDGE_PORT`: optional loopback listen port (default 0; rejects 17851)

mod client;
mod json;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use client::{percent_decode_query, Config, StoreClient, FORBIDDEN_DEFAULT_PORT};
use json::Value;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;

fn parse_query_map(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((a, b)) => (a, b),
            None => (pair, ""),
        };
        if let (Ok(dk), Ok(dv)) = (percent_decode_query(k), percent_decode_query(v)) {
            map.insert(dk, dv);
        }
    }
    map
}

fn read_http_request(stream: &mut TcpStream) -> Result<(String, String, BTreeMap<String, String>, String), String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let n = stream.read(&mut chunk).map_err(|e| format!("read error: {e}"))?;
        if n == 0 {
            return Err("empty connection".into());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err("headers too large".into());
        }
    };
    let head = std::str::from_utf8(&buf[..head_end]).map_err(|_| "invalid header utf8")?;
    let mut lines = head.lines();
    let req_line = lines.next().ok_or("missing request line")?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next().ok_or("missing method")?.to_string();
    let target = parts.next().ok_or("missing target")?.to_string();

    let mut content_length: usize = 0;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().map_err(|_| "invalid content-length")?;
                if content_length > MAX_BODY_BYTES {
                    return Err("body too large".into());
                }
            }
        }
    }

    let body_start = head_end + 4;
    while buf.len() < body_start + content_length {
        let n = stream.read(&mut chunk).map_err(|e| format!("body read error: {e}"))?;
        if n == 0 {
            return Err("truncated request body".into());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = String::from_utf8(buf[body_start..body_start + content_length].to_vec())
        .map_err(|_| "invalid body utf8")?;

    let (path, query_raw) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q),
        None => (target, ""),
    };
    let params = parse_query_map(query_raw);
    Ok((method, path, params, body))
}

fn write_json(stream: &mut TcpStream, status: u16, value: &Value) {
    let body = value.to_json();
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Error",
    };
    let reply = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes());
    let _ = stream.flush();
}

fn handle_request(client: &StoreClient, method: &str, path: &str, params: &BTreeMap<String, String>, body: &str) -> (u16, Value) {
    let parsed_body = if body.trim().is_empty() {
        Value::object()
    } else {
        match json::parse(body) {
            Ok(v) => v,
            Err(e) => {
                let mut o = Value::object();
                o.insert("ok", Value::Bool(false));
                o.insert("code", Value::Str("invalid_argument".into()));
                o.insert("message", Value::Str(format!("invalid JSON body: {e}")));
                return (400, o);
            }
        }
    };

    match (method, path) {
        ("GET", "/api/store/health") => {
            let mut o = Value::object();
            o.insert("ok", Value::Bool(true));
            o.insert("interface", Value::Str("auto-store-bridge/1".into()));
            (200, o)
        }
        ("GET", "/api/store/session") => (200, client.check_session()),
        ("GET", "/api/store/view") => (200, client.view()),
        ("GET", "/api/store/reload") => (200, client.reload_all()),
        ("GET", "/api/store/poll") => (200, client.poll_status()),
        ("GET", "/api/store/catalog") => {
            let q = params.get("q").map(String::as_str).unwrap_or("");
            let rev = params.get("rev").and_then(|s| s.parse::<u64>().ok());
            (200, client.query_catalog(q, rev))
        }
        ("GET", "/api/store/inventory") => (200, client.refresh_inventory()),
        ("GET", "/api/store/tasks") => (200, client.refresh_tasks()),
        ("GET", "/api/store/task") => {
            let id = params.get("id").map(String::as_str).unwrap_or("");
            (200, client.get_task(id))
        }
        ("POST", "/api/store/search") => {
            let q = parsed_body.get_str("q").unwrap_or("");
            let rev = parsed_body.get_u64("rev");
            let _ = client.query_catalog(q, rev);
            (200, client.view())
        }
        ("POST", "/api/store/select") => {
            let id = parsed_body.get_str("id").unwrap_or("");
            (200, client.select_item(id))
        }
        ("POST", "/api/store/filter") => {
            let filter = parsed_body.get_str("filter").unwrap_or("all");
            (200, client.set_filter(filter))
        }
        ("POST", "/api/store/category") => {
            let category = parsed_body.get_str("category").unwrap_or("all");
            (200, client.set_category(category))
        }
        ("POST", "/api/store/cancel-plan") => (200, client.cancel_plan()),
        ("POST", "/api/store/plan") => {
            let id = parsed_body.get_str("id").unwrap_or("");
            let op = parsed_body.get_str("op").unwrap_or("install");
            let res = client.request_plan_for_op(id, op);
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert("message", Value::Str(res.get_str("message").unwrap_or("").into()));
            (200, view)
        }
        ("POST", "/api/store/plan-uninstall") => {
            let id = parsed_body.get_str("id").unwrap_or("");
            let res = client.request_plan_for_op(id, "uninstall");
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert("message", Value::Str(res.get_str("message").unwrap_or("").into()));
            (200, view)
        }
        ("POST", "/api/store/quick-update") => {
            let id = parsed_body.get_str("id").unwrap_or("");
            let res = client.quick_update(id);
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert("message", Value::Str(res.get_str("message").unwrap_or("").into()));
            view.insert("task_id", Value::Str(res.get_str("task_id").unwrap_or("").into()));
            view.insert("receipt_status", Value::Str(res.get_str("status").unwrap_or("").into()));
            (200, view)
        }
        ("POST", "/api/store/update-all") => {
            let res = client.update_all();
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("updated", Value::Int(res.get_i64("updated").unwrap_or(0)));
            view.insert("failed", Value::Int(res.get_i64("failed").unwrap_or(0)));
            (200, view)
        }
        ("POST", "/api/store/rollback") => {
            let id = parsed_body.get_str("id").unwrap_or("");
            let res = client.rollback_app(id);
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert("message", Value::Str(res.get_str("message").unwrap_or("").into()));
            view.insert("from_version", Value::Str(res.get_str("from_version").unwrap_or("").into()));
            view.insert("to_version", Value::Str(res.get_str("to_version").unwrap_or("").into()));
            (200, view)
        }
        ("POST", "/api/store/quick-install") => {
            let id = parsed_body.get_str("id").unwrap_or("");
            let res = client.quick_install(id);
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert("message", Value::Str(res.get_str("message").unwrap_or("").into()));
            view.insert("task_id", Value::Str(res.get_str("task_id").unwrap_or("").into()));
            view.insert("receipt_status", Value::Str(res.get_str("status").unwrap_or("").into()));
            (200, view)
        }
        ("POST", "/api/store/submit") => {
            let plan_id = parsed_body.get_str("plan_id").unwrap_or("");
            let key = parsed_body.get_str("idempotency_key");
            let res = client.submit_plan(plan_id, key);
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert("message", Value::Str(res.get_str("message").unwrap_or("").into()));
            view.insert("task_id", Value::Str(res.get_str("task_id").unwrap_or("").into()));
            view.insert("receipt_status", Value::Str(res.get_str("status").unwrap_or("").into()));
            (200, view)
        }
        ("POST", "/api/store/retry") => {
            let task_id = parsed_body.get_str("task_id").unwrap_or("");
            let res = client.retry_preview(task_id);
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert("message", Value::Str(res.get_str("message").unwrap_or("").into()));
            (200, view)
        }
        ("POST", "/api/store/launch") => {
            let id = parsed_body.get_str("id").unwrap_or("");
            let res = client.launch_app(id);
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert("message", Value::Str(res.get_str("message").unwrap_or("").into()));
            view.insert("pid", Value::Int(res.get_i64("pid").unwrap_or(0)));
            (200, view)
        }
        _ => {
            let mut o = Value::object();
            o.insert("ok", Value::Bool(false));
            o.insert("code", Value::Str("not_found".into()));
            o.insert("message", Value::Str(format!("unknown route {method} {path}")));
            (404, o)
        }
    }
}

fn parse_listen_port() -> Result<u16, String> {
    match std::env::var("AUTO_STORE_BRIDGE_PORT") {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(0);
            }
            let port: u16 = trimmed
                .parse()
                .map_err(|_| format!("invalid AUTO_STORE_BRIDGE_PORT `{trimmed}`"))?;
            if port == FORBIDDEN_DEFAULT_PORT {
                return Err(format!(
                    "refusing port {FORBIDDEN_DEFAULT_PORT} (overlaps AutoCharts)"
                ));
            }
            Ok(port)
        }
        Err(std::env::VarError::NotPresent) => Ok(0),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err("AUTO_STORE_BRIDGE_PORT must be valid UTF-8".into())
        }
    }
}

fn write_binary(stream: &mut TcpStream, status: u16, content_type: &str, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: public, max-age=3600\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn resolve_icons_root() -> Option<PathBuf> {
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        let beside = exe_dir.join("assets").join("icons");
        if beside.is_dir() {
            return Some(beside);
        }
        // Check repo checkout layout: <repo>/bridge/target/{debug,release}/auto-store-bridge
        if let Some(target_kind) = exe_dir.file_name().and_then(|s| s.to_str()) {
            if matches!(target_kind, "debug" | "release") {
                if let Some(repo_root) = exe_dir
                    .parent()
                    .and_then(Path::parent)
                    .and_then(Path::parent)
                {
                    let in_repo = repo_root.join("assets").join("icons");
                    if in_repo.is_dir() {
                        return Some(in_repo);
                    }
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let in_cwd = cwd.join("assets").join("icons");
        if in_cwd.is_dir() {
            return Some(in_cwd);
        }
    }
    None
}

fn read_icon_png(icons_root: &Path, path: &str) -> Option<Vec<u8>> {
    let rest = path.strip_prefix("/api/store/icon/")?;
    let (theme, file) = rest.split_once('/')?;
    if !matches!(theme, "light" | "dark") {
        return None;
    }
    if file.contains('/') || file.contains('\\') || file.contains("..") {
        return None;
    }
    let stem = file.strip_suffix(".png")?;
    if stem.is_empty()
        || !stem
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return None;
    }
    std::fs::read(icons_root.join(theme).join(format!("{stem}.png"))).ok()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port = parse_listen_port()?;
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let actual_port = listener.local_addr()?.port();
    let bridge_base_url = format!("http://127.0.0.1:{actual_port}");
    let client = StoreClient::new_with_base(Config::from_env(), bridge_base_url.clone());
    let icons_root = Arc::new(resolve_icons_root());
    println!("AUTO_STORE_BRIDGE_URL={bridge_base_url}");
    let _ = std::io::stdout().flush();

    for stream in listener.incoming() {
        let Ok(mut stream) = stream else {
            continue;
        };
        let client = client.clone();
        let icons_root = Arc::clone(&icons_root);
        thread::spawn(move || {
            if let Ok((method, path, params, body)) = read_http_request(&mut stream) {
                if method == "GET" && path.starts_with("/api/store/icon/") {
                    if let Some(root) = icons_root.as_deref() {
                        if let Some(bytes) = read_icon_png(root, &path) {
                            write_binary(&mut stream, 200, "image/png", &bytes);
                            return;
                        }
                    }
                    let mut o = Value::object();
                    o.insert("ok", Value::Bool(false));
                    o.insert("code", Value::Str("not_found".into()));
                    o.insert("message", Value::Str(format!("icon not found: {path}")));
                    write_json(&mut stream, 404, &o);
                    return;
                }
                let (status, payload) = handle_request(&client, &method, &path, &params, &body);
                write_json(&mut stream, status, &payload);
            }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_icon_png_serves_valid_png_and_rejects_traversal() {
        let dir = std::env::temp_dir().join(format!("auto-store-icon-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dark")).unwrap();
        std::fs::create_dir_all(dir.join("light")).unwrap();
        std::fs::write(dir.join("dark/auto-edit.png"), b"PNGDARK").unwrap();
        std::fs::write(dir.join("light/auto-edit.png"), b"PNGLIGHT").unwrap();

        assert_eq!(
            read_icon_png(&dir, "/api/store/icon/dark/auto-edit.png").as_deref(),
            Some(&b"PNGDARK"[..])
        );
        assert_eq!(
            read_icon_png(&dir, "/api/store/icon/light/auto-edit.png").as_deref(),
            Some(&b"PNGLIGHT"[..])
        );
        assert!(read_icon_png(&dir, "/api/store/icon/other/auto-edit.png").is_none());
        assert!(read_icon_png(&dir, "/api/store/icon/dark/../light/auto-edit.png").is_none());
        assert!(read_icon_png(&dir, "/api/store/icon/dark/auto-edit.svg").is_none());
        assert!(read_icon_png(&dir, "/api/store/icon/dark/Upper.png").is_none());
        assert!(read_icon_png(&dir, "/api/store/icon/dark/sub/auto-edit.png").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
