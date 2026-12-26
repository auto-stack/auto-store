//! `auto-store`: zero-dependency cross-platform trusted launcher for Auto Store.
//!
//! Responsibilities:
//! - Handle utility commands: `--version`, `--self-check`, `--hold <ready> <stop>`, `--help`.
//! - Locate `auto-store-bridge`, `auto`, and (for standalone desktop launch) `auto-install-ui-host`.
//! - Provision an ephemeral loopback `auto-install-ui-host` session with a private `0o600` policy
//!   file and 32-hex credential when `AUTO_STORE_SERVICE_URL` / `AUTO_STORE_SESSION_CRED` are not
//!   already injected by an external trusted launcher (such as AutoOS).
//! - Launch `auto-store-bridge` on an ephemeral loopback port (`!= 17851`) and verify health.
//! - Launch `<auto> run -r av` with `AUTO_UI_BACK_TOPOLOGY=service` and `AUTO_HTTP_BASE=<bridge_url>`
//!   while explicitly removing `AUTO_STORE_SERVICE_URL` and `AUTO_STORE_SESSION_CRED` from the UI
//!   process environment.
//! - Clean up child processes and the ephemeral session directory on exit or error.

use std::env;
use std::env::consts::EXE_SUFFIX;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const FORBIDDEN_DEFAULT_PORT: u16 = 17851;
const POLICY_OPS: &[&str] = &[
    "search",
    "inventory",
    "plan",
    "submit",
    "task",
    "retry",
    "launch",
    "rollback",
];

struct SessionGuard {
    bridge: Option<Child>,
    host: Option<Child>,
    session_dir: Option<PathBuf>,
}

