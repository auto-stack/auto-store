#![windows_subsystem = "windows"]

mod host;
mod ui;

use std::{env, fs, path::Path, process::Command, thread, time::Duration};
use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};

const VERSION: &str = env!("CARGO_PKG_VERSION");
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn launch(check: bool) -> Result<()> {
    // Self-check never opens a window, queries the live catalog or touches
    // the user's real profile. It still runs the production UI boot handler.
    let profile = check.then(tempfile::tempdir).transpose()?;
    if let Some(dir) = &profile {
        env::set_var("LOCALAPPDATA", dir.path());
        env::remove_var("AUTO_PACS_PREVIEW");
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let bridge = host::start(&runtime, profile.as_ref().map(|d| d.path()))?;
    let port = bridge
        .strip_prefix("http://127.0.0.1:")
        .ok_or("无效的回环桥地址")?;
    let output = Command::new(env::current_exe()?)
        .arg(if check { "--check-window" } else { "--window" })
        .env_remove("AUTO_STORE_SERVICE_URL")
        .env_remove("AUTO_STORE_SESSION_CRED")
        .env("AUTO_STORE_UI_PORT", port)
        .env("AUTO_VM_WINDOW", "1080x720")
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "窗口进程退出 ({})\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}

fn run(args: &[String]) -> Result<()> {
    match args {
        [] => launch(false)?,
        [flag] if flag == "--window" || flag == "--check-window" => {
            ui::run(flag == "--check-window")?
        }
        [flag] if flag == "--version" => println!("{VERSION}"),
        [flag] if flag == "--self-check" => {
            launch(true)?;
            println!("ok {VERSION}");
        }
        [flag, ready, stop] if flag == "--hold" => {
            let exe = env::current_exe()?;
            let dir = exe.parent().ok_or("无法确定应用目录")?;
            fs::write(
                ready,
                format!("{VERSION}|{}|{}\n", std::process::id(), dir.display()),
            )?;
            while !Path::new(stop).exists() {
                thread::sleep(Duration::from_millis(50));
            }
            println!("stopped {VERSION}");
        }
        [flag] if matches!(flag.as_str(), "--help" | "-h") => {
            println!("auto-store [--self-check | --version | --hold <ready> <stop>]")
        }
        _ => return Err("无效参数，请使用 --help 查看用法".into()),
    }
    Ok(())
}

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    if let Err(error) = run(&args) {
        eprintln!("auto-store: {error}");
        if args.is_empty() {
            let message: Vec<_> = format!("Auto Store 无法启动\n\n{error}\0")
                .encode_utf16()
                .collect();
            let title: Vec<_> = "Auto Store\0".encode_utf16().collect();
            // Both strings are NUL-terminated and remain live during MessageBoxW.
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    message.as_ptr(),
                    title.as_ptr(),
                    MB_ICONERROR,
                );
            }
        }
        std::process::exit(1);
    }
}
