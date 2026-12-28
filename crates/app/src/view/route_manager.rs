use anyhow::Result;
use slint::{ComponentHandle, Model, ModelRc};
use tracing::error;

use crate::{logic, ui, view::ViewTrait, win32};

pub struct RouteManagerView {
    pub ui: ui::RouteManagerWindow,
}

impl ViewTrait for RouteManagerView {
    fn new() -> Self {
        let ui = ui::RouteManagerWindow::new().expect("create RouteManagerWindow failed");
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
        self.reload_data();
        Ok(())
    }

    fn set_theme(&self, theme_mode: ui::ThemeMode) {
        ui::set_theme(&self.ui, theme_mode);
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl RouteManagerView {
    /// 绑定页面回调，后台任务完成后回到 UI 线程更新界面。
    fn bind_event(self) -> Self {
        self.ui.window().on_close_requested(|| slint::CloseRequestResponse::HideWindow);
        self.ui.on_add_route(|destination, next_hop, address_family, policy_store, interface_index, metric| {
            let weak = ui::use_view::<crate::view::RouteManagerView>().ui.as_weak();
            let _ = tokio::spawn(async move {
                let result = logic::add_route_async(destination.to_string(), next_hop.to_string(), address_family.to_string(), policy_store.to_string(), interface_index.to_string(), metric.to_string()).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_add_dialog_visible(false);
                            ui.set_status_text("新增成功".into());
                            ui.set_add_destination("".into());
                            ui.set_add_metric("".into());
                            ui::use_view::<crate::view::RouteManagerView>().reload_data();
                        }
                        Err(err) => {
                            error!("add route failed: {}", err);
                            ui.set_status_text(format!("新增失败: {err}").into());
                        }
                    }
                });
            });
        });
        self.ui.on_delete_route(|destination, interface_index, address_family, source| {
            let weak = ui::use_view::<crate::view::RouteManagerView>().ui.as_weak();
            let _ = tokio::spawn(async move {
                let result = logic::delete_route_async(destination.to_string(), interface_index.to_string(), address_family.to_string(), source.to_string()).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            ui.set_status_text("".into());
                            ui::use_view::<crate::view::RouteManagerView>().reload_data();
                        }
                        Err(err) => {
                            error!("delete route failed: {}", err);
                            ui.set_status_text(format!("删除失败: {err}").into());
                        }
                    }
                });
            });
        });
        self.ui.on_select_route_tab(|index| {
            let route_view = ui::use_view::<crate::view::RouteManagerView>();
            route_view.ui.set_route_tab_index(index);
            Self::show_routes(&route_view.ui);
        });
        self
    }

    /// 并行查询网卡与路由，再回到 UI 线程更新列表。
    fn reload_data(&self) {
        let weak = self.ui.as_weak();
        let _ = tokio::spawn(async move {
            let (adapters, routes) = tokio::join!(logic::network_adapters_async(), logic::routes_async());
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                match adapters {
                    Ok(adapters) => {
                        let entries = adapters.iter().map(ui::NetworkAdapterEntry::from).collect::<Vec<_>>();
                        let names = adapters.iter().map(|adapter| format!("{}({})", adapter.name, adapter.gateway).into()).collect::<Vec<slint::SharedString>>();
                        ui.set_adapters(ModelRc::from(entries.as_slice()));
                        ui.set_adapter_names(ModelRc::from(names.as_slice()));
                        ui.set_add_adapter_index(0);
                        ui.set_add_next_hop(entries.first().map(|entry| entry.gateway.clone()).unwrap_or_default());
                    }
                    Err(err) => {
                        error!("load network adapters failed: {}", err);
                        ui.set_adapters(ModelRc::from([].as_slice()));
                        ui.set_adapter_names(ModelRc::from([].as_slice()));
                        ui.set_status_text(format!("读取网卡失败: {err}").into());
                    }
                }
                match routes {
                    Ok(routes) => {
                        let entries = routes.iter().map(|route| ui::RouteEntry { address_family: route.address_family.clone().into(), destination: route.destination.clone().into(), adapter_id: route.adapter_id.clone().into(), interface_index: route.interface_index.clone().into(), adapter: format!("{}({})", route.adapter, route.gateway).into(), gateway: route.gateway.clone().into(), metric: route.metric.clone().into(), source: route.source.clone().into() }).collect::<Vec<_>>();
                        ui.set_all_routes(ModelRc::from(entries.as_slice()));
                        Self::show_routes(&ui);
                    }
                    Err(err) => {
                        error!("load routes failed: {}", err);
                        ui.set_all_routes(ModelRc::from([].as_slice()));
                        ui.set_routes(ModelRc::from([].as_slice()));
                        ui.set_status_text(format!("读取路由失败: {err}").into());
                    }
                }
                ui.set_loading_visible(false);
            });
        });
    }

    /// 按当前地址族和存储位置筛选路由。
    fn show_routes(ui: &ui::RouteManagerWindow) {
        let address_family = ui.get_route_address_family();
        let policy_store = ui.get_route_policy_store();
        let routes = ui.get_all_routes();
        let entries = (0..routes.row_count()).filter_map(|index| routes.row_data(index)).filter(|route| route.address_family == address_family && route.source == policy_store).collect::<Vec<_>>();
        ui.set_routes(ModelRc::from(entries.as_slice()));
    }
}
