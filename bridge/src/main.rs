//! `auto-store-bridge`: local loopback HTTP bridge between the Auto Store AV UI
//! (`AUTO_UI_BACK_TOPOLOGY=service`) and the trusted `auto-install-ui-host`.
//!
//! Environment inputs (injected by trusted launcher only):
//! - `AUTO_STORE_SERVICE_URL`: `http://127.0.0.1:<port>` (required for ready state)
//! - `AUTO_STORE_SESSION_CRED`: ephemeral session credential (kept in memory only)
//! - `AUTO_STORE_BRIDGE_PORT`: optional loopback listen port (default 0; rejects 17851)

fn main() -> Result<(), Box<dyn std::error::Error>> {
    auto_store_bridge::run_from_env()
}
