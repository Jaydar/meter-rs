//! Windows 平台操作，按窗口、系统功能和命令执行分类。

mod command;
pub(crate) mod dimm;
pub(crate) mod drive;
pub(crate) mod fps;
pub(crate) mod gpu;
pub(crate) mod pawnio;
mod system;
mod window;

pub(crate) use command::{powershell_command, run_admin_script};
pub use system::{clean_memory, is_auto_start, restart_explorer, set_auto_start, set_prevent_sleep, trim_memory, turn_off_display};
pub use window::{MAIN_HWND, center_window, get_hwnd_by_window_handle, get_monitor_area, get_size, get_taskbar_height, get_work_area, hide_app_taskbar, install_window_hook, set_menu_theme, set_mouse_passthrough, uninstall_window_hook};

pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;
