#!/usr/bin/env python3
"""End-to-end packaged launch verification for Auto Store (Linux).

Pre-test build discipline:
- Never invokes `cargo` or `rustc`. Missing prepared binaries fail immediately.
- Packages `auto-store` via `bun scripts/package-linux.mjs` using a temporary
  approvals copy (never modifies `auto-pacs/catalog/approved-repositories.json`).
- Unpacks the ZIP into an isolated temp directory with zero repo files and
  launches `<unpacked>/payload/auto-store` directly with NO pre-injected
  `AUTO_STORE_SERVICE_URL` or `AUTO_STORE_SESSION_CRED`.
- Verifies `--version`, `--self-check`, zero symlinks, real AV window startup
  with `ReloadAll=Ok`, zero credential leaks, and zero leftover ephemeral
  `auto-store-session-*` directories.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import zipfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
WORKSPACE_ROOT = REPO_ROOT.parent


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def resolve_bin(explicit: str | None, candidates: list[Path], label: str) -> Path:
    if explicit:
        p = Path(explicit).expanduser().resolve()
        if not p.is_file():
            raise RuntimeError(f"preparation failure: missing {label} at {p}")
        return p
    for c in candidates:
        c = c.resolve()
        if c.is_file():
            return c
    raise RuntimeError(f"preparation failure: {label} not prepared (checked {[str(x) for x in candidates]})")


def stop_proc(proc: subprocess.Popen | None) -> None:
    if proc is None or proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=3)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--launcher")
    parser.add_argument("--bridge")
    parser.add_argument("--auto")
    parser.add_argument("--host")
    parser.add_argument("--auto-ui-tool")
    parser.add_argument("--packager", default=os.environ.get("PACS_PACKAGER"))
    args = parser.parse_args()

    launcher_bin = resolve_bin(
        args.launcher,
        [
            REPO_ROOT / "bridge/target/release/auto-store",
            REPO_ROOT / "bridge/target/debug/auto-store",
        ],
        "auto-store launcher",
    )
    bridge_bin = resolve_bin(
        args.bridge,
        [
            launcher_bin.parent / "auto-store-bridge",
            REPO_ROOT / "bridge/target/release/auto-store-bridge",
            REPO_ROOT / "bridge/target/debug/auto-store-bridge",
        ],
        "auto-store-bridge",
    )
    auto_bin = resolve_bin(
        args.auto,
        [WORKSPACE_ROOT / "auto-man/target/debug/auto"],
        "auto",
    )
    host_bin = resolve_bin(
        args.host,
        [WORKSPACE_ROOT / "auto-man/target/debug/auto-install-ui-host"],
        "auto-install-ui-host",
    )
    tool_bin = resolve_bin(
        args.auto_ui_tool,
        [WORKSPACE_ROOT / "auto-ui/target/debug/auto-ui-tool"],
        "auto-ui-tool",
    )
    packager_bin = resolve_bin(
        args.packager,
        [],
        "pacs-packager (set --packager or PACS_PACKAGER)",
    )
    bun_bin = shutil.which("bun")
    if not bun_bin:
        raise RuntimeError("preparation failure: bun not found on PATH")

    prod_approvals = WORKSPACE_ROOT / "auto-pacs/catalog/approved-repositories.json"
    products_at = WORKSPACE_ROOT / "auto-pacs/catalog/products.at"
    if not prod_approvals.is_file() or not products_at.is_file():
        raise RuntimeError("preparation failure: auto-pacs catalog files missing")

    pac_text = (REPO_ROOT / "pac.at").read_text(encoding="utf-8")
    ver_match = re.search(r'version:\s*"([^"]+)"', pac_text)
    assert ver_match, "failed to read version from pac.at"
    pkg_version = ver_match.group(1)
    pkg_tag = f"v{pkg_version}"

    started = time.perf_counter()
    with tempfile.TemporaryDirectory(prefix="auto-store-pkglaunch-") as tmp:
        root = Path(tmp)
        tmp_approvals = root / "approved-repositories.json"
        approvals_data = json.loads(prod_approvals.read_text(encoding="utf-8"))
        approvals_data["auto-store"] = "https://github.com/auto-stack/auto-store"
        tmp_approvals.write_text(json.dumps(approvals_data, indent=2), encoding="utf-8")

        out_dir = root / "dist"
        pkg_cmd = [
            bun_bin,
            str(REPO_ROOT / "scripts/package-linux.mjs"),
            "--output-dir", str(out_dir),
            "--commit", "a" * 40,
            "--tag", pkg_tag,
            "--version", pkg_version,
            "--bridge", str(bridge_bin),
            "--launcher", str(launcher_bin),
            "--products", str(products_at),
            "--approvals", str(tmp_approvals),
            "--packager", str(packager_bin),
        ]
        cp_pkg = subprocess.run(pkg_cmd, cwd=str(REPO_ROOT), capture_output=True, text=True, timeout=30)
        if cp_pkg.returncode != 0:
            raise AssertionError(f"package-linux failed:\n{cp_pkg.stdout}\n{cp_pkg.stderr}")
        pkg_meta = json.loads(cp_pkg.stdout.strip())
        zip_path = out_dir / pkg_meta["zip"]
        assert zip_path.is_file(), f"missing produced zip: {zip_path}"

        unpacked = root / "unpacked"
        with zipfile.ZipFile(zip_path, "r") as zf:
            zf.extractall(unpacked)
        # Restore POSIX executable bits stored in ZIP external_attr.
        with zipfile.ZipFile(zip_path, "r") as zf:
            for info in zf.infolist():
                unix_mode = (info.external_attr >> 16) & 0o777
                if unix_mode:
                    os.chmod(unpacked / info.filename, unix_mode)

        payload_dir = unpacked / "payload"
        # Ensure zero symlinks in the entire unpacked tree.
        for dirpath, dirnames, filenames in os.walk(unpacked, followlinks=False):
            for name in dirnames + filenames:
                p = Path(dirpath) / name
                assert not p.is_symlink(), f"symlink forbidden in unpacked bundle: {p}"

        packed_launcher = payload_dir / "auto-store"
        packed_bridge = payload_dir / "auto-store-bridge"
        assert packed_launcher.is_file() and packed_bridge.is_file()
        os.chmod(packed_launcher, 0o755)
        os.chmod(packed_bridge, 0o755)

        ver = subprocess.run([str(packed_launcher), "--version"], capture_output=True, text=True, timeout=5)
        assert ver.returncode == 0 and ver.stdout.strip() == pkg_version, f"--version: {ver.returncode} {ver.stdout} {ver.stderr}"

        chk = subprocess.run([str(packed_launcher), "--self-check"], capture_output=True, text=True, timeout=5)
        assert chk.returncode == 0 and chk.stdout.strip() == f"ok {pkg_version}", f"--self-check: {chk.returncode} {chk.stdout} {chk.stderr}"

        # Track ephemeral session dirs before launch.
        sys_tmp = Path(tempfile.gettempdir())
        before_sessions = {p.name for p in sys_tmp.glob("auto-store-session-*")}

        # Launch unpacked auto-store directly with NO pre-injected service URL or cred.
        state_dir = root / "state"
        data_home = root / "data"
        xdg_state = root / "xdg-state"
        outside_cwd = root / "cwd"
        for d in (state_dir, data_home, xdg_state, outside_cwd):
            d.mkdir(parents=True, exist_ok=True)
        # Provide an empty host catalog so auto-install-ui-host starts cleanly offline.
        (state_dir / "catalog.json").write_text(
            json.dumps({"schema": "auto-install-catalog/1", "revision": "empty", "items": []}),
            encoding="utf-8",
        )

        trace = root / "trace.jsonl"
        ev_path = root / "evidence.json"
        env = os.environ.copy()
        for k in ("AUTO_STORE_SERVICE_URL", "AUTO_STORE_SESSION_CRED", "AUTO_HTTP_BASE", "AUTO_UI_BACK_TOPOLOGY"):
            env.pop(k, None)
        env.update({
            "AUTO_STORE_HOST_BIN": str(host_bin),
            "AUTO_STORE_AUTO_BIN": str(auto_bin),
            "AUTO_STORE_UI_TOOL_BIN": str(tool_bin),
            "AUTO_INSTALL_STATE_DIR": str(state_dir),
            "AUTO_INSTALL_CATALOG": str(state_dir / "catalog.json"),
            "XDG_DATA_HOME": str(data_home),
            "XDG_STATE_HOME": str(xdg_state),
            "TMPDIR": str(root / "sess-tmp"),
            "AUTO_UI_ACE_ENTRY_TRACE": str(trace),
            "AUTO_UI_EVIDENCE_PATH": str(ev_path),
            "AUTO_UI_SCRIPT": "180:clickmsg:0:ReloadAll,300:close",
            "AUTO_UI_HOLD_MS": "10000",
            "AUTO_UI_MIN_FRAMES": "1",
        })
        (root / "sess-tmp").mkdir(parents=True, exist_ok=True)

        weston_proc: subprocess.Popen | None = None
        weston_dir: tempfile.TemporaryDirectory | None = None
        try:
            if not env.get("WAYLAND_DISPLAY") and shutil.which("weston"):
                weston_dir = tempfile.TemporaryDirectory(prefix="store-pkg-weston-")
                sock_name = f"wayland-pkg-{os.getpid()}-{free_port()}"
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

            cp = subprocess.run([str(packed_launcher)], cwd=str(outside_cwd), env=env, capture_output=True, text=True, timeout=25)
        finally:
            stop_proc(weston_proc)
            if weston_dir is not None:
                weston_dir.cleanup()

        combined = cp.stdout + "\n" + cp.stderr
        assert cp.returncode == 0, f"unpacked launch failed (rc={cp.returncode}):\n{combined}"
        assert ev_path.is_file(), f"missing evidence file:\n{combined}"
        assert trace.is_file(), f"missing trace file:\n{combined}"

        ev = json.loads(ev_path.read_text(encoding="utf-8"))
        trace_raw = trace.read_text(encoding="utf-8")
        last_trace = json.loads(trace_raw.strip().splitlines()[-1])
        assert last_trace.get("stage") == "completed", f"trace not completed: {last_trace}"
        events = {e["msg"]: e["terminal"] for e in ev.get("package_events", [])}
        assert events.get("ReloadAll") == "Ok", f"expected ReloadAll=Ok in package_events: {events}"
        assert "AUTO_STORE_SESSION_CRED" not in combined and "AUTO_STORE_SESSION_CRED" not in trace_raw
        assert "cred" not in json.dumps(ev).lower() or "cred_in_url" in json.dumps(ev).lower()

        leftover_scoped = list((root / "sess-tmp").glob("auto-store-session-*"))
        assert not leftover_scoped, f"leftover session dirs: {leftover_scoped}"
        after_sessions = {p.name for p in sys_tmp.glob("auto-store-session-*")}
        assert after_sessions == before_sessions, f"leftover system session dirs: {after_sessions - before_sessions}"

    elapsed = time.perf_counter() - started
    print(f"[PASS] packaged-launch: {elapsed:.3f}s — unpacked ZIP (0 symlinks), --version/--self-check ok, live host+bridge+AV window ok, 0 leftover session dirs")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as exc:
        print(f"[FAIL] packaged-launch: {type(exc).__name__}: {exc}", file=sys.stderr)
        raise SystemExit(1)
