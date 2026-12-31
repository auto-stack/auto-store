//! Loopback bridge between the Auto Store UI and the trusted installation service.

mod client;
mod icons;
mod json;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

pub use client::Config;
use client::{percent_decode_query, StoreClient, FORBIDDEN_DEFAULT_PORT};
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

fn read_http_request(
    stream: &mut TcpStream,
) -> Result<(String, String, BTreeMap<String, String>, String), String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let n = stream
            .read(&mut chunk)
            .map_err(|e| format!("read error: {e}"))?;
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
        let n = stream
            .read(&mut chunk)
            .map_err(|e| format!("body read error: {e}"))?;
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

fn handle_request(
    client: &StoreClient,
    method: &str,
    path: &str,
    params: &BTreeMap<String, String>,
    body: &str,
) -> (u16, Value) {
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
            view.insert(
                "message",
                Value::Str(res.get_str("message").unwrap_or("").into()),
            );
            (200, view)
        }
        ("POST", "/api/store/plan-uninstall") => {
            let id = parsed_body.get_str("id").unwrap_or("");
            let res = client.request_plan_for_op(id, "uninstall");
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert(
                "message",
                Value::Str(res.get_str("message").unwrap_or("").into()),
            );
            (200, view)
        }
        ("POST", "/api/store/quick-update") => {
            let id = parsed_body.get_str("id").unwrap_or("");
            let res = client.quick_update(id);
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert(
                "message",
                Value::Str(res.get_str("message").unwrap_or("").into()),
            );
            view.insert(
                "task_id",
                Value::Str(res.get_str("task_id").unwrap_or("").into()),
            );
            view.insert(
                "receipt_status",
                Value::Str(res.get_str("status").unwrap_or("").into()),
            );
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
            view.insert(
                "message",
                Value::Str(res.get_str("message").unwrap_or("").into()),
            );
            view.insert(
                "from_version",
                Value::Str(res.get_str("from_version").unwrap_or("").into()),
            );
            view.insert(
                "to_version",
                Value::Str(res.get_str("to_version").unwrap_or("").into()),
            );
            (200, view)
        }
        ("POST", "/api/store/quick-install") => {
            let id = parsed_body.get_str("id").unwrap_or("");
            let res = client.quick_install(id);
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert(
                "message",
                Value::Str(res.get_str("message").unwrap_or("").into()),
            );
            view.insert(
                "task_id",
                Value::Str(res.get_str("task_id").unwrap_or("").into()),
            );
            view.insert(
                "receipt_status",
                Value::Str(res.get_str("status").unwrap_or("").into()),
            );
            (200, view)
        }
        ("POST", "/api/store/submit") => {
            let plan_id = parsed_body.get_str("plan_id").unwrap_or("");
            let key = parsed_body.get_str("idempotency_key");
            let res = client.submit_plan(plan_id, key);
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert(
                "message",
                Value::Str(res.get_str("message").unwrap_or("").into()),
            );
            view.insert(
                "task_id",
                Value::Str(res.get_str("task_id").unwrap_or("").into()),
            );
            view.insert(
                "receipt_status",
                Value::Str(res.get_str("status").unwrap_or("").into()),
            );
            (200, view)
        }
        ("POST", "/api/store/retry") => {
            let task_id = parsed_body.get_str("task_id").unwrap_or("");
            let res = client.retry_preview(task_id);
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert(
                "message",
                Value::Str(res.get_str("message").unwrap_or("").into()),
            );
            (200, view)
        }
        ("POST", "/api/store/launch") => {
            let id = parsed_body.get_str("id").unwrap_or("");
            let res = client.launch_app(id);
            let mut view = client.view();
            view.insert("ok", Value::Bool(res.get_bool("ok").unwrap_or(false)));
            view.insert("code", Value::Str(res.get_str("code").unwrap_or("").into()));
            view.insert(
                "message",
                Value::Str(res.get_str("message").unwrap_or("").into()),
            );
            view.insert("pid", Value::Int(res.get_i64("pid").unwrap_or(0)));
            (200, view)
        }
        _ => {
            let mut o = Value::object();
            o.insert("ok", Value::Bool(false));
            o.insert("code", Value::Str("not_found".into()));
            o.insert(
                "message",
                Value::Str(format!("unknown route {method} {path}")),
            );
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

fn bind(port: u16) -> std::io::Result<(TcpListener, String)> {
    let mut listener = TcpListener::bind(("127.0.0.1", port))?;
    if port == 0 && listener.local_addr()?.port() == FORBIDDEN_DEFAULT_PORT {
        // Keep the first port occupied while the OS assigns a different one.
        listener = TcpListener::bind(("127.0.0.1", 0))?;
    }
    let addr = listener.local_addr()?;
    Ok((listener, format!("http://{addr}")))
}

/// Start a process-lifetime bridge on an ephemeral loopback port. Pass the
/// returned URL to the UI as AUTO_HTTP_BASE without exposing credentials.
pub fn start(config: Config) -> std::io::Result<String> {
    let (listener, url) = bind(0)?;
    let client = StoreClient::new_with_base(config, url.clone());
    thread::Builder::new()
        .name("auto-store-bridge".into())
        .spawn(move || serve(listener, client))?;
    Ok(url)
}

/// Standalone CLI mode. Announce the bound endpoint before serving requests.
pub fn run_from_env() -> Result<(), Box<dyn std::error::Error>> {
    let (listener, url) = bind(parse_listen_port()?)?;
    let client = StoreClient::new_with_base(Config::from_env(), url.clone());
    println!("AUTO_STORE_BRIDGE_URL={url}");
    std::io::stdout().flush()?;
    serve(listener, client);
    Ok(())
}

fn serve(listener: TcpListener, client: StoreClient) {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else {
            continue;
        };
        let client = client.clone();
        thread::spawn(move || {
            if let Ok((method, path, params, body)) = read_http_request(&mut stream) {
                if method == "GET" && path.starts_with("/api/store/icon/") {
                    if let Some(bytes) = icons::png(&path) {
                        write_binary(&mut stream, 200, "image/png", bytes);
                        return;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(url: &str, path: &str) -> (String, Vec<u8>) {
        let addr = url.strip_prefix("http://").unwrap();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).unwrap();
        let split = reply.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let body = reply.split_off(split + 4);
        (String::from_utf8(reply).unwrap(), body)
    }

    #[test]
    fn embedded_bridge_is_ready_on_return_and_serves_catalog_artwork() {
        let url = start(Config::default()).unwrap();
        assert!(url.starts_with("http://127.0.0.1:"));
        assert!(!url.ends_with(":17851"));
        let (header, body) = get(&url, "/api/store/health");
        assert!(header.starts_with("HTTP/1.1 200 OK"));
        assert!(String::from_utf8(body)
            .unwrap()
            .contains("auto-store-bridge/1"));

        for theme in ["light", "dark"] {
            let path = format!("/api/store/icon/{theme}/widgets-gallery.png");
            let (header, body) = get(&url, &path);
            assert!(header.starts_with("HTTP/1.1 200 OK"));
            assert!(header.contains("Content-Type: image/png\r\n"));
            assert!(header.contains(&format!("Content-Length: {}\r\n", body.len())));
            assert!(body == icons::png(&path).unwrap());
        }
        let (header, _) = get(&url, "/api/store/icon/light/unknown.png");
        assert!(header.starts_with("HTTP/1.1 404 Not Found"));
    }
}
