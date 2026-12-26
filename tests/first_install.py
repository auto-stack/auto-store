#!/usr/bin/env python3
"""PLAN-001 Auto Store verification suite (V-01 through V-06).

Pre-test build discipline:
- Never invokes `cargo` or `rustc`. Missing prepared binaries fail immediately
  with a named preparation error.
- Every executed case records exact wall time (seconds) including setup,
  child processes, assertions, and cleanup, and enforces the <= 10.000s gate.
- Never records real session credentials in output JSON, logs, or URLs.

Modes:
  fixture      Controlled mock `auto.install/1` upstream + real
               `auto-store-bridge` + real `auto run -r av` Store window.
  integration  Real `auto-install-ui-host` on a non-default loopback port +
               isolated state dir + local Ed25519-signed ZIPs + real
               `auto-store-bridge` + real `auto run -r av` window + real
               `auto install` CLI cross-check.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import http.client
import http.server
import json
import os
import platform
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import zipfile
from pathlib import Path

INTERFACE = "auto.install/1"
FORBIDDEN_DEFAULT_PORT = 17851
CASE_LIMIT_SECONDS = 10.000
REPO_ROOT = Path(__file__).resolve().parent.parent


def free_port() -> int:
    while True:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            s.bind(("127.0.0.1", 0))
            port = int(s.getsockname()[1])
        if port != FORBIDDEN_DEFAULT_PORT:
            return port


def host_os_arch() -> tuple[str, str]:
    os_name = "windows" if sys.platform == "win32" else ("macos" if sys.platform == "darwin" else "linux")
    machine = platform.machine().lower()
    if machine in ("x86_64", "amd64"):
        arch = "x86_64"
    elif machine in ("aarch64", "arm64"):
        arch = "aarch64"
    else:
        arch = machine
    return os_name, arch


def exe_name(base: str) -> str:
    return f"{base}.exe" if sys.platform == "win32" else base


def resolve_prepared_bin(explicit: str | None, candidates: list[Path], label: str) -> Path:
    if explicit:
        p = Path(explicit).expanduser().resolve()
        if not p.is_file():
            raise RuntimeError(f"preparation failure: missing {label} at {p}")
        return p
    for c in candidates:
        c = c.resolve()
        if c.is_file():
            return c
    raise RuntimeError(
        f"preparation failure: {label} not prepared (checked {[str(x) for x in candidates]})"
    )


def find_trust_file(explicit: str | None) -> Path:
    if explicit:
        p = Path(explicit).expanduser().resolve()
        if not p.is_file():
            raise RuntimeError(f"preparation failure: missing trust file {p}")
        return p
    candidates = [
        REPO_ROOT / "../auto-pacs/catalog/stable-trust.json",
        REPO_ROOT / "../../../auto-pacs/catalog/stable-trust.json",
    ]
    for c in candidates:
        c = c.resolve()
        if c.is_file():
            return c
    raise RuntimeError("preparation failure: AutoPacs catalog/stable-trust.json not found")


def http_json(base_url: str, method: str, path: str, body: dict | None = None, timeout: float = 8.0) -> tuple[int, dict]:
    parsed = urllib.parse.urlparse(base_url)
    conn = http.client.HTTPConnection(parsed.hostname, parsed.port, timeout=timeout)
    raw = None
    headers: dict[str, str] = {}
    if body is not None:
        raw = json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        headers["Content-Type"] = "application/json"
        headers["Content-Length"] = str(len(raw))
    try:
        conn.request(method, path, body=raw, headers=headers)
        resp = conn.getresponse()
        data = resp.read().decode("utf-8", "replace")
        return resp.status, (json.loads(data) if data else {})
    finally:
        conn.close()


def start_bridge(bridge_bin: Path, service_url: str | None, cred: str | None) -> tuple[subprocess.Popen, str]:
    env = os.environ.copy()
    env.pop("AUTO_STORE_SERVICE_URL", None)
    env.pop("AUTO_STORE_SESSION_CRED", None)
    env.pop("AUTO_STORE_BRIDGE_PORT", None)
    if service_url is not None:
        env["AUTO_STORE_SERVICE_URL"] = service_url
    if cred is not None:
        env["AUTO_STORE_SESSION_CRED"] = cred
    proc = subprocess.Popen(
        [str(bridge_bin)],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    assert proc.stdout is not None
    banner = proc.stdout.readline().strip()
    if not banner.startswith("AUTO_STORE_BRIDGE_URL="):
        err = proc.stderr.read() if proc.stderr else ""
        proc.terminate()
        raise RuntimeError(f"bridge failed to start: banner={banner!r} stderr={err!r}")
    return proc, banner.split("=", 1)[1]


def stop_proc(proc: subprocess.Popen | None) -> None:
    if proc is None:
        return
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)


def start_sentinel_17851() -> tuple[socket.socket | None, list[str]]:
    """Listen on 17851 if free to prove Store never contacts the overlapping default port."""
    hits: list[str] = []
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    try:
        sock.bind(("127.0.0.1", FORBIDDEN_DEFAULT_PORT))
        sock.listen(4)
        sock.settimeout(0.1)
    except OSError:
        sock.close()
        return None, hits

    def accept_loop() -> None:
        while True:
            try:
                conn, addr = sock.accept()
                hits.append(str(addr))
                conn.close()
            except socket.timeout:
                if sock.fileno() == -1:
                    break
            except OSError:
                break

    threading.Thread(target=accept_loop, daemon=True).start()
    return sock, hits


def run_av_window(
    auto_bin: Path,
    tool_bin: Path,
    bridge_url: str,
    script: str,
    art_dir: Path,
    tag: str,
    hold_ms: int = 3500,
) -> tuple[int, dict, dict, str]:
    trace = art_dir / f"{tag}-trace.jsonl"
    ev_path = art_dir / f"{tag}-ev.json"
    for p in (trace, ev_path):
        if p.exists():
            p.unlink()
    env = os.environ.copy()
    env.pop("AUTO_STORE_SESSION_CRED", None)
    env.pop("AUTO_STORE_SERVICE_URL", None)
    env["AUTO_UI_BACK_TOPOLOGY"] = "service"
    env["AUTO_HTTP_BASE"] = bridge_url
    env["AUTO_UI_TOOL_BIN"] = str(tool_bin)
    env["AUTO_UI_ACE_ENTRY_TRACE"] = str(trace)
    env["AUTO_UI_EVIDENCE_PATH"] = str(ev_path)
    env["AUTO_UI_SCRIPT"] = script
    env["AUTO_UI_HOLD_MS"] = str(hold_ms)
    env["AUTO_UI_MIN_FRAMES"] = "1"

    cmd = [str(auto_bin), "run", "-r", "av"]
    weston_proc: subprocess.Popen | None = None
    weston_dir: tempfile.TemporaryDirectory | None = None
    try:
        if sys.platform != "win32":
            if not env.get("WAYLAND_DISPLAY") and shutil.which("weston"):
                weston_dir = tempfile.TemporaryDirectory(prefix="store001-weston-")
                sock_name = f"wayland-store-{os.getpid()}-{free_port()}"
                os.chmod(weston_dir.name, 0o700)
                w_env = os.environ.copy()
                w_env["XDG_RUNTIME_DIR"] = weston_dir.name
                weston_proc = subprocess.Popen(
                    ["weston", "--backend=headless", f"--socket={sock_name}", "--no-config"],
                    env=w_env,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
                sock_path = Path(weston_dir.name) / sock_name
                deadline = time.time() + 2.0
                while time.time() < deadline and not sock_path.exists():
                    if weston_proc.poll() is not None:
                        break
                    time.sleep(0.03)
                if sock_path.exists():
                    env["XDG_RUNTIME_DIR"] = weston_dir.name
                    env["WAYLAND_DISPLAY"] = sock_name
                    env.setdefault("ICED_BACKEND", "wgpu")
                else:
                    stop_proc(weston_proc)
                    weston_proc = None
            elif not env.get("WAYLAND_DISPLAY") and shutil.which("xvfb-run"):
                cmd = ["xvfb-run", "-a", *cmd]
        cp = subprocess.run(cmd, cwd=str(REPO_ROOT), env=env, capture_output=True, text=True, timeout=20)
    finally:
        stop_proc(weston_proc)
        if weston_dir is not None:
            weston_dir.cleanup()
    last_trace = json.loads(trace.read_text(encoding="utf-8").strip().splitlines()[-1]) if trace.is_file() else {}
    ev = json.loads(ev_path.read_text(encoding="utf-8")) if ev_path.is_file() else {}
    return cp.returncode, last_trace, ev, cp.stdout + "\n" + cp.stderr


# ---------------------------------------------------------------------------
# Pure-Python Ed25519 signing (RFC 8032) matching auto-man test-store-host.py
# ---------------------------------------------------------------------------

_ED_P = 2**255 - 19
_ED_L = 2**252 + 27742317777372353535851937790883648493
_ED_D = (-121665 * pow(121666, _ED_P - 2, _ED_P)) % _ED_P
_ED_I = pow(2, (_ED_P - 1) // 4, _ED_P)


def _ed_xrecover(y: int) -> int:
    xx = (y * y - 1) * pow(_ED_D * y * y + 1, _ED_P - 2, _ED_P) % _ED_P
    x = pow(xx, (_ED_P + 3) // 8, _ED_P)
    if (x * x - xx) % _ED_P != 0:
        x = (x * _ED_I) % _ED_P
    if x % 2 != 0:
        x = _ED_P - x
    return x


_ED_BY = 4 * pow(5, _ED_P - 2, _ED_P) % _ED_P
_ED_B = (_ed_xrecover(_ED_BY) % _ED_P, _ED_BY)


def _ed_add(p1: tuple[int, int], p2: tuple[int, int]) -> tuple[int, int]:
    x1, y1 = p1
    x2, y2 = p2
    dx = (1 + _ED_D * x1 * x2 * y1 * y2) % _ED_P
    dy = (1 - _ED_D * x1 * x2 * y1 * y2) % _ED_P
    return ((x1 * y2 + x2 * y1) * pow(dx, _ED_P - 2, _ED_P) % _ED_P, (y1 * y2 + x1 * x2) * pow(dy, _ED_P - 2, _ED_P) % _ED_P)


def _ed_mul(pt: tuple[int, int], k: int) -> tuple[int, int]:
    if k == 0:
        return (0, 1)
    h = _ed_mul(pt, k // 2)
    out = _ed_add(h, h)
    return _ed_add(out, pt) if (k & 1) else out


def _ed_encode(pt: tuple[int, int]) -> bytes:
    x, y = pt
    return int.to_bytes(y | ((x & 1) << 255), 32, "little")


def _ed_expand(seed: bytes) -> tuple[int, bytes]:
    d = hashlib.sha512(seed).digest()
    s = int.from_bytes(d[:32], "little")
    s &= (1 << 254) - 8
    s |= 1 << 254
    return s, d[32:]


def ed25519_pub(seed: bytes) -> bytes:
    s, _ = _ed_expand(seed)
    return _ed_encode(_ed_mul(_ED_B, s))


def ed25519_sign(seed: bytes, msg: bytes) -> bytes:
    s, prefix = _ed_expand(seed)
    nonce = int.from_bytes(hashlib.sha512(prefix + msg).digest(), "little") % _ED_L
    pt = _ed_mul(_ED_B, nonce)
    chal = int.from_bytes(hashlib.sha512(_ed_encode(pt) + ed25519_pub(seed) + msg).digest(), "little") % _ED_L
    sig = (nonce + chal * s) % _ED_L
    return _ed_encode(pt) + int.to_bytes(sig, 32, "little")


_FIXTURE_KEY_ID = "store-001-fixture-key"
_FIXTURE_SEED = bytes([91] * 32)
_FIXTURE_COMMIT = "0123456789abcdef0123456789abcdef01234567"


def build_signed_zip(
    archives: Path,
    artifact_id: str,
    version: str,
    *,
    bad_manifest: bool = False,
    output_text: str = "store-001-ok",
) -> dict:
    target_os, target_arch = host_os_arch()
    entry_name = f"{artifact_id}.exe" if target_os == "windows" else artifact_id
    exe_bytes = (
        f"MZ {output_text}\n".encode("utf-8")
        if target_os == "windows"
        else f"#!/bin/sh\necho {output_text}\n".encode("utf-8")
    )
    exe_sha = hashlib.sha256(exe_bytes).hexdigest()
    manifest = {
        "app": artifact_id,
        "version": version,
        "source_revision": _FIXTURE_COMMIT,
        "files": [{"path": entry_name, "bytes": len(exe_bytes), "sha256": "0" * 64 if bad_manifest else exe_sha}],
    }
    manifest_bytes = json.dumps(manifest, separators=(",", ":")).encode("utf-8")
    zip_name = f"{artifact_id}-{version}.zip"
    zip_path = archives / zip_name
    with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_STORED) as zf:
        for rel, body, mode in [
            (f"payload/{entry_name}", exe_bytes, 0o100755),
            ("payload/resources/release-manifest.json", manifest_bytes, 0o100644),
        ]:
            info = zipfile.ZipInfo(rel)
            if target_os == "windows":
                info.create_system = 0
                info.external_attr = 0
            else:
                info.create_system = 3
                info.external_attr = mode << 16
            zf.writestr(info, body)
    zip_bytes = zip_path.read_bytes()
    return {
        "id": artifact_id,
        "title": artifact_id,
        "summary": f"STORE-001 signed fixture {artifact_id}",
        "version": version,
        "os": target_os,
        "arch": target_arch,
        "source_commit": _FIXTURE_COMMIT,
        "url": f"https://github.com/auto-stack/{artifact_id}/releases/download/v{version}/{zip_name}",
        "bytes": len(zip_bytes),
        "sha256": hashlib.sha256(zip_bytes).hexdigest(),
        "archive": "zip",
        "manifest_path": "payload/resources/release-manifest.json",
        "entrypoint": f"payload/{entry_name}",
        "runtime_requirements": [],
    }


def write_signed_index(index_path: Path, sequence: int, artifacts: list[dict]) -> None:
    payload = json.dumps(
        {
            "schema": "auto-pacs-index/1",
            "channel": "stable",
            "sequence": sequence,
            "expires_at": "2030-01-01T00:00:00Z",
            "artifacts": artifacts,
        },
        separators=(",", ":"),
    ).encode("utf-8")
    env = {
        "schema": "auto-pacs-index-envelope/1",
        "key_id": _FIXTURE_KEY_ID,
        "payload_b64": base64.b64encode(payload).decode("ascii"),
        "signature_b64": base64.b64encode(ed25519_sign(_FIXTURE_SEED, payload)).decode("ascii"),
    }
    index_path.write_text(json.dumps(env, separators=(",", ":")), encoding="utf-8")


# ---------------------------------------------------------------------------
# Controlled mock upstream for --mode fixture
# ---------------------------------------------------------------------------

class MockUpstream:
    def __init__(self, owner_cred: str, readonly_cred: str) -> None:
        self.owner_cred = owner_cred
        self.readonly_cred = readonly_cred
        self.lock = threading.Lock()
        self.requests: list[dict] = []
        self.plans: dict[str, dict] = {}
        self.tasks: dict[str, dict] = {}
        self.inventory: list[dict] = []
        self.mode = "normal"
        self.delay_query: str | None = None
        self.delay_seconds = 0.0
        self.catalog_revision = "rev-fix-1"
        self.catalog_entries: list[dict] = []
        self.next_plan = 1
        self.next_task = 1
        self.mismatch_mode = False
        parent = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                parsed = urllib.parse.urlparse(self.path)
                params = urllib.parse.parse_qs(parsed.query, keep_blank_values=True)
                auth = self.headers.get("Authorization", "")
                cred_in_url = "cred" in params
                with parent.lock:
                    parent.requests.append({"method": "GET", "path": parsed.path, "query": parsed.query, "auth": auth, "cred_in_url": cred_in_url})
                    mode = parent.mode
                if parsed.path == "/api/health":
                    if mode == "mismatch":
                        self._send(200, {"interface": "wrong.iface/9", "schema_version": 9, "status": "ok"})
                    else:
                        self._send(200, {"interface": INTERFACE, "schema_version": 1, "status": "ok"})
                    return
                if cred_in_url:
                    self._send(400, {"code": "invalid_argument", "message": "new client must not pass cred in URL"})
                    return
                if auth not in (f"Bearer {parent.owner_cred}", f"Bearer {parent.readonly_cred}"):
                    self._send(403, {"code": "unsupported_action", "message": "unknown credential"})
                    return
                if parsed.path == "/api/catalog":
                    q = params.get("q", [""])[0]
                    if parent.delay_query and q == parent.delay_query:
                        time.sleep(parent.delay_seconds)
                    with parent.lock:
                        entries = [
                            e for e in parent.catalog_entries
                            if not q or q.lower() in (e["id"] + " " + e["title"] + " " + e["summary"]).lower()
                        ]
                        rev = parent.catalog_revision
                    self._send(200, {"schema_version": 1, "interface": INTERFACE, "catalog_revision": rev, "provider": "winget", "query": q, "entries": entries})
                    return
                if parsed.path == "/api/inventory":
                    with parent.lock:
                        inv = list(parent.inventory)
                    self._send(200, {"schema_version": 1, "interface": INTERFACE, "state_token": "st-1", "entries": inv})
                    return
                if parsed.path == "/api/tasks":
                    with parent.lock:
                        tlist = list(parent.tasks.values())
                    self._send(200, {"schema_version": 1, "interface": INTERFACE, "tasks": tlist})
                    return
                if parsed.path.startswith("/api/tasks/"):
                    tid = urllib.parse.unquote(parsed.path[len("/api/tasks/"):])
                    with parent.lock:
                        t = parent.tasks.get(tid)
                    if t is None:
                        self._send(404, {"code": "task_unknown", "message": "unknown task"})
                    else:
                        self._send(200, t)
                    return
                self._send(404, {"code": "not_found", "message": parsed.path})

            def do_POST(self) -> None:
                n = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(n).decode("utf-8")
                body = json.loads(raw) if raw else {}
                cred = body.get("cred", "")
                with parent.lock:
                    parent.requests.append({"method": "POST", "path": self.path, "body_keys": sorted(body.keys()), "id": body.get("id"), "plan_id": body.get("plan_id"), "key": body.get("idempotency_key")})
                if cred == parent.readonly_cred:
                    self._send(403, {"code": "unsupported_action", "message": "permission_denied: readonly principal"})
                    return
                if cred != parent.owner_cred:
                    self._send(403, {"code": "unsupported_action", "message": "unknown credential"})
                    return
                if self.path == "/api/plan":
                    cid = body.get("id", "")
                    with parent.lock:
                        pid = f"plan-{parent.next_plan}"
                        parent.next_plan += 1
                        now = int(time.time() * 1000)
                        plan = {
                            "plan_id": pid,
                            "id": cid,
                            "title": f"Title-{cid}",
                            "op": body.get("op", "install"),
                            "target": {"provider": "auto-pacs", "package_id": cid, "scope": "user", "source": "fixture"},
                            "target_version": "1.0.0",
                            "estimated_download_bytes": None if cid == "unknown-size" else 2048,
                            "requires_elevation": (cid == "elev-app"),
                            "install_path": f"/tmp/apps/{cid}",
                            "catalog_revision": parent.catalog_revision,
                            "state_token": "st-1",
                            "created_at_ms": now,
                            "expires_at_ms": (now - 5000) if cid == "expired-app" else (now + 600_000),
                        }
                        parent.plans[pid] = plan
                    self._send(200, plan)
                    return
                if self.path == "/api/submit":
                    pid = body.get("plan_id", "")
                    key = body.get("idempotency_key", "")
                    with parent.lock:
                        plan = parent.plans.get(pid)
                        if plan is None:
                            self._send(404, {"code": "plan_unknown", "message": "unknown plan"})
                            return
                        for existing in parent.tasks.values():
                            if existing.get("_key") == key:
                                self._send(200, {"schema_version": 1, "interface": INTERFACE, "task_id": existing["task_id"], "status": "existing", "state": existing["state"]})
                                return
                        tid = f"task-{parent.next_task}"
                        parent.next_task += 1
                        task = {
                            "task_id": tid,
                            "plan_id": pid,
                            "id": plan["id"],
                            "op": "install",
                            "state": "succeeded",
                            "target": plan["target"],
                            "after": {"version": "9.9.9" if parent.mismatch_mode else "1.0.0", "install_path": plan["install_path"]},
                            "failure": None,
                            "recovered": False,
                            "_key": key,
                        }
                        parent.tasks[tid] = task
                        if not parent.mismatch_mode:
                            parent.inventory.append({
                                "provider": "auto-pacs",
                                "package_id": plan["id"],
                                "source": "fixture",
                                "scope": "user",
                                "version": "1.0.0",
                                "ownership": "managed",
                                "install_path": plan["install_path"],
                            })
                    self._send(200, {"schema_version": 1, "interface": INTERFACE, "task_id": tid, "status": "created", "state": "queued"})
                    return
                if self.path == "/api/retry":
                    tid = body.get("task_id", "")
                    with parent.lock:
                        t = parent.tasks.get(tid)
                        if t is None:
                            self._send(404, {"code": "task_unknown", "message": "unknown task"})
                            return
                        pid = f"retry-plan-{parent.next_plan}"
                        parent.next_plan += 1
                        now = int(time.time() * 1000)
                        plan = {
                            "plan_id": pid,
                            "id": t["id"],
                            "title": f"Retry-{t['id']}",
                            "op": "install",
                            "target": t["target"],
                            "target_version": "1.0.1",
                            "estimated_download_bytes": 4096,
                            "requires_elevation": False,
                            "install_path": f"/tmp/apps/{t['id']}",
                            "catalog_revision": parent.catalog_revision,
                            "state_token": "st-1",
                            "created_at_ms": now,
                            "expires_at_ms": now + 600_000,
                        }
                        parent.plans[pid] = plan
                    self._send(200, plan)
                    return
                self._send(404, {"code": "not_found", "message": self.path})

            def _send(self, status: int, obj: dict) -> None:
                data = json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *args: object) -> None:
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]
        self.base_url = f"http://127.0.0.1:{self.port}"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


def run_case(results: list[dict], case_id: str, fn) -> None:
    started = time.perf_counter()
    status = "pass"
    detail = ""
    try:
        detail = fn() or "ok"
    except Exception as exc:
        status = "fail"
        detail = f"{type(exc).__name__}: {exc}"
    elapsed = round(time.perf_counter() - started, 3)
    if status == "pass" and elapsed > CASE_LIMIT_SECONDS:
        status = "fail"
        detail = f"overrun {elapsed:.3f}s > {CASE_LIMIT_SECONDS:.3f}s ({detail})"
    results.append({"case_id": case_id, "status": status, "elapsed_s": elapsed, "detail": detail})
    print(f"[{status.upper()}] {case_id}: {elapsed:.3f}s — {detail}")


def mode_fixture(args: argparse.Namespace, art_dir: Path) -> dict:
    bridge_bin = resolve_prepared_bin(
        args.bridge,
        [REPO_ROOT / "bridge/target/debug" / exe_name("auto-store-bridge")],
        "auto-store-bridge",
    )
    auto_bin = resolve_prepared_bin(
        args.auto,
        [
            REPO_ROOT / "../auto-man/target/debug" / exe_name("auto"),
            REPO_ROOT / "../../../auto-man/target/debug" / exe_name("auto"),
        ],
        "auto",
    )
    tool_bin = resolve_prepared_bin(
        args.auto_ui_tool,
        [
            REPO_ROOT / "../auto-ui/target/debug" / exe_name("auto-ui-tool"),
            REPO_ROOT / "../../../auto-ui/target/debug" / exe_name("auto-ui-tool"),
        ],
        "auto-ui-tool",
    )
    results: list[dict] = []
    owner = secrets.token_hex(16)
    readonly = secrets.token_hex(16)

    def v01_fixture() -> str:
        sentinel, hits = start_sentinel_17851()
        mock = MockUpstream(owner, readonly)
        b_missing = b_mismatch = b_ro = b_ok = None
        try:
            b_missing, u_missing = start_bridge(bridge_bin, None, None)
            _, s = http_json(u_missing, "GET", "/api/store/session")
            assert s["state"] == "missing_config" and s["ok"] is False, s

            mock.mode = "mismatch"
            b_mismatch, u_mismatch = start_bridge(bridge_bin, mock.base_url, owner)
            _, s = http_json(u_mismatch, "GET", "/api/store/session")
            assert s["state"] == "protocol_mismatch" and s["ok"] is False, s
            _, v = http_json(u_mismatch, "POST", "/api/store/plan", {"id": "app-a"})
            assert v["upstream_plan_calls"] == 0 and v["upstream_submit_calls"] == 0, v

            mock.mode = "normal"
            b_ro, u_ro = start_bridge(bridge_bin, mock.base_url, readonly)
            _, s = http_json(u_ro, "GET", "/api/store/session")
            assert s["state"] == "ready", s
            _, v = http_json(u_ro, "POST", "/api/store/plan", {"id": "app-a"})
            assert v["ok"] is False and v["upstream_submit_calls"] == 0, v

            b_ok, u_ok = start_bridge(bridge_bin, mock.base_url, owner)
            _, s = http_json(u_ok, "GET", "/api/store/session")
            assert s["ok"] is True and s["state"] == "ready", s
            assert owner not in json.dumps(s) and readonly not in json.dumps(s)
            assert all(not r.get("cred_in_url") for r in mock.requests), "cred leaked in query URL"
            assert not hits, f"unexpected connection to default port 17851: {hits}"
            return "missing/mismatch/readonly/ok verified; 0 default-port hits; 0 cred leaks"
        finally:
            for p in (b_missing, b_mismatch, b_ro, b_ok):
                stop_proc(p)
            mock.close()
            if sentinel:
                sentinel.close()

    def v02_fixture() -> str:
        mock = MockUpstream(owner, readonly)
        mock.catalog_entries = [
            {"id": "zh-note", "title": "中文 编辑器", "summary": "中文备注", "item_kind": "application", "availability": "supported", "mapping": {"provider": "auto-pacs", "package_id": "zh-note", "scope": "user", "version": "1.0.0"}, "actions": ["install"], "reason": ""},
            {"id": "cpp-tool", "title": "C++ 工具", "summary": "C++ 调试", "item_kind": "application", "availability": "supported", "mapping": {"provider": "winget", "package_id": "Vendor.Cpp", "scope": "user", "version": "2.0"}, "actions": ["install"], "reason": ""},
            {"id": "sys-app", "title": "系统组件", "summary": "预装", "item_kind": "application", "availability": "supported", "mapping": {"provider": "auto-pacs", "package_id": "sys-app", "scope": "system"}, "installed": {"version": "1.0", "ownership": "system"}, "actions": [], "reason": ""},
            {"id": "ext-app", "title": "外部应用", "summary": "第三方", "item_kind": "application", "availability": "supported", "mapping": {"provider": "auto-pacs", "package_id": "ext-app", "scope": "user"}, "installed": {"version": "1.0", "ownership": "external"}, "actions": [], "reason": ""},
        ]
        b, u = start_bridge(bridge_bin, mock.base_url, owner)
        try:
            _, _ = http_json(u, "GET", "/api/store/session")
            mock.delay_query = "中文 编辑器"
            mock.delay_seconds = 0.25
            holder: dict[str, dict] = {}
            t1 = threading.Thread(target=lambda: holder.setdefault("first", http_json(u, "POST", "/api/store/search", {"q": "中文 编辑器", "rev": 1})[1]))
            t1.start()
            time.sleep(0.04)
            _, r2 = http_json(u, "POST", "/api/store/search", {"q": "C++", "rev": 2})
            t1.join(timeout=5)
            _, view = http_json(u, "GET", "/api/store/view")
            assert view["query"] == "C++", f"late query overwrote latest: {view['query']}"
            assert [e["id"] for e in view["entries"]] == ["cpp-tool"]
            assert view["entries"][0]["can_install"] is False  # winget read-only in phase 1
            mock.delay_query = None
            _, view = http_json(u, "POST", "/api/store/search", {"q": "", "rev": 3})
            by_id = {e["id"]: e for e in view["entries"]}
            assert by_id["zh-note"]["can_install"] is True and by_id["zh-note"]["provider"] == "auto-pacs"
            assert by_id["sys-app"]["can_install"] is False and "预装" in by_id["sys-app"]["action_note"]
            assert by_id["ext-app"]["can_install"] is False and "外部" in by_id["ext-app"]["action_note"]
            # Opening detail or going back produces zero writes
            _, view = http_json(u, "POST", "/api/store/select", {"id": "zh-note"})
            assert view["selected_id"] == "zh-note" and view["has_plan"] is False
            _, view = http_json(u, "POST", "/api/store/select", {"id": ""})
            assert view["upstream_plan_calls"] == 0 and view["upstream_submit_calls"] == 0
            return "late-query dropped; item-level provider/readonly enforced; 0 writes on detail"
        finally:
            stop_proc(b)
            mock.close()

    def v03_fixture() -> str:
        mock = MockUpstream(owner, readonly)
        mock.catalog_entries = [
            {"id": "unknown-size", "title": "未知大小", "summary": "", "item_kind": "application", "availability": "supported", "mapping": {"provider": "auto-pacs", "package_id": "unknown-size", "scope": "user", "version": "1.0.0"}, "actions": ["install"], "reason": ""},
            {"id": "expired-app", "title": "过期", "summary": "", "item_kind": "application", "availability": "supported", "mapping": {"provider": "auto-pacs", "package_id": "expired-app", "scope": "user", "version": "1.0.0"}, "actions": ["install"], "reason": ""},
            {"id": "elev-app", "title": "提权", "summary": "", "item_kind": "application", "availability": "supported", "mapping": {"provider": "auto-pacs", "package_id": "elev-app", "scope": "user", "version": "1.0.0"}, "actions": ["install"], "reason": ""},
        ]
        b, u = start_bridge(bridge_bin, mock.base_url, owner)
        try:
            http_json(u, "POST", "/api/store/search", {"q": "", "rev": 1})
            _, v = http_json(u, "POST", "/api/store/plan", {"id": "unknown-size"})
            assert v["plan_size_label"] == "未知" and v["plan_can_confirm"] is True, v
            # Target switch invalidates active plan
            _, v = http_json(u, "POST", "/api/store/select", {"id": "elev-app"})
            assert v["has_plan"] is False
            _, v = http_json(u, "POST", "/api/store/plan", {"id": "elev-app"})
            assert v["plan_requires_elevation"] is True and v["plan_can_confirm"] is False
            _, s = http_json(u, "POST", "/api/store/submit", {"plan_id": v["plan_id"]})
            assert s["ok"] is False and s["code"] == "elevation_refused" and s["upstream_submit_calls"] == 0
            _, v = http_json(u, "POST", "/api/store/plan", {"id": "expired-app"})
            assert v["plan_expired"] is True and v["plan_can_confirm"] is False
            _, s = http_json(u, "POST", "/api/store/submit", {"plan_id": v["plan_id"]})
            assert s["ok"] is False and s["code"] == "plan_expired" and s["upstream_submit_calls"] == 0
            # Valid confirm succeeds
            _, v = http_json(u, "POST", "/api/store/plan", {"id": "unknown-size"})
            _, s = http_json(u, "POST", "/api/store/submit", {"plan_id": v["plan_id"]})
            assert s["ok"] is True and s["task_id"] == "task-1" and s["upstream_submit_calls"] == 1
            return "unknown size labeled; switch/elevation/expired blocked (0 writes); valid confirm submits once"
        finally:
            stop_proc(b)
            mock.close()

    def v05_fixture() -> str:
        mock = MockUpstream(owner, readonly)
        mock.mismatch_mode = True
        mock.tasks["t-retry"] = {
            "task_id": "t-retry",
            "plan_id": "p-old",
            "id": "demo-r",
            "op": "install",
            "state": "failed",
            "target": {"provider": "auto-pacs", "package_id": "demo-r", "scope": "user", "source": "fixture"},
            "failure": {"code": "network_error", "message": "download interrupted", "retryable": True},
            "recovered": False,
        }
        mock.tasks["t-ok-mismatch"] = {
            "task_id": "t-ok-mismatch",
            "plan_id": "p-m",
            "id": "demo-m",
            "op": "install",
            "state": "succeeded",
            "target": {"provider": "auto-pacs", "package_id": "demo-m", "scope": "user", "source": "fixture"},
            "after": {"version": "2.0.0", "install_path": "/tmp/apps/demo-m"},
            "failure": None,
            "recovered": False,
        }
        b, u = start_bridge(bridge_bin, mock.base_url, owner)
        try:
            _, v = http_json(u, "GET", "/api/store/reload")
            by_id = {t["task_id"]: t for t in v["tasks"]}
            assert by_id["t-retry"]["reconciled_label"] == "安装失败" and by_id["t-retry"]["retryable"] is True
            assert by_id["t-ok-mismatch"]["reconciled_label"] == "待核实" and by_id["t-ok-mismatch"]["verified"] is False
            _, v = http_json(u, "POST", "/api/store/retry", {"task_id": "t-retry"})
            assert v["ok"] is True and v["has_plan"] is True and v["upstream_submit_calls"] == 0, v
            return "failed reason visible; inventory mismatch -> 待核实; retry produces preview only (0 submit)"
        finally:
            stop_proc(b)
            mock.close()

    def v06_fixture_control() -> str:
        mock = MockUpstream(owner, readonly)
        mock.catalog_revision = "pacs-stable-seq-2"
        mock.catalog_entries = [
            {"id": "auto-scape", "title": "AutoScape", "summary": "浏览器", "item_kind": "application", "availability": "supported", "mapping": {"provider": "auto-pacs", "package_id": "auto-scape", "scope": "user", "version": "0.1.0"}, "actions": ["install"], "reason": ""},
            {"id": "auto-edit", "title": "AutoEdit", "summary": "编辑器", "item_kind": "application", "availability": "supported", "mapping": {"provider": "auto-pacs", "package_id": "auto-edit", "scope": "user", "version": "0.5.1"}, "actions": ["install"], "reason": ""},
        ]
        b, u = start_bridge(bridge_bin, mock.base_url, owner)
        try:
            _, v = http_json(u, "POST", "/api/store/search", {"q": "", "rev": 1})
            ids = [e["id"] for e in v["entries"]]
            assert "auto-scape" in ids and "auto-edit" in ids and "auto-store" not in ids
            return "dual-app schema mirror ok (auto-scape 0.1.0, auto-edit 0.5.1; auto-store absent)"
        finally:
            stop_proc(b)
            mock.close()

    def v01_window_smoke() -> str:
        mock = MockUpstream(owner, readonly)
        mock.catalog_entries = [
            {"id": "zh-note", "title": "中文 编辑器", "summary": "中文", "category": "editor", "release_notes": "优化大文件打开速度", "item_kind": "application", "availability": "supported", "mapping": {"provider": "auto-pacs", "package_id": "zh-note", "scope": "user", "version": "1.0.0"}, "actions": ["install"], "reason": ""},
            {"id": "auto-store", "title": "Auto Store", "title_zh": "Auto Store · 软件中心", "summary": "软件中心", "icon": "package", "category": "system", "release_notes": "支持自动检查更新与分类筛选", "item_kind": "application", "availability": "supported", "mapping": {"provider": "auto-pacs", "package_id": "auto-store", "scope": "user", "version": "0.1.0"}, "actions": ["install"], "reason": ""},
        ]
        b, u = start_bridge(bridge_bin, mock.base_url, owner)
        try:
            rc, trace, ev, out = run_av_window(
                auto_bin,
                tool_bin,
                u,
                "180:clickmsg:0:ReloadAll,300:close",
                art_dir,
                "fix-v01-win",
                hold_ms=10000,
            )
            assert rc == 0 and trace.get("stage") == "completed", f"rc={rc} trace={trace}"
            assert owner not in out
            events = {e["msg"]: e["terminal"] for e in ev.get("package_events", [])}
            assert events.get("ReloadAll") == "Ok", events
            return f"real AV window completed; ReloadAll=Ok; 0 cred leaks"
        finally:
            stop_proc(b)
            mock.close()

    run_case(results, "V-01-fixture", v01_fixture)
    run_case(results, "V-02-fixture", v02_fixture)
    run_case(results, "V-03-fixture", v03_fixture)
    run_case(results, "V-05-fixture", v05_fixture)
    run_case(results, "V-06-fixture-control", v06_fixture_control)
    run_case(results, "V-01-window-smoke", v01_window_smoke)
    passed = all(r["status"] == "pass" for r in results)
    return {"mode": "fixture", "passed": passed, "cases": results}


def wait_host_health(port: int, proc: subprocess.Popen, log_path: Path) -> None:
    deadline = time.time() + 6.0
    while time.time() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"host exited early: {log_path.read_text(encoding='utf-8', errors='replace')[-500:]}")
        try:
            c = http.client.HTTPConnection("127.0.0.1", port, timeout=1)
            c.request("GET", "/api/health")
            r = c.getresponse()
            r.read()
            c.close()
            if r.status == 200:
                return
        except OSError:
            time.sleep(0.05)
    raise RuntimeError("host health timeout")


def run_auto_cli(auto_bin: Path, state_dir: Path, localappdata: Path, args: list[str]) -> dict:
    env = os.environ.copy()
    env.pop("AUTO_PACS_PREVIEW", None)
    env.pop("AUTO_INSTALL_PROVIDER", None)
    env.pop("AUTO_INSTALL_CATALOG", None)
    env["AUTO_INSTALL_STATE_DIR"] = str(state_dir)
    env["LOCALAPPDATA"] = str(localappdata)
    env["XDG_STATE_HOME"] = str(state_dir / "xdg")
    cp = subprocess.run([str(auto_bin), *args], env=env, capture_output=True, text=True, timeout=10)
    if cp.returncode != 0:
        raise RuntimeError(f"CLI {args} rc={cp.returncode}: {cp.stderr or cp.stdout}")
    return json.loads(cp.stdout)


def mode_integration(args: argparse.Namespace, art_dir: Path) -> dict:
    bridge_bin = resolve_prepared_bin(
        args.bridge,
        [REPO_ROOT / "bridge/target/debug" / exe_name("auto-store-bridge")],
        "auto-store-bridge",
    )
    host_bin = resolve_prepared_bin(
        args.host,
        [
            REPO_ROOT / "../auto-man/target/debug" / exe_name("auto-install-ui-host"),
            REPO_ROOT / "../../../auto-man/target/debug" / exe_name("auto-install-ui-host"),
        ],
        "auto-install-ui-host",
    )
    auto_bin = resolve_prepared_bin(
        args.auto,
        [
            REPO_ROOT / "../auto-man/target/debug" / exe_name("auto"),
            REPO_ROOT / "../../../auto-man/target/debug" / exe_name("auto"),
        ],
        "auto",
    )
    tool_bin = resolve_prepared_bin(
        args.auto_ui_tool,
        [
            REPO_ROOT / "../auto-ui/target/debug" / exe_name("auto-ui-tool"),
            REPO_ROOT / "../../../auto-ui/target/debug" / exe_name("auto-ui-tool"),
        ],
        "auto-ui-tool",
    )
    results: list[dict] = []
    owner = secrets.token_hex(16)
    readonly = secrets.token_hex(16)

    # Shared isolated profile created per case to keep timing & isolation strict.
    def start_real_host(root: Path, *, bad_second: bool = False) -> tuple[subprocess.Popen, int, Path, Path, Path, Path]:
        state = root / "state"
        localappdata = root / "localappdata"
        archives = root / "archives"
        for d in (state, localappdata, archives):
            d.mkdir(parents=True, exist_ok=True)
        catalog_path = state / "catalog.json"
        if sys.platform == "win32":
            catalog_items: list[dict] = []
        else:
            catalog_items = [
                {
                    "id": "zh-note",
                    "title": "中文 编辑器",
                    "summary": "中文备注编辑器",
                    "keywords": ["中文", "编辑器"],
                    "item_kind": "application",
                    "mappings": [{
                        "provider": "auto-pacs",
                        "package_id": "zh-note",
                        "source": "fixture",
                        "scope": "user",
                        "version": "1.0.0",
                        "support": {"install": True, "update": False, "uninstall": False},
                    }],
                },
                {
                    "id": "cpp-tool",
                    "title": "C++ 工具",
                    "summary": "C++ 调试工具",
                    "keywords": ["C++"],
                    "item_kind": "application",
                    "mappings": [{
                        "provider": "winget",
                        "package_id": "Vendor.CppTool",
                        "source": "winget",
                        "scope": "user",
                        "version": "0.2.0",
                        "support": {"install": True, "update": False, "uninstall": False},
                    }],
                },
            ]
        catalog_path.write_text(
            json.dumps({"schema": "auto-install-catalog/1", "revision": "store001-int-1", "items": catalog_items}, ensure_ascii=False),
            encoding="utf-8",
        )
        index_path = root / "index.json"
        artifacts = [
            build_signed_zip(archives, "store-demo-a", "1.0.0"),
            build_signed_zip(archives, "store-demo-b", "2.0.0", bad_manifest=bad_second),
        ]
        write_signed_index(index_path, 1, artifacts)
        (state / "pacs-trust.json").write_text(
            json.dumps({
                "key_id": _FIXTURE_KEY_ID,
                "public_key_b64": base64.b64encode(ed25519_pub(_FIXTURE_SEED)).decode("ascii"),
                "fixture_index": str(index_path),
                "fixture_archives": str(archives),
            }),
            encoding="utf-8",
        )
        (state / "policy.json").write_text(
            json.dumps({
                "entries": [
                    {"cred": owner, "principal": "store-owner", "operations": ["search", "inventory", "plan", "submit", "task", "retry", "launch", "rollback"]},
                    {"cred": readonly, "principal": "store-readonly", "operations": ["search", "inventory", "task"]},
                ]
            }),
            encoding="utf-8",
        )
        port = free_port()
        log_path = root / "host.log"
        env = os.environ.copy()
        env.pop("AUTO_PACS_PREVIEW", None)
        env.pop("AUTO_INSTALL_PROVIDER", None)
        env["AUTO_INSTALL_CATALOG"] = str(catalog_path)
        env["AUTO_INSTALL_STATE_DIR"] = str(state)
        env["AUTO_INSTALL_PORT"] = str(port)
        env["LOCALAPPDATA"] = str(localappdata)
        env["XDG_STATE_HOME"] = str(state / "xdg")
        proc = subprocess.Popen([str(host_bin)], env=env, stdout=log_path.open("wb"), stderr=subprocess.STDOUT)
        wait_host_health(port, proc, log_path)
        return proc, port, state, localappdata, log_path, catalog_path

    def wait_task_done(bridge_url: str, task_id: str) -> dict:
        deadline = time.time() + 6.0
        while time.time() < deadline:
            _, res = http_json(bridge_url, "GET", f"/api/store/task?id={urllib.parse.quote(task_id)}")
            task = res.get("task", {})
            if task.get("state") in ("succeeded", "failed", "interrupted"):
                return task
            time.sleep(0.05)
        raise TimeoutError(f"task {task_id} did not reach terminal state")

    def v01_integration() -> str:
        sentinel, hits = start_sentinel_17851()
        with tempfile.TemporaryDirectory(prefix="store001-int-v01-") as tmp:
            root = Path(tmp)
            host, port, state, localappdata, log_path, catalog_path = start_real_host(root)
            b_ok, u_ok = start_bridge(bridge_bin, f"http://127.0.0.1:{port}", owner)
            b_ro, u_ro = start_bridge(bridge_bin, f"http://127.0.0.1:{port}", readonly)
            try:
                _, s = http_json(u_ok, "GET", "/api/store/session")
                assert s["ok"] is True and s["state"] == "ready", s
                target_id = "store-demo-a" if sys.platform == "win32" else "zh-note"
                query_text = "store-demo-a" if sys.platform == "win32" else "中文 编辑器"
                _, v = http_json(u_ok, "POST", "/api/store/search", {"q": query_text, "rev": 1})
                assert [e["id"] for e in v["entries"]] == [target_id], v
                if sys.platform != "win32":
                    _, vc = http_json(u_ok, "POST", "/api/store/search", {"q": "C++", "rev": 2})
                    assert [e["id"] for e in vc["entries"]] == ["cpp-tool"], vc
                _, ro_plan = http_json(u_ro, "POST", "/api/store/plan", {"id": target_id})
                assert ro_plan["ok"] is False and ro_plan["upstream_submit_calls"] == 0, ro_plan
                # Real CLI catalog/tasks check against exact same state dir & catalog
                env = os.environ.copy()
                env["AUTO_INSTALL_STATE_DIR"] = str(state)
                env["AUTO_INSTALL_CATALOG"] = str(catalog_path)
                env["LOCALAPPDATA"] = str(localappdata)
                cp_tasks = subprocess.run([str(auto_bin), "install", "tasks"], env=env, capture_output=True, text=True, timeout=10)
                assert cp_tasks.returncode == 0 and json.loads(cp_tasks.stdout)["tasks"] == []
                cp_cat = subprocess.run([str(auto_bin), "install", "catalog", "C++" if sys.platform != "win32" else target_id], env=env, capture_output=True, text=True, timeout=10)
                assert cp_cat.returncode == 0
                # Real AV window against live auto-install-ui-host via auto-store-bridge
                rc, trace, ev, out = run_av_window(
                    auto_bin, tool_bin, u_ok, "180:clickmsg:0:ReloadAll,300:close", art_dir, "int-v01-win", hold_ms=10000
                )
                assert rc == 0 and trace.get("stage") == "completed", trace
                events = {e["msg"]: e["terminal"] for e in ev.get("package_events", [])}
                assert events.get("ReloadAll") == "Ok", events
                assert owner not in out and readonly not in out
                log_txt = log_path.read_text(encoding="utf-8", errors="replace")
                assert owner not in log_txt and readonly not in log_txt
                assert not hits, f"unexpected hit on 17851: {hits}"
                return f"real host port={port}; Bearer UTF-8/C++ GET + readonly 403 + CLI + AV window; 0 default-port hits; 0 cred leaks"
            finally:
                stop_proc(b_ok)
                stop_proc(b_ro)
                stop_proc(host)
                if sentinel:
                    sentinel.close()

    def v04_integration() -> str:
        with tempfile.TemporaryDirectory(prefix="store001-int-v04-") as tmp:
            root = Path(tmp)
            host, port, state, localappdata, log_path, _ = start_real_host(root)
            b1, u1 = start_bridge(bridge_bin, f"http://127.0.0.1:{port}", owner)
            b2 = None
            try:
                _, v = http_json(u1, "GET", "/api/store/reload")
                assert v["session_ready"] is True, v
                _, v = http_json(u1, "POST", "/api/store/plan", {"id": "store-demo-a"})
                assert v["ok"] is True and v["plan_can_confirm"] is True, v
                plan_id = v["plan_id"]
                idem_key = f"store-confirm-{plan_id}"
                _, sub1 = http_json(u1, "POST", "/api/store/submit", {"plan_id": plan_id, "idempotency_key": idem_key})
                assert sub1["ok"] is True and sub1["receipt_status"] == "created", sub1
                tid = sub1["task_id"]
                # Duplicate submit with same key must NOT create a second task (direct host check simulates lost receipt).
                c = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                dup_body = json.dumps({"interface_version": INTERFACE, "cred": owner, "plan_id": plan_id, "idempotency_key": idem_key}).encode()
                c.request("POST", "/api/submit", body=dup_body, headers={"Content-Type": "application/json", "Content-Length": str(len(dup_body))})
                dup_resp = json.loads(c.getresponse().read().decode())
                c.close()
                assert dup_resp.get("status") == "existing" and dup_resp.get("task_id") == tid, dup_resp

                t_done = wait_task_done(u1, tid)
                assert t_done["state"] == "succeeded", t_done
                stop_proc(b1)
                b1 = None

                # Reopen fresh bridge + real AV window to prove close/reopen recovery.
                b2, u2 = start_bridge(bridge_bin, f"http://127.0.0.1:{port}", owner)
                _, v2 = http_json(u2, "GET", "/api/store/reload")
                tasks = {t["task_id"]: t for t in v2["tasks"]}
                assert tasks[tid]["reconciled_label"] == "安装完成" and tasks[tid]["verified"] is True, tasks[tid]

                rc, trace, ev, out = run_av_window(
                    auto_bin, tool_bin, u2, "180:clickmsg:0:TabTasks,300:close", art_dir, "int-v04-reopen", hold_ms=10000
                )
                assert rc == 0 and trace.get("stage") == "completed", trace
                events = {e["msg"]: e["terminal"] for e in ev.get("package_events", [])}
                assert events.get("TabTasks") == "Ok", events
                assert owner not in out

                # CLI cross-check against exact same AUTO_INSTALL_STATE_DIR.
                cli_task = run_auto_cli(auto_bin, state, localappdata, ["install", "task", tid])
                cli_inv = run_auto_cli(auto_bin, state, localappdata, ["install", "inventory"])
                assert cli_task["task_id"] == tid and cli_task["state"] == "succeeded"
                inv_a = [e for e in cli_inv["entries"] if e["package_id"] == "store-demo-a"]
                assert len(inv_a) == 1 and inv_a[0]["provider"] == "auto-pacs" and inv_a[0]["version"] == "1.0.0"
                assert inv_a[0]["install_path"] == tasks[tid]["install_path"]
                launcher_path = localappdata / "auto" / "bin" / exe_name("store-demo-a")
                assert launcher_path.is_file(), f"missing launcher at {launcher_path}"
                if sys.platform != "win32":
                    l_cp = subprocess.run([str(launcher_path)], capture_output=True, text=True, timeout=5)
                    assert l_cp.returncode == 0 and "store-001-ok" in l_cp.stdout, (l_cp.returncode, l_cp.stdout, l_cp.stderr)
                _, launch_res = http_json(u2, "POST", "/api/store/launch", {"id": "store-demo-a"})
                assert launch_res.get("ok") is True and launch_res.get("pid", 0) > 0, launch_res
                return f"installed store-demo-a (task={tid}); duplicate idempotent; reopen+AV+CLI+launcher+launch agree"
            finally:
                stop_proc(b1)
                stop_proc(b2)
                stop_proc(host)

    def v05_integration() -> str:
        with tempfile.TemporaryDirectory(prefix="store001-int-v05-") as tmp:
            root = Path(tmp)
            host, port, state, localappdata, log_path, _ = start_real_host(root, bad_second=True)
            b, u = start_bridge(bridge_bin, f"http://127.0.0.1:{port}", owner)
            try:
                http_json(u, "GET", "/api/store/reload")
                _, pa = http_json(u, "POST", "/api/store/plan", {"id": "store-demo-a"})
                _, sa = http_json(u, "POST", "/api/store/submit", {"plan_id": pa["plan_id"]})
                ta = wait_task_done(u, sa["task_id"])
                assert ta["state"] == "succeeded", ta

                _, pb = http_json(u, "POST", "/api/store/plan", {"id": "store-demo-b"})
                _, sb = http_json(u, "POST", "/api/store/submit", {"plan_id": pb["plan_id"]})
                tb = wait_task_done(u, sb["task_id"])
                assert tb["state"] == "failed" and tb["failure_message"], tb

                cli_inv = run_auto_cli(auto_bin, state, localappdata, ["install", "inventory"])
                pkgs = [e["package_id"] for e in cli_inv["entries"]]
                assert "store-demo-a" in pkgs and "store-demo-b" not in pkgs, pkgs
                return f"store-demo-b failed cleanly ({tb['failure_code']}); store-demo-a intact"
            finally:
                stop_proc(b)
                stop_proc(host)

    def v07_update_and_rollback_integration() -> str:
        with tempfile.TemporaryDirectory(prefix="store003-int-v07-") as tmp:
            root = Path(tmp)
            host, port, state, localappdata, _, _ = start_real_host(root)
            archives = root / "archives"
            index_path = root / "index.json"
            b, u = start_bridge(bridge_bin, f"http://127.0.0.1:{port}", owner)
            try:
                # 1. Install v1.0.0
                http_json(u, "GET", "/api/store/reload")
                _, qi = http_json(u, "POST", "/api/store/quick-install", {"id": "store-demo-a"})
                assert qi["ok"] is True, qi
                ta = wait_task_done(u, qi["task_id"])
                assert ta["state"] == "succeeded", ta

                # 2. Publish signed sequence 2 with store-demo-a v1.1.0
                v2_art = build_signed_zip(archives, "store-demo-a", "1.1.0", output_text="store-003-v1.1.0")
                b_art = build_signed_zip(archives, "store-demo-b", "2.0.0")
                write_signed_index(index_path, 2, [v2_art, b_art])

                _, vr = http_json(u, "GET", "/api/store/reload")
                assert vr["updates_count"] == 1, vr
                entry_a = [e for e in vr["entries"] if e["id"] == "store-demo-a"][0]
                assert entry_a["can_update"] is True and entry_a["install_state"] == "update_available", entry_a

                # 3. One-click quick-update to v1.1.0
                _, qu = http_json(u, "POST", "/api/store/quick-update", {"id": "store-demo-a"})
                assert qu["ok"] is True, qu
                tu = wait_task_done(u, qu["task_id"])
                assert tu["state"] == "succeeded", tu

                launcher_path = localappdata / "auto" / "bin" / exe_name("store-demo-a")
                if sys.platform != "win32":
                    cp_new = subprocess.run([str(launcher_path)], capture_output=True, text=True, timeout=5)
                    assert cp_new.returncode == 0 and cp_new.stdout.strip() == "store-003-v1.1.0", cp_new.stdout

                _, va = http_json(u, "GET", "/api/store/reload")
                assert va["updates_count"] == 0, va
                inv_a = [e for e in va["inventory"] if e["package_id"] == "store-demo-a"][0]
                assert inv_a["version"] == "1.1.0" and inv_a["previous_version"] == "1.0.0", inv_a

                # 4. Roll back to v1.0.0
                _, rb = http_json(u, "POST", "/api/store/rollback", {"id": "store-demo-a"})
                assert rb["ok"] is True and rb["from_version"] == "1.1.0" and rb["to_version"] == "1.0.0", rb
                if sys.platform != "win32":
                    cp_old = subprocess.run([str(launcher_path)], capture_output=True, text=True, timeout=5)
                    assert cp_old.returncode == 0 and cp_old.stdout.strip() == "store-001-ok", cp_old.stdout
                assert rb["updates_count"] == 1, rb
                return "v1.0.0 -> v1.1.0 quick-update + auto-detect + rollback verified end-to-end"
            finally:
                stop_proc(b)
                stop_proc(host)

    def v08_uninstall_progress_integration() -> str:
        with tempfile.TemporaryDirectory(prefix="store003-int-v08-") as tmp:
            root = Path(tmp)
            host, port, state, localappdata, _, _ = start_real_host(root)
            b, u = start_bridge(bridge_bin, f"http://127.0.0.1:{port}", owner)
            try:
                # 1. Install store-demo-a
                http_json(u, "GET", "/api/store/reload")
                _, qi = http_json(u, "POST", "/api/store/quick-install", {"id": "store-demo-a"})
                assert qi["ok"] is True, qi
                ta = wait_task_done(u, qi["task_id"])
                assert ta["state"] == "succeeded", ta

                app_dir = Path(ta["install_path"])
                assert app_dir.is_dir(), f"missing app dir {app_dir}"
                launcher_path = localappdata / "auto" / "bin" / exe_name("store-demo-a")
                assert launcher_path.is_file(), f"missing launcher {launcher_path}"

                # 2. Place user data file outside apps/<id>
                user_data = localappdata / "user-data" / "store-demo-a-notes.txt"
                user_data.parent.mkdir(parents=True, exist_ok=True)
                user_data.write_text("keep-my-data", encoding="utf-8")

                # 3. Refresh bridge view after task completion, then two-step uninstall plan + confirm
                _, pre = http_json(u, "GET", "/api/store/reload")
                submits_before = pre["upstream_submit_calls"]
                _, p = http_json(u, "POST", "/api/store/plan-uninstall", {"id": "store-demo-a"})
                assert p["ok"] is True and p["has_plan"] is True and p["plan_op"] == "uninstall", p
                assert p["plan_can_confirm"] is True and p["upstream_submit_calls"] == submits_before, p
                _, sub = http_json(u, "POST", "/api/store/submit", {"plan_id": p["plan_id"]})
                assert sub["ok"] is True, sub
                tu = wait_task_done(u, sub["task_id"])
                assert tu["state"] == "succeeded", tu

                # 4. Verify app dir & launcher removed, user data preserved, and inventory clean
                assert not app_dir.exists(), f"app dir still exists: {app_dir}"
                assert not launcher_path.exists(), f"launcher still exists: {launcher_path}"
                assert user_data.read_text(encoding="utf-8") == "keep-my-data"

                _, vr = http_json(u, "GET", "/api/store/reload")
                inv_ids = [e["package_id"] for e in vr["inventory"]]
                assert "store-demo-a" not in inv_ids, inv_ids
                tasks_by_id = {t["task_id"]: t for t in vr["tasks"]}
                assert tasks_by_id[sub["task_id"]]["reconciled_label"] == "卸载完成", tasks_by_id[sub["task_id"]]
                assert tasks_by_id[sub["task_id"]]["verified"] is True
                return f"uninstall task={sub['task_id']} removed app+launcher and preserved user data"
            finally:
                stop_proc(b)
                stop_proc(host)

    run_case(results, "V-01-integration", v01_integration)
    run_case(results, "V-04-integration", v04_integration)
    run_case(results, "V-05-integration", v05_integration)
    run_case(results, "V-07-update-rollback-integration", v07_update_and_rollback_integration)
    run_case(results, "V-08-uninstall-progress-integration", v08_uninstall_progress_integration)
    if sys.platform != "win32":
        status = "not_run" if args.allow_linux_v06_defer else "fail"
        why = "official stable AutoPacs index currently publishes windows/x86_64 only. Run on Windows x64: pwsh -NoProfile -File tests/first-install.ps1 -Mode Integration"
        results.append({"case_id": "V-06-integration", "status": status, "elapsed_s": 0.0, "detail": f"NOT_RUN on Linux aarch64: {why}"})
        print(f"[{status.upper()}] V-06-integration: NOT_RUN on Linux aarch64: {why}")
    else:
        def v06_windows() -> str:
            trust_src = find_trust_file(args.trust)
            with tempfile.TemporaryDirectory(prefix="store001-int-v06-") as tmp:
                root = Path(tmp)
                state = root / "state"
                localappdata = root / "localappdata"
                state.mkdir()
                localappdata.mkdir()
                shutil.copyfile(trust_src, state / "pacs-trust.json")
                (state / "policy.json").write_text(json.dumps({"entries": [{"cred": owner, "principal": "store-owner", "operations": ["search", "inventory", "plan", "submit", "task", "retry"]}]}))
                port = free_port()
                log_path = root / "host.log"
                env = os.environ.copy()
                env["AUTO_INSTALL_STATE_DIR"] = str(state)
                env["AUTO_INSTALL_PORT"] = str(port)
                env["LOCALAPPDATA"] = str(localappdata)
                host = subprocess.Popen([str(host_bin)], env=env, stdout=log_path.open("wb"), stderr=subprocess.STDOUT)
                b = None
                try:
                    wait_host_health(port, host, log_path)
                    b, u = start_bridge(bridge_bin, f"http://127.0.0.1:{port}", owner)
                    cli_plan = run_auto_cli(auto_bin, state, localappdata, ["install", "plan", "--op", "install", "--id", "auto-scape"])
                    _, v = http_json(u, "POST", "/api/store/plan", {"id": "auto-scape"})
                    assert v["ok"] is True, v
                    assert v["plan_version"] == cli_plan["target_version"]
                    assert v["plan_provider"] == cli_plan["target"]["provider"]
                    assert v["plan_source"] == cli_plan["target"].get("source", "")
                    assert v["plan_download_bytes"] == (cli_plan["estimated_download_bytes"] if cli_plan.get("estimated_download_bytes") is not None else -1)
                    assert v["plan_install_path"] == cli_plan.get("install_path", "")
                    assert v["plan_catalog_revision"] == cli_plan["catalog_revision"]
                    assert v["upstream_submit_calls"] == 0
                    return f"live official auto-scape preview matches CLI ({v['plan_version']}, rev={v['plan_catalog_revision']})"
                finally:
                    stop_proc(b)
                    stop_proc(host)

        run_case(results, "V-06-integration", v06_windows)

    passed = all(r["status"] in ("pass", "not_run") for r in results) if args.allow_linux_v06_defer else all(r["status"] == "pass" for r in results)
    return {"mode": "integration", "passed": passed, "cases": results}


def main() -> int:
    parser = argparse.ArgumentParser(description="PLAN-001 Auto Store verification runner")
    parser.add_argument("--mode", choices=("fixture", "integration"), required=True)
    parser.add_argument("--bridge", default=None)
    parser.add_argument("--host", default=None)
    parser.add_argument("--auto", default=None)
    parser.add_argument("--auto-ui-tool", default=None)
    parser.add_argument("--trust", default=None)
    parser.add_argument("--allow-linux-v06-defer", action="store_true")
    parser.add_argument("--output", default=None)
    args = parser.parse_args()

    with tempfile.TemporaryDirectory(prefix="store001-art-") as art_tmp:
        art_dir = Path(art_tmp)
        summary = mode_fixture(args, art_dir) if args.mode == "fixture" else mode_integration(args, art_dir)
    if args.output:
        out_path = Path(args.output)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
    return 0 if summary["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
