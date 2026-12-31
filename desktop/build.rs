use std::{env, error::Error, fs, path::Path, process::Command};

use image::codecs::ico::{IcoEncoder, IcoFrame};
use image::imageops::FilterType;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> Result<()> {
    let out = env::var_os("OUT_DIR").unwrap();
    let out = Path::new(&out);
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=AUTO_STORE_AUTO_BIN");
    println!("cargo:rerun-if-env-changed=AUTO_UI_TOOL_BIN");
    println!("cargo:rustc-link-arg-bin=auto-store=/STACK:268435456");
    build_icon(out)?;
    generate_ui(out)
}

fn build_icon(out: &Path) -> Result<()> {
    const SOURCE: &str = "../assets/icons/light/widgets-gallery.png";
    println!("cargo:rerun-if-changed={SOURCE}");
    let logo = image::open(SOURCE)?;
    let mut frames = vec![];
    for side in [16, 24, 32, 48, 64, 128, 256] {
        let pixels = logo
            .resize_exact(side, side, FilterType::Lanczos3)
            .into_rgba8();
        frames.push(IcoFrame::as_png(
            &pixels,
            side,
            side,
            image::ExtendedColorType::Rgba8,
        )?);
    }
    let ico = out.join("store.ico");
    IcoEncoder::new(fs::File::create(&ico)?).encode_images(&frames)?;
    let rc = out.join("store.rc");
    fs::write(
        &rc,
        format!(
            "1 ICON \"{}\"\n",
            ico.display().to_string().replace('\\', "/")
        ),
    )?;
    embed_resource::compile(rc, embed_resource::NONE).manifest_required()?;
    Ok(())
}

// Generate the native App and its typed service contract from the same inputs as AV.
// Keep the compiler's own project, caches and generated Cargo project under OUT_DIR.
fn generate_ui(out: &Path) -> Result<()> {
    let project = out.join("project");
    for rel in [
        "pac.at",
        "src/front/app.at",
        "src/back/api.at",
        "vendor/themes/pac.at",
        "vendor/themes/themes.at",
        "vendor/themes/theme-package.json",
    ] {
        println!("cargo:rerun-if-changed=../{rel}");
        let dest = project.join(rel);
        fs::create_dir_all(dest.parent().unwrap())?;
        let src = fs::read_to_string(Path::new("..").join(rel))?;
        if rel == "src/front/app.at" {
            // The native parser expects a literal before a concatenated text binding
            // and calls the search field's Enter event "onenter".
            let mut native = src.replace("onkeydown.enter:", "onenter:");
            for field in [
                "updates_count_label",
                "plan_title",
                "plan_provider",
                "tab_label",
            ] {
                native = native.replace(
                    &format!("text .{field} +"),
                    &format!("text \"\" + .{field} +"),
                );
            }
            fs::write(dest, native)?;
        } else {
            fs::write(dest, src)?;
        }
    }
    let auto = env::var_os("AUTO_STORE_AUTO_BIN").unwrap_or_else(|| "auto.exe".into());
    for key in ["AUTO_STORE_AUTO_BIN", "AUTO_UI_TOOL_BIN"] {
        if let Some(path) = env::var_os(key) {
            println!("cargo:rerun-if-changed={}", Path::new(&path).display());
        }
    }
    let status = Command::new(auto)
        .current_dir(&project)
        .env("AUTO_VM_MERGE", "0")
        .env("AUTO_HTTP_PORT", "8080")
        .env_remove("AUTO_HTTP_BASE")
        .args(["gen", "-r", "rust", "-o", "generated"])
        .status()?;
    if !status.success() {
        return Err(
            "Auto Store UI generation failed. Check AUTO_STORE_AUTO_BIN and AUTO_UI_TOOL_BIN"
                .into(),
        );
    }
    let generated = fs::read_to_string(project.join("generated/src/main.rs"))?;
    let ui = adapt_service(&generated)?;
    fs::write(out.join("store_ui.rs"), ui)?;
    Ok(())
}

// The generic Rust target generates an entire application with a fixed server,
// a devtools entrypoint and panicking HTTP helpers. Link only the component,
// model types and typed request builders into our own process-separated host.
fn adapt_service(generated: &str) -> Result<String> {
    let (component, client) = generated
        .split_once("fn _tls_skip_verify(")
        .ok_or("unsupported AutoUI client format")?;
    let mut ui = component.replace(
        "pub plan_download_bytes: i32,",
        "pub plan_download_bytes: i64,",
    );
    if !ui.contains(".on_submit(AppMsg::OpenDetail)") {
        return Err("native search field lost its Enter binding".into());
    }
    for item in client.split("\nfn __auto_wait_store_").skip(1) {
        let (signature, body) = item
            .split_once("let response = _http_client()")
            .ok_or("unsupported AutoUI wait signature")?;
        let (request, _) = body.split_once(".send()").ok_or("missing store request")?;
        let (method, rest) = request
            .split_once("(\"http://127.0.0.1:8080/api/store/")
            .ok_or("unexpected store request origin")?;
        let (path, args) = rest.split_once("\")").ok_or("missing store route")?;
        if !matches!(method, ".get" | ".post")
            || !path.bytes().all(|c| c.is_ascii_lowercase() || c == b'-')
        {
            return Err("unsupported store route".into());
        }
        ui.push_str(&format!(
            "\nfn __auto_wait_store_{signature}request(|client, base| client{method}(format!(\"{{base}}/api/store/{path}\")){args})\n}}\n"
        ));
    }
    Ok(ui)
}
