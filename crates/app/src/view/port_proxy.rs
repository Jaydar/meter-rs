use anyhow::Result;
use slint::{ComponentHandle, ModelRc};
use tracing::error;

use crate::{logic, ui, view::ViewTrait, win32};

pub struct PortProxyView {
    pub ui: ui::PortProxyWindow,
}

impl ViewTrait for PortProxyView {
    fn new() -> Self {
        let ui = ui::PortProxyWindow::new().expect("create PortProxyWindow failed");
        Self { ui }.bind_event()
    }

    fn show(&self) -> Result<()> {
        let app_view = ui::use_view::<crate::view::AppView>();
        let theme_mode = app_view.ui.global::<ui::ConfigStore>().get_theme_mode();
        self.set_theme(theme_mode);
        self.ui.set_loading_visible(true);
        self.ui.show()?;
        win32::center_window(&self.ui);
        let weak = self.ui.as_weak();
        let _ = tokio::spawn(async move {
            let port_proxies = logic::port_proxies_async().await;
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                match port_proxies {
                    Ok(port_proxies) => {
                        PortProxyView::set_proxy_models(&ui, &port_proxies);
                        ui.set_current_row(-1);
                    }
                    Err(err) => {
                        error!("load port proxies failed: {}", err);
                        ui.set_status_text(format!("读取端口转发失败: {err}").into());
                    }
                }
                ui.set_loading_visible(false);
            });
        });
        Ok(())
    }

    fn set_theme(&self, theme_mode: ui::ThemeMode) {
        ui::set_theme(&self.ui, theme_mode);
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl PortProxyView {
    /// 绑定页面回调，后台任务完成后回到 UI 线程更新界面。
    fn bind_event(self) -> Self {
        self.ui.window().on_close_requested(|| slint::CloseRequestResponse::HideWindow);
        self.ui.on_add_port_proxy(|proxy_type, listen_address, listen_port, connect_address, connect_port| {
            let weak = ui::use_view::<crate::view::PortProxyView>().ui.as_weak();
            let _ = tokio::spawn(async move {
                let result = logic::add_port_proxy_async(proxy_type.to_string(), listen_address.to_string(), listen_port.to_string(), connect_address.to_string(), connect_port.to_string()).await;
                let port_proxies = if result.is_ok() { logic::port_proxies_async().await } else { Ok(Vec::new()) };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return; };
                    match result {
                        Ok(()) => {
                            PortProxyView::update_port_proxies(&ui, port_proxies);
                            ui.set_add_dialog_visible(false);
                            ui.set_add_listen_address("0.0.0.0".into());
                            ui.set_add_listen_port("".into());
                            ui.set_add_connect_address("".into());
                            ui.set_add_connect_port("".into());
                        }
                        Err(err) => {
                            error!("add port proxy failed: {}", err);
                            ui.set_status_text(format!("新增失败: {err}").into());
                        }
                    }
                });
            });
        });
        self.ui.on_edit_port_proxy(|old_proxy_type, old_listen_address, old_listen_port, proxy_type, listen_address, listen_port, connect_address, connect_port| {
            let weak = ui::use_view::<crate::view::PortProxyView>().ui.as_weak();
            let _ = tokio::spawn(async move {
                let result = logic::edit_port_proxy_async(old_proxy_type.to_string(), old_listen_address.to_string(), old_listen_port.to_string(), proxy_type.to_string(), listen_address.to_string(), listen_port.to_string(), connect_address.to_string(), connect_port.to_string()).await;
                let port_proxies = if result.is_ok() { logic::port_proxies_async().await } else { Ok(Vec::new()) };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return; };
                    match result {
                        Ok(()) => {
                            PortProxyView::update_port_proxies(&ui, port_proxies);
                            ui.set_add_dialog_visible(false);
                        }
                        Err(err) => {
                            error!("edit port proxy failed: {}", err);
                            ui.set_status_text(format!("修改失败: {err}").into());
                        }
                    }
                });
            });
        });
        self.ui.on_delete_port_proxy(|proxy_type, listen_address, listen_port| {
            let weak = ui::use_view::<crate::view::PortProxyView>().ui.as_weak();
            let _ = tokio::spawn(async move {
                let result = logic::delete_port_proxy_async(proxy_type.to_string(), listen_address.to_string(), listen_port.to_string()).await;
                let port_proxies = if result.is_ok() { logic::port_proxies_async().await } else { Ok(Vec::new()) };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return; };
                    match result {
                        Ok(()) => PortProxyView::update_port_proxies(&ui, port_proxies),
                        Err(err) => {
                            error!("delete port proxy failed: {}", err);
                            ui.set_status_text(format!("删除失败: {err}").into());
                        }
                    }
                });
            });
        });
        self.ui.on_reset_port_proxies(|| {
            let weak = ui::use_view::<crate::view::PortProxyView>().ui.as_weak();
            let _ = tokio::spawn(async move {
                let result = logic::reset_port_proxies_async().await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return; };
                    match result {
                        Ok(()) => {
                            PortProxyView::set_proxy_models(&ui, &[]);
                            ui.set_current_row(-1);
                        }
                        Err(err) => {
                            error!("reset port proxies failed: {}", err);
                            ui.set_status_text(format!("清理失败: {err}").into());
                        }
                    }
                });
            });
        });
        self
    }

    /// 将业务规则转换为页面列表数据。
    fn set_proxy_models(ui: &ui::PortProxyWindow, port_proxies: &[logic::PortProxyEntry]) {
        let entries = port_proxies.iter().map(|proxy| ui::PortProxyEntry {
            proxy_type: proxy.proxy_type.clone().into(),
            listen_address: proxy.listen_address.clone().into(),
            listen_port: proxy.listen_port.clone().into(),
            connect_address: proxy.connect_address.clone().into(),
            connect_port: proxy.connect_port.clone().into(),
        }).collect::<Vec<_>>();
        ui.set_port_proxies(ModelRc::from(entries.as_slice()));
    }

    /// 刷新端口转发列表，失败时清空旧数据并显示错误。
    fn update_port_proxies(ui: &ui::PortProxyWindow, port_proxies: Result<Vec<logic::PortProxyEntry>>) {
        match port_proxies {
            Ok(port_proxies) => {
                Self::set_proxy_models(ui, &port_proxies);
                ui.set_current_row(-1);
            }
            Err(err) => {
                error!("load port proxies failed: {}", err);
                PortProxyView::set_proxy_models(ui, &[]);
                ui.set_current_row(-1);
                ui.set_status_text(format!("读取端口转发失败: {err}").into());
            }
        }
    }
}
