use std::{
    any::TypeId,
    cell::RefCell,
    collections::HashMap,
};

use crate::view::ViewTrait;

slint::include_modules!();

/// 设置页面主题；跟随系统时交由 Slint 响应系统配色变化。
pub fn set_theme<'a, C: slint::ComponentHandle>(view: &'a C, theme_mode: ThemeMode)
where
    ConfigStore<'a>: slint::Global<'a, C>,
    Theme<'a>: slint::Global<'a, C>,
    Palette<'a>: slint::Global<'a, C>,
{
    view.global::<ConfigStore>().set_theme_mode(theme_mode);
    view.global::<Theme>().set_mode(theme_mode);
    view.global::<Palette>().set_color_scheme(match theme_mode {
        ThemeMode::System => slint::language::ColorScheme::Unknown,
        ThemeMode::Dark => slint::language::ColorScheme::Dark,
        ThemeMode::Light => slint::language::ColorScheme::Light,
    });
}

impl ThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "dark" => Self::Dark,
            "light" => Self::Light,
            _ => Self::System,
        }
    }
}

impl SnapMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WorkArea => "work_area",
            Self::FullScreen => "full_screen",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "full_screen" => Self::FullScreen,
            _ => Self::WorkArea,
        }
    }
}

impl DisplayMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Simple => "simple",
            Self::Taskbar => "taskbar",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "simple" => Self::Simple,
            "taskbar" => Self::Taskbar,
            _ => Self::Normal,
        }
    }
}

/// 将网卡查询结果转换为页面使用的数据结构。
impl From<&crate::logic::NetworkAdapter> for NetworkAdapterEntry {
    fn from(adapter: &crate::logic::NetworkAdapter) -> Self {
        Self {
            id: adapter.id.clone().into(),
            name: adapter.name.clone().into(),
            interface_index: adapter.interface_index.clone().into(),
            gateway: adapter.gateway.clone().into(),
            current_mac: adapter.current_mac.clone().into(),
            mac: adapter.mac.clone().into(),
        }
    }
}

thread_local! {
    static VIEWS: RefCell<HashMap<TypeId, &'static dyn ViewTrait>> = RefCell::new(HashMap::new());
}

/// 按类型复用页面；页面保留到程序退出，关闭窗口时只隐藏。
pub fn use_view<T: 'static + ViewTrait>() -> &'static T {
    VIEWS.with(|views| {
        let mut views = views.borrow_mut();
        let page = *views.entry(TypeId::of::<T>()).or_insert_with(|| Box::leak(Box::new(T::new())));
        page.as_any().downcast_ref::<T>().expect("view type does not match its TypeId")
    })
}

/// 将主题设置同步到所有已经创建的页面。
pub fn update_theme(theme_mode: ThemeMode) {
    VIEWS.with(|views| {
        for page in views.borrow().values() {
            page.set_theme(theme_mode);
        }
    });
}
