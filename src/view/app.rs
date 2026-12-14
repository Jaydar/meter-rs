use std::sync::atomic::Ordering;

use anyhow::Result;
use slint::ComponentHandle;

use crate::{base, task, ui, view::ViewTrait, win32};

pub struct AppView {
    pub ui: ui::AppWindow,
}

impl ViewTrait for AppView {
    fn new() -> Self {
        let ui = ui::AppWindow::new().expect("create AppWindow failed");
        Self { ui }.bind_event()
    }

    fn show(&self) -> Result<()> {
        crate::base::config::load(&self.ui);
        // 在主屏创建窗口，待原生窗口就绪后再对齐工作区右下角。
        self.ui.window().set_position(slint::PhysicalPosition::new(0, 0));
        self.ui.show()?;
        let hwnd = win32::MAIN_HWND.load(Ordering::Relaxed);
        if hwnd != 0 && self.ui.global::<ui::ConfigStore>().get_mouse_passthrough() {
            win32::set_mouse_passthrough(hwnd, true);
        }
        self.ui.global::<ui::ConfigStore>().set_auto_start(win32::is_auto_start());
        task::start_monitor(&self.ui);
        Ok(())
    }

    fn set_theme(&self, theme_mode: ui::ThemeMode) {
        self.ui.global::<ui::ConfigStore>().set_theme_mode(theme_mode);
        self.ui.global::<ui::Theme>().set_mode(theme_mode);
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl AppView {
    /// 布局更新后隐藏 App 任务栏入口，并将窗口放到工作区右下角。
    pub fn set_position(&self) {
        let weak = self.ui.as_weak();

        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };

            {
                let hwnd = win32::MAIN_HWND.load(Ordering::Relaxed);
                if hwnd == 0 {
                    return;
                }
                if let Err(err) = win32::hide_app_taskbar(hwnd) {
                    tracing::error!("hide App taskbar entry failed: {}", err);
                }

                if ui.global::<ui::ConfigStore>().get_mouse_passthrough() {
                    win32::set_mouse_passthrough(hwnd, true);
                }

                if let Some((wa_left, wa_top, wa_right, wa_bottom)) = win32::get_work_area(hwnd) {
                    if let Some(taskbar_height) = win32::get_taskbar_height(hwnd) {
                        let scale_factor = ui.window().scale_factor();
                        ui.global::<ui::RuntimeStore>().set_taskbar_height(((taskbar_height as f32 - 6.0).max(1.0)) / scale_factor);
                    }
                    let size = ui.window().size();
                    let width = size.width as i32;
                    let height = size.height as i32;
                    let x = (wa_right - width).max(wa_left);
                    let y = (wa_bottom - height).max(wa_top);
                    ui.window().set_position(slint::PhysicalPosition::new(x, y));
                }
            }
        });
    }

    /// 绑定拖动、吸附和右键菜单事件。
    fn bind_event(self) -> Self {
        let weak = self.ui.as_weak();

        self.ui.on_win_move({
            let weak = weak.clone();
            move |delta_x, delta_y| {
                if let Some(view_inst) = weak.upgrade() {
                    let window = view_inst.window();
                    let scale_factor = window.scale_factor();
                    let logical_pos = window.position().to_logical(scale_factor);
                    window.set_position(slint::LogicalPosition::new(logical_pos.x + delta_x, logical_pos.y + delta_y));
                }
            }
        });

        self.ui.on_win_move_up({
            let weak = weak.clone();
            move || {
                if let Some(view_inst) = weak.upgrade() {
                    let height_bias = if view_inst.get_height_bias() == 0.0 { 0.1 } else { 0.0 };
                    view_inst.set_height_bias(height_bias);
                    if !view_inst.global::<ui::ConfigStore>().get_snap_to_edge() {
                        return;
                    }
                    let window = view_inst.window();
                    let hwnd = win32::MAIN_HWND.load(Ordering::Relaxed);
                    if hwnd == 0 {
                        return;
                    }
                    if let Some(size) = win32::get_size(hwnd) {
                        let cur_x = size.0;
                        let cur_y = size.1;
                        let width = size.2 - size.0;
                        let height = size.3 - size.1;

                        let snap_area = if view_inst.global::<ui::ConfigStore>().get_snap_mode() == ui::SnapMode::FullScreen { win32::get_monitor_area(hwnd) } else { win32::get_work_area(hwnd) };
                        if let Some((wa_left, wa_top, wa_right, wa_bottom)) = snap_area {
                            let mut target_x = cur_x;
                            let mut target_y = cur_y;
                            let snap_dist = 50;

                            if cur_x < (wa_left + snap_dist) {
                                target_x = wa_left;
                            } else if (cur_x + width) > (wa_right - snap_dist) {
                                target_x = wa_right - width;
                            }

                            if cur_y < (wa_top + snap_dist) {
                                target_y = wa_top;
                            } else if (cur_y + height) > (wa_bottom - snap_dist) {
                                target_y = wa_bottom - height;
                            }

                            if target_x != cur_x || target_y != cur_y {
                                window.set_position(slint::PhysicalPosition::new(target_x, target_y));
                            }
                        }
                    }
                }
            }
        });

        self.ui.on_show_context_menu(|| base::tray::show_context_menu());

        self
    }
}
