use std::{os::windows::process::CommandExt, process::Command};

use anyhow::Result;
use slint::ComponentHandle;

use crate::{ui, view::ViewTrait, win32};

pub struct AboutView {
    pub ui: ui::AboutWindow,
}

impl ViewTrait for AboutView {
    fn new() -> Self {
        let ui = ui::AboutWindow::new().expect("create AboutWindow failed");
        ui.set_app_name(env!("CARGO_PKG_NAME").into());
        ui.set_github_url(env!("CARGO_PKG_REPOSITORY").into());
        ui.set_version_text(format!("v{}", env!("CARGO_PKG_VERSION")).into());
        Self { ui }.bind_event()
    }

    fn show(&self) -> Result<()> {
        let app_view = ui::use_view::<crate::view::AppView>();
        let app_store = app_view.ui.global::<ui::ConfigStore>();
        let theme_mode = app_store.get_theme_mode();
        self.set_theme(theme_mode);
        self.ui.show()?;
        win32::center_window(&self.ui);
        Ok(())
    }

    fn set_theme(&self, theme_mode: ui::ThemeMode) {
        ui::set_theme(&self.ui, theme_mode);
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl AboutView {
    /// 绑定窗口关闭和项目链接事件。
    fn bind_event(self) -> Self {
        self.ui.window().on_close_requested(|| slint::CloseRequestResponse::HideWindow);
        self.ui.on_open_github(|| {
            let url = env!("CARGO_PKG_REPOSITORY");
            tracing::info!("Windows command: cmd /C start {}", url);
            if let Err(err) = Command::new("cmd")
                .creation_flags(win32::CREATE_NO_WINDOW)
                .args(["/C", "start", "", url])
                .spawn()
            {
                tracing::error!("open GitHub failed: {}", err);
            }
        });
        self
    }
}
