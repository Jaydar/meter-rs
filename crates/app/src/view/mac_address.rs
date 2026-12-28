use anyhow::Result;
use slint::{ComponentHandle, ModelRc};
use tracing::error;

use crate::{logic, ui, view::ViewTrait, win32};

pub struct MacAddressView {
    pub ui: ui::MacAddressWindow,
}

impl ViewTrait for MacAddressView {

    fn new() -> Self {
        let ui = ui::MacAddressWindow::new().expect("create MacAddressWindow failed");
        Self { ui }.bind_event()
    }

    fn show(&self) -> Result<()> {
        let app_view = ui::use_view::<crate::view::AppView>();
        let app_store = app_view.ui.global::<ui::ConfigStore>();
        let theme_mode = app_store.get_theme_mode();
        self.set_theme(theme_mode);
        self.ui.set_loading_visible(true);
        self.ui.show()?;
        win32::center_window(&self.ui);
        let weak = self.ui.as_weak();
        let _ = tokio::spawn(async move {
            let adapters = logic::network_adapters_async().await;
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                match adapters {
                    Ok(adapters) => {
                        let entries = adapters.iter().map(ui::NetworkAdapterEntry::from).collect::<Vec<_>>();
                        let names = adapters.iter().map(|adapter| adapter.name.clone().into()).collect::<Vec<slint::SharedString>>();
                        ui.set_adapters(ModelRc::from(entries.as_slice()));
                        ui.set_adapter_names(ModelRc::from(names.as_slice()));
                        ui.set_selected_index(0);
                        ui.set_original_mac(entries.first().map(|entry| entry.mac.clone()).unwrap_or_default());
                    }
                    Err(err) => {
                        error!("load network adapters failed: {}", err);
                        ui.set_status_text(format!("读取网卡失败: {err}").into());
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

impl MacAddressView {
    /// 绑定页面回调，后台任务完成后回到 UI 线程更新界面。
    fn bind_event(self) -> Self {
        self.ui.window().on_close_requested(|| slint::CloseRequestResponse::HideWindow);
        self.ui.on_apply_mac_address(|adapter_id, original_mac, new_mac| {
            let weak = ui::use_view::<crate::view::MacAddressView>().ui.as_weak();
            let _ = tokio::spawn(async move {
                let result = logic::set_mac_address_async(adapter_id.to_string(), original_mac.to_string(), new_mac.to_string()).await;
                let adapters = if result.is_ok() { logic::network_adapters_async().await } else { Ok(Vec::new()) };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return; };
                    ui.set_applying(false);
                    match result {
                        Ok(()) => {
                            MacAddressView::update_adapters(&ui, adapters);
                            ui.set_new_mac("".into());
                            ui.set_pending_adapter_id(adapter_id);
                            ui.set_success_dialog_visible(true);
                        }
                        Err(err) => {
                            error!("set mac address failed: {}", err);
                            ui.set_status_text(format!("修改失败: {err}").into());
                        }
                    }
                });
            });
        });
        self.ui.on_restart_adapter(|adapter_id| {
            let weak = ui::use_view::<crate::view::MacAddressView>().ui.as_weak();
            let _ = tokio::spawn(async move {
                let result = logic::restart_network_adapter_async(adapter_id.to_string()).await;
                let adapters = if result.is_ok() { logic::network_adapters_async().await } else { Ok(Vec::new()) };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return; };
                    match result {
                        Ok(()) => {
                            MacAddressView::update_adapters(&ui, adapters);
                            ui.set_status_text("网卡已重启".into());
                        }
                        Err(err) => {
                            error!("restart network adapter failed: {}", err);
                            ui.set_status_text(format!("重启失败: {err}").into());
                        }
                    }
                });
            });
        });
        self
    }

    /// 将查询结果写入网卡列表，失败时清空旧数据并显示错误。
    fn update_adapters(ui: &ui::MacAddressWindow, adapters: Result<Vec<logic::NetworkAdapter>>) {
        match adapters {
            Ok(adapters) => {
                let entries = adapters
                    .iter()
                    .map(ui::NetworkAdapterEntry::from)
                    .collect::<Vec<_>>();
                let names = adapters.iter().map(|adapter| adapter.name.clone().into()).collect::<Vec<slint::SharedString>>();
                ui.set_adapters(ModelRc::from(entries.as_slice()));
                ui.set_adapter_names(ModelRc::from(names.as_slice()));
                ui.set_selected_index(0);
                ui.set_original_mac(entries.first().map(|entry| entry.mac.clone()).unwrap_or_default());
                ui.set_status_text(if entries.is_empty() { "没有找到可用网卡".into() } else { "".into() });
            }
            Err(err) => {
                error!("load network adapters failed: {}", err);
                ui.set_adapters(ModelRc::from([].as_slice()));
                ui.set_adapter_names(ModelRc::from([].as_slice()));
                ui.set_selected_index(0);
                ui.set_status_text(format!("读取网卡失败: {err}").into());
            }
        }
    }
}
