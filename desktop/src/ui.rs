//! Native window. This process has no installation credential.
use auto_ui_runtime::ui::{
    desktop_protocol::native_theme_carrier::NativeThemeCarrier, iced, style::theme,
};
use reqwest::blocking::{Client, RequestBuilder};
use std::{
    env,
    sync::{mpsc, OnceLock},
    thread,
    time::Duration,
};

use crate::Result;

#[cfg(test)]
mod tests;

include!(concat!(env!("OUT_DIR"), "/store_ui.rs"));

static BRIDGE: OnceLock<(Client, String)> = OnceLock::new();

fn request(build: impl FnOnce(&Client, &str) -> RequestBuilder) -> StoreView {
    let (client, base) = BRIDGE.get().expect("window started without bridge");
    build(client, base)
        .send()
        .and_then(|r| r.error_for_status()?.json())
        .unwrap_or_else(|e| {
            let msg = format!("读取本地商店服务失败，请重试 ({})", e.without_url());
            StoreView {
                session_state: "service_unreachable".into(),
                session_error_message: msg.clone(),
                status_message: msg,
                ..Default::default()
            }
        })
}

// Native .wait handlers are synchronous. Serialize them off the window thread
// so the first catalog fetch can't block opening, painting or closing the UI.
#[derive(Debug)]
struct Window {
    current: App,
    events: mpsc::Sender<AppMsg>,
    updates: mpsc::Receiver<App>,
    pending: usize,
}

impl Default for Window {
    fn default() -> Self {
        let (events, incoming) = mpsc::channel();
        let (out, updates) = mpsc::channel();
        let current = App::default();
        let mut model = current.clone();
        thread::spawn(move || {
            for msg in incoming {
                if let AppMsg::QueryChanged(text) = &msg {
                    iced::store_input_text(text);
                }
                model.on(msg);
                if out.send(model.clone()).is_err() {
                    break;
                }
            }
        });
        let mut window = Self {
            current,
            events,
            updates,
            pending: 0,
        };
        window.on(AppMsg::Tick);
        window
    }
}

impl Component for Window {
    type Msg = AppMsg;

    fn on(&mut self, mut msg: AppMsg) {
        if msg == AppMsg::Tick && self.pending > 0 {
            while let Ok(mut next) = self.updates.try_recv() {
                self.pending -= 1;
                if self.pending > 0 {
                    next.query.clone_from(&self.current.query);
                }
                self.current = next;
            }
            return;
        }
        if let AppMsg::QueryChanged(value) = &mut msg {
            *value = iced::last_input_text();
            self.current.query.clone_from(value);
        }
        if self.events.send(msg).is_ok() {
            self.pending += 1;
        }
    }

    fn tick_interval_ms(&self) -> Option<u32> {
        if self.pending > 0 {
            Some(40)
        } else if self.current.active_tasks_count > 0
            || self.current.uninstall_pending
            || self.current.toast_ticks > 0
        {
            self.current.tick_interval_ms()
        } else {
            None
        }
    }

    fn tick_msg(&self) -> Option<AppMsg> {
        Some(AppMsg::Tick)
    }

    fn view(&self) -> View<AppMsg> {
        theme::set_dark_mode(self.current.dark_mode);
        self.current.view()
    }
}

pub fn run(check: bool) -> Result<()> {
    let port: u16 = env::var("AUTO_STORE_UI_PORT")?.parse()?;
    if matches!(port, 0 | 17851) {
        return Err("无效的商店服务端口".into());
    }
    let base = format!("http://127.0.0.1:{port}");
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(45))
        .build()?;
    BRIDGE.set((client, base)).map_err(|_| "重复创建商店会话")?;

    auto_ui_runtime::install_ui_host_capabilities();
    NativeThemeCarrier::with_package(App::default(), &__EMBEDDED_THEME_PKG)?;
    theme::set_theme_tree(theme::lookup_theme_tree("Auto").ok_or("缺少内置 Auto 主题")?);
    theme::set_dark_mode(false);
    if check {
        return self_check();
    }
    iced::run_app_with_title::<Window>(Some("Auto Store · 软件中心"))
        .map_err(|e| format!("无法创建商店窗口 ({e})").into())
}

fn self_check() -> Result<()> {
    let window = Window::default();
    let mut model = window.updates.recv_timeout(Duration::from_secs(10))?;
    if !model.session_ready
        || model.catalog_revision != "self-check"
        || !model.catalog_error.is_empty()
        || model.visible_entries.len() != 1
    {
        return Err(format!(
            "商店自检失败 {} {} {}",
            model.status_message, model.session_error_message, model.catalog_error
        )
        .into());
    }
    let _ = model.view();
    let (client, base) = BRIDGE.get().unwrap();
    let icon = &model.visible_entries[0].icon_light_url;
    if !icon.starts_with(&format!("{base}/api/store/icon/"))
        || !client
            .get(icon)
            .send()?
            .error_for_status()?
            .bytes()?
            .starts_with(b"\x89PNG\r\n\x1a\n")
    {
        return Err("商店图标自检失败".into());
    }
    // Exercise generated handlers against the offline fixture, including the
    // search revision after a background reload and the return path from details.
    model.on(AppMsg::ReloadAll);
    model.query = "no-matching-app".into();
    model.on(AppMsg::RunSearch);
    if !model.visible_entries.is_empty() {
        return Err("发现页检索自检失败".into());
    }
    model.on(AppMsg::TabFeatured);
    if model.active_tab != "featured" || model.featured_entries.len() != 1 {
        return Err("官方精选自检失败".into());
    }
    let _ = model.view();
    model.on(AppMsg::SelectItem(model.featured_entries[0].id.clone()));
    if !model.detail_open || model.selected_id != "auto-store" {
        return Err("精选详情自检失败".into());
    }
    model.on(AppMsg::BackToDiscover);
    if model.detail_open || model.active_tab != "featured" {
        return Err("返回精选页自检失败".into());
    }
    model.on(AppMsg::TabDiscover);
    if model.active_tab != "discover"
        || model.query != "no-matching-app"
        || model.catalog_query != model.query
        || !model.visible_entries.is_empty()
    {
        return Err("发现页检索恢复自检失败".into());
    }
    Ok(())
}