impl SessionGuard {
    fn new() -> Self {
        Self {
            bridge: None,
            host: None,
            session_dir: None,
        }
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.bridge.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(mut child) = self.host.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(dir) = self.session_dir.take() {
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

fn exe_file(base: &str) -> String {
    format!("{base}{EXE_SUFFIX}")
}

fn resolve_exe_dir() -> Option<PathBuf> {
    env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf))
}

fn resolve_app_dir_from(exe_dir: Option<&Path>, cwd: &Path) -> PathBuf {
    if let Some(dir) = exe_dir {
        if dir.join("pac.at").is_file() {
            return dir.to_path_buf();
        }
        // Check repo checkout layout: <repo>/bridge/target/{debug,release}/auto-store
        if let Some(target_kind) = dir.file_name().and_then(|s| s.to_str()) {
            if matches!(target_kind, "debug" | "release") {
                if let Some(target_dir) = dir.parent() {
                    if target_dir.file_name().and_then(|s| s.to_str()) == Some("target") {
                        if let Some(bridge_dir) = target_dir.parent() {
                            if bridge_dir.file_name().and_then(|s| s.to_str()) == Some("bridge") {
                                if let Some(repo_root) = bridge_dir.parent() {
                                    if repo_root.join("pac.at").is_file() {
                                        return repo_root.to_path_buf();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    cwd.to_path_buf()
}

fn resolve_app_dir() -> PathBuf {
    let exe_dir = resolve_exe_dir();
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    resolve_app_dir_from(exe_dir.as_deref(), &cwd)
}

fn parse_pac_version_text(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("version:") {
            let value = rest.trim();
            if let Some(inner) = value.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                if !inner.is_empty() {
                    return Some(inner.to_string());
                }
            }
        }
    }
    None
}

fn read_pac_version(app_dir: &Path) -> String {
    fs::read_to_string(app_dir.join("pac.at"))
        .ok()
        .and_then(|raw| parse_pac_version_text(&raw))
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

fn find_bridge_bin(exe_dir: Option<&Path>, app_dir: &Path) -> Option<PathBuf> {
    let name = exe_file("auto-store-bridge");
    let mut candidates = Vec::new();
    if let Some(dir) = exe_dir {
        candidates.push(dir.join(&name));
    }
    candidates.push(app_dir.join(&name));
    candidates.push(app_dir.join("bridge").join("target").join("release").join(&name));
    candidates.push(app_dir.join("bridge").join("target").join("debug").join(&name));
    candidates.into_iter().find(|p| p.is_file())
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn find_env_bin(var: &str) -> Result<Option<PathBuf>, String> {
    match env::var_os(var) {
        Some(raw) if !raw.is_empty() => {
            let p = PathBuf::from(raw);
            if p.is_file() {
                Ok(Some(p))
            } else {
                Err(format!("{var} points to missing binary: {}", p.display()))
            }
        }
        _ => Ok(None),
    }
}

fn find_auto_bin(exe_dir: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = find_env_bin("AUTO_STORE_AUTO_BIN")? {
        return Ok(p);
    }
    let name = exe_file("auto");
    if let Some(dir) = exe_dir {
        let sibling = dir.join(&name);
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    if let Some(p) = find_in_path(&name) {
        return Ok(p);
    }
    Err(format!(
        "could not locate `{name}` runtime; install AutoMan or set AUTO_STORE_AUTO_BIN"
    ))
}

fn find_host_bin(auto_bin: &Path, exe_dir: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = find_env_bin("AUTO_STORE_HOST_BIN")? {
        return Ok(p);
    }
    let name = exe_file("auto-install-ui-host");
    if let Some(auto_dir) = auto_bin.parent() {
        let sibling = auto_dir.join(&name);
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    if let Some(dir) = exe_dir {
        let sibling = dir.join(&name);
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    if let Some(p) = find_in_path(&name) {
        return Ok(p);
    }
    Err(format!(
        "could not locate `{name}`; install AutoMan or set AUTO_STORE_HOST_BIN"
    ))
}

fn self_check(exe_dir: Option<&Path>, app_dir: &Path) -> Result<String, String> {
    let version = read_pac_version(app_dir);
    if find_bridge_bin(exe_dir, app_dir).is_none() {
        return Err(format!("missing {}", exe_file("auto-store-bridge")));
    }
    for rel in [
        "src/front/app.at",
        "src/back/api.at",
        "pac.at",
        "vendor/themes/themes.at",
    ] {
        let p = app_dir.join(rel);
        if !p.is_file() {
            return Err(format!("missing {rel}"));
        }
    }
    Ok(format!("ok {version}"))
}

fn run_hold(app_dir: &Path, ready_file: &Path, stop_file: &Path) -> Result<String, String> {
    let version = read_pac_version(app_dir);
    let pid = std::process::id();
    let payload = format!("{version}|{pid}|{}\n", app_dir.display());
    fs::write(ready_file, payload).map_err(|e| format!("failed to write ready file: {e}"))?;
    while !stop_file.exists() {
        thread::sleep(Duration::from_millis(50));
    }
    Ok(format!("stopped {version}"))
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn generate_cred_hex() -> String {
    let mut bytes = [0u8; 16];
    #[cfg(unix)]
    {
        if let Ok(mut f) = fs::File::open("/dev/urandom") {
            if f.read_exact(&mut bytes).is_ok() {
                return to_lower_hex(&bytes);
            }
        }
    }
    // Cross-platform fallback mixing wall clock, monotonic clock, PID, and stack address.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let mono = Instant::now().elapsed().as_nanos() as u64;
    let pid = std::process::id() as u64;
    let stack_probe: u64 = 0;
    let stack_addr = (&stack_probe as *const u64) as usize as u64;

    let mut seed = now ^ mono.rotate_left(17) ^ pid.wrapping_mul(0x517c_c1b7_2722_0a95);
    seed = seed.wrapping_add(seq.wrapping_mul(0x9e37_79b9_7f4a_7c15)) ^ stack_addr;
    let hi = splitmix64(seed);
    let lo = splitmix64(hi ^ seed.rotate_left(29));
    bytes[..8].copy_from_slice(&hi.to_le_bytes());
    bytes[8..].copy_from_slice(&lo.to_le_bytes());
    to_lower_hex(&bytes)
}

fn to_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn build_policy_json(cred: &str) -> String {
    let ops = POLICY_OPS
        .iter()
        .map(|op| format!("\"{op}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"entries\":[{{\"cred\":\"{cred}\",\"principal\":\"auto-store-desktop\",\"operations\":[{ops}]}}]}}\n"
    )
}

fn write_ephemeral_policy(cred: &str) -> Result<(PathBuf, PathBuf), String> {
    let pid = std::process::id();
    let tag = &generate_cred_hex()[..12];
    let dir = env::temp_dir().join(format!("auto-store-session-{pid}-{tag}"));
    fs::create_dir(&dir).map_err(|e| format!("failed to create session dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    let policy_path = dir.join("policy.json");
    let body = build_policy_json(cred);
    fs::write(&policy_path, body).map_err(|e| {
        let _ = fs::remove_dir_all(&dir);
        format!("failed to write policy file: {e}")
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o600));
    }
    Ok((dir, policy_path))
}

fn pick_free_port() -> Result<u16, String> {
    for _ in 0..32 {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| format!("failed to allocate loopback port: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("failed to read allocated port: {e}"))?
            .port();
        drop(listener);
        if port != FORBIDDEN_DEFAULT_PORT && port != 0 {
            return Ok(port);
        }
    }
    Err("could not allocate a non-default loopback port".into())
}

fn http_get_loopback(port: u16, path: &str, timeout: Duration) -> Result<(u16, String), String> {
    let addr = format!("127.0.0.1:{port}");
    let sock_addr = addr.parse().map_err(|e| format!("bad addr: {e}"))?;
    let mut stream = TcpStream::connect_timeout(&sock_addr, timeout)
        .map_err(|e| format!("connect {addr}: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write {path}: {e}"))?;
    let mut buf = String::new();
    stream
        .read_to_string(&mut buf)
        .map_err(|e| format!("read {path}: {e}"))?;
    let (head, body) = buf.split_once("\r\n\r\n").unwrap_or((&buf, ""));
    let status_line = head.lines().next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    Ok((status, body.to_string()))
}

fn wait_for_health(
    port: u16,
    path: &str,
    required_substr: &str,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let mut last_err = String::new();
    while Instant::now() < deadline {
        match http_get_loopback(port, path, Duration::from_millis(500)) {
            Ok((200, body)) if body.contains(required_substr) => return Ok(()),
            Ok((status, _)) => {
                last_err = format!("HTTP {status} on {path}");
            }
            Err(e) => {
                last_err = e;
            }
        }
        thread::sleep(Duration::from_millis(40));
    }
    Err(format!(
        "health check timed out for 127.0.0.1:{port}{path}: {last_err}"
    ))
}

fn parse_port_from_url(url: &str) -> Result<u16, String> {
    let rest = url
        .strip_prefix("http://127.0.0.1:")
        .ok_or_else(|| format!("unexpected loopback URL: {url}"))?;
    let port_str = rest.split('/').next().unwrap_or(rest);
    port_str
        .parse::<u16>()
        .map_err(|_| format!("invalid port in URL: {url}"))
}

fn non_empty_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn print_help() {
    println!(
        "auto-store — Auto Store trusted launcher\n\
         \n\
         Usage:\n\
           auto-store                      Launch Auto Store desktop app\n\
           auto-store --version            Print packaged version\n\
           auto-store --self-check         Verify bundle integrity\n\
           auto-store --hold <ready> <stop>  Hold process until <stop> exists\n\
           auto-store --help               Show this message\n\
         \n\
         Environment overrides:\n\
           AUTO_STORE_HOST_BIN       Path to auto-install-ui-host binary\n\
           AUTO_STORE_AUTO_BIN       Path to auto runtime binary\n\
           AUTO_STORE_UI_TOOL_BIN    Passed through as AUTO_UI_TOOL_BIN\n\
           AUTO_STORE_SERVICE_URL    External trusted auto.install/1 URL\n\
           AUTO_STORE_SESSION_CRED   External session credential (paired with URL)"
    );
}

fn launch_desktop(exe_dir: Option<&Path>, app_dir: &Path) -> Result<i32, String> {
    let bridge_bin = find_bridge_bin(exe_dir, app_dir)
        .ok_or_else(|| format!("missing {}", exe_file("auto-store-bridge")))?;
    let auto_bin = find_auto_bin(exe_dir)?;
    let mut guard = SessionGuard::new();

    let (service_url, session_cred) = match (
        non_empty_env("AUTO_STORE_SERVICE_URL"),
        non_empty_env("AUTO_STORE_SESSION_CRED"),
    ) {
        (Some(url), Some(cred)) => (url, cred),
        (Some(_), None) | (None, Some(_)) => {
            return Err(
                "AUTO_STORE_SERVICE_URL and AUTO_STORE_SESSION_CRED must both be set when overriding the host session"
                    .into(),
            );
        }
        (None, None) => {
            let host_bin = find_host_bin(&auto_bin, exe_dir)?;
            let cred = generate_cred_hex();
            let (session_dir, policy_path) = write_ephemeral_policy(&cred)?;
            guard.session_dir = Some(session_dir);
            let port = pick_free_port()?;
            let host = Command::new(&host_bin)
                .env("AUTO_INSTALL_PORT", port.to_string())
                .env("AUTO_INSTALL_POLICY", &policy_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("failed to spawn {}: {e}", host_bin.display()))?;
            guard.host = Some(host);
            wait_for_health(port, "/api/health", "auto.install/1", Duration::from_secs(5))?;
            (format!("http://127.0.0.1:{port}"), cred)
        }
    };

    let mut bridge = Command::new(&bridge_bin)
        .env("AUTO_STORE_SERVICE_URL", &service_url)
        .env("AUTO_STORE_SESSION_CRED", &session_cred)
        .env("AUTO_STORE_BRIDGE_PORT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("failed to spawn {}: {e}", bridge_bin.display()))?;

    let stdout = bridge
        .stdout
        .take()
        .ok_or_else(|| "failed to capture auto-store-bridge stdout".to_string())?;
    guard.bridge = Some(bridge);

    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let res = reader.read_line(&mut line).map(|_| line);
        let _ = tx.send(res);
    });

    let line = rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| "timed out waiting for auto-store-bridge startup URL".to_string())?
        .map_err(|e| format!("failed reading auto-store-bridge startup URL: {e}"))?;
    let bridge_url = line
        .trim()
        .strip_prefix("AUTO_STORE_BRIDGE_URL=")
        .ok_or_else(|| "auto-store-bridge did not report AUTO_STORE_BRIDGE_URL".to_string())?
        .to_string();
    let bridge_port = parse_port_from_url(&bridge_url)?;
    wait_for_health(
        bridge_port,
        "/api/store/health",
        "auto-store-bridge/1",
        Duration::from_secs(5),
    )?;

    let mut ui_cmd = Command::new(&auto_bin);
    ui_cmd
        .args(["run", "-r", "av"])
        .current_dir(app_dir)
        .env("AUTO_UI_BACK_TOPOLOGY", "service")
        .env("AUTO_HTTP_BASE", &bridge_url)
        .env_remove("AUTO_STORE_SESSION_CRED")
        .env_remove("AUTO_STORE_SERVICE_URL");

    let icons_dir = app_dir.join("assets").join("icons");
    if icons_dir.is_dir() {
        ui_cmd.env("AUTO_OS_ICON_ROOT", icons_dir);
    }

    if env::var_os("AUTO_UI_TOOL_BIN").is_none() {
        if let Some(tool_bin) = env::var_os("AUTO_STORE_UI_TOOL_BIN") {
            if !tool_bin.is_empty() {
                ui_cmd.env("AUTO_UI_TOOL_BIN", tool_bin);
            }
        }
    }

    let status = ui_cmd
        .status()
        .map_err(|e| format!("failed to launch {}: {e}", auto_bin.display()))?;
    drop(guard);
    Ok(status.code().unwrap_or(1))
}

fn run(args: &[String]) -> Result<i32, String> {
    let exe_dir = resolve_exe_dir();
    let app_dir = resolve_app_dir();
    match args.first().map(String::as_str) {
        Some("--version") => {
            println!("{}", read_pac_version(&app_dir));
            Ok(0)
        }
        Some("--self-check") => {
            let msg = self_check(exe_dir.as_deref(), &app_dir)?;
            println!("{msg}");
            Ok(0)
        }
        Some("--hold") => {
            let ready = args
                .get(1)
                .ok_or_else(|| "usage: auto-store --hold <ready_file> <stop_file>".to_string())?;
            let stop = args
                .get(2)
                .ok_or_else(|| "usage: auto-store --hold <ready_file> <stop_file>".to_string())?;
            let msg = run_hold(&app_dir, Path::new(ready), Path::new(stop))?;
            println!("{msg}");
            Ok(0)
        }
        Some("-h") | Some("--help") => {
            print_help();
            Ok(0)
        }
        Some(other) => Err(format!("unknown argument `{other}`; run with --help")),
        None => launch_desktop(exe_dir.as_deref(), &app_dir),
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let code = match run(&args) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("auto-store: {err}");
            1
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "auto-store-launcher-test-{label}-{}-{}",
            std::process::id(),
            &generate_cred_hex()[..8]
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_version_from_pac_at_and_falls_back() {
        let sample = "name: \"auto-store\"\nversion: \"0.2.3\"\n";
        assert_eq!(parse_pac_version_text(sample).as_deref(), Some("0.2.3"));
        assert_eq!(parse_pac_version_text("name: \"auto-store\"\n"), None);

        let dir = make_temp_dir("ver");
        assert_eq!(read_pac_version(&dir), env!("CARGO_PKG_VERSION"));
        fs::write(dir.join("pac.at"), sample).unwrap();
        assert_eq!(read_pac_version(&dir), "0.2.3");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn generates_unique_32_hex_credentials() {
        let a = generate_cred_hex();
        let b = generate_cred_hex();
        assert_eq!(a.len(), 32);
        assert_eq!(b.len(), 32);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert!(b.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn builds_ephemeral_policy_json_with_expected_ops() {
        let cred = "0123456789abcdef0123456789abcdef";
        let raw = build_policy_json(cred);
        assert!(raw.contains(&format!("\"cred\":\"{cred}\"")));
        assert!(raw.contains("\"principal\":\"auto-store-desktop\""));
        for op in POLICY_OPS {
            assert!(raw.contains(&format!("\"{op}\"")), "missing op {op}");
        }
    }

    #[test]
    fn self_check_validates_complete_and_incomplete_bundles() {
        let dir = make_temp_dir("check");
        assert!(self_check(Some(&dir), &dir).is_err());

        fs::create_dir_all(dir.join("src/front")).unwrap();
        fs::create_dir_all(dir.join("src/back")).unwrap();
        fs::create_dir_all(dir.join("vendor/themes")).unwrap();
        fs::write(dir.join("pac.at"), "name: \"auto-store\"\nversion: \"0.1.9\"\n").unwrap();
        fs::write(dir.join(exe_file("auto-store-bridge")), b"stub").unwrap();
        fs::write(dir.join("src/front/app.at"), b"// front").unwrap();
        fs::write(dir.join("src/back/api.at"), b"// back").unwrap();
        fs::write(dir.join("vendor/themes/themes.at"), b"// themes").unwrap();
        assert_eq!(self_check(Some(&dir), &dir).as_deref(), Ok("ok 0.1.9"));

        fs::remove_file(dir.join("vendor/themes/themes.at")).unwrap();
        assert!(self_check(Some(&dir), &dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn picks_non_default_free_port() {
        let port = pick_free_port().unwrap();
        assert_ne!(port, 0);
        assert_ne!(port, FORBIDDEN_DEFAULT_PORT);
    }
}
