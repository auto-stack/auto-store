//! The installation service and bridge live in the parent. The window gets
//! only the ephemeral bridge URL, even for an externally supplied session.
use auto_man_install::service::{default_catalog_path, default_state_dir, InstallService};
use auto_man_install_ui::{http_host, InstallUiSession, PolicyConfig};
use auto_store_bridge::Config;
use std::{env, fs, io::Write, path::Path, sync::Arc};
use tokio::{net::TcpListener, runtime::Runtime};

use crate::Result;

const STABLE_TRUST: &[u8] = include_bytes!("../../../auto-pacs/catalog/stable-trust.json");

fn init_trust(state: &Path) -> Result<()> {
    let path = state.join("pacs-trust.json");
    if path.try_exists()? {
        return Ok(());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(state)?;
    tmp.write_all(STABLE_TRUST)?;
    match tmp.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e.error.into()),
    }
}

fn service(check: Option<&Path>) -> Result<InstallService> {
    if let Some(state) = check {
        let catalog = state.join("catalog.json");
        fs::write(
            &catalog,
            r#"{"schema":"auto-install-catalog/1","revision":"self-check","items":[{
                "id":"auto-store","title":"Auto Store","summary":"Software center",
                "item_kind":"application","keywords":["store"],"mappings":[{
                    "provider":"auto-pacs","package_id":"auto-store","scope":"user",
                    "version":"1.0.0","support":{"install":true,"update":false,"uninstall":false}
                }]
            }]}"#,
        )?;
        let pacs = auto_man_install::provider::pacs::PacsProvider::default();
        return Ok(InstallService::with_providers(
            state,
            catalog,
            vec![Box::new(pacs)],
        )?);
    }
    let state = default_state_dir();
    let catalog = default_catalog_path();
    let service = InstallService::open(&state, &catalog)?;
    // A clean profile needs the official verification key. Respect profiles
    // provisioned by the platform, including explicit offline catalogs.
    if env::var_os("AUTO_INSTALL_CATALOG").is_none()
        && !catalog.try_exists()?
        && env::var("AUTO_PACS_PREVIEW").as_deref() != Ok("1")
    {
        init_trust(&state)?;
    }
    Ok(service)
}

pub fn start(runtime: &Runtime, check: Option<&Path>) -> Result<String> {
    let mut config = Config::from_env();
    if check.is_none() && (!config.service_url.is_empty() || !config.session_cred.is_empty()) {
        if config.service_url.is_empty() || config.session_cred.is_empty() {
            return Err("外部安装服务需要同时指定服务地址和会话凭据".into());
        }
    } else {
        let mut token = [0u8; 16];
        getrandom::fill(&mut token).map_err(|e| format!("无法创建安装会话 ({e})"))?;
        config.session_cred = format!("{:032x}", u128::from_le_bytes(token));
        let policy = PolicyConfig::allow_all_local(&config.session_cred, "auto-store-desktop");
        let session = Arc::new(InstallUiSession::new(
            Arc::new(service(check)?),
            Arc::new(policy),
        ));
        let bind = || runtime.block_on(TcpListener::bind(("127.0.0.1", 0)));
        let mut listener = bind()?;
        if listener.local_addr()?.port() == 17851 {
            listener = bind()?;
        }
        config.service_url = format!("http://{}", listener.local_addr()?);
        runtime.spawn(http_host::serve(listener, session));
    }
    Ok(auto_store_bridge::start(config)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_never_replaces_an_existing_trust_file() {
        let profile = tempfile::tempdir().unwrap();
        let path = profile.path().join("pacs-trust.json");
        init_trust(profile.path()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), STABLE_TRUST);
        fs::write(&path, b"provisioned").unwrap();
        init_trust(profile.path()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"provisioned");
    }
}
