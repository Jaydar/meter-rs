use std::any::Any;

use crate::ui;

mod about;
mod app;
pub(crate) mod display;
mod mac_address;
mod port_proxy;
mod route_manager;

pub use about::AboutView;
pub use app::AppView;
pub use display::DisplayView;
pub use mac_address::MacAddressView;
pub use port_proxy::PortProxyView;
pub use route_manager::RouteManagerView;

/// 页面管理只负责创建、显示和主题同步，具体事件由页面自己绑定。
pub trait ViewTrait {
    /// 创建页面并绑定事件，不启动事件循环。
    fn new() -> Self where Self: Sized;
    /// 显示页面，并按需刷新数据。
    fn show(&self) -> anyhow::Result<()>;
    /// 应用软件设置中的主题模式。
    fn set_theme(&self, theme_mode: ui::ThemeMode);
    /// 从页面缓存中取回具体类型。
    fn as_any(&self) -> &dyn Any;
}
