use std::{env, fs, process::Command};

#[test]
fn clean_directory_without_sdk_runs_the_compiled_ui_boot_handler() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("软件中心 portable");
    fs::create_dir(&app).unwrap();
    let exe = app.join("auto-store.exe");
    fs::copy(env!("CARGO_BIN_EXE_auto-store"), &exe).unwrap();
    let version = env!("CARGO_PKG_VERSION");
    let system = std::path::PathBuf::from(env::var_os("SystemRoot").unwrap());
    for (flag, expected) in [
        ("--version", version.to_string()),
        ("--self-check", format!("ok {version}")),
    ] {
        let output = Command::new(&exe)
            .arg(flag)
            .current_dir(root.path())
            .env("PATH", system.join("System32"))
            .env("AUTO_INSTALL_STATE_DIR", root.path().join("unused"))
            .env("AUTO_STORE_AUTO_BIN", "missing-auto.exe")
            .env("AUTO_STORE_HOST_BIN", "missing-host.exe")
            .env("AUTO_UI_TOOL_BIN", "missing-ui.exe")
            .env_remove("AUTO_STORE_SERVICE_URL")
            .env_remove("AUTO_STORE_SESSION_CRED")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), expected);
    }
    assert_eq!(fs::read_dir(&app).unwrap().count(), 1);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}
