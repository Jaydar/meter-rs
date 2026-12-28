//! 原生窗口创建、任务栏样式、跨屏 DPI 和屏幕坐标。

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};

use anyhow::{Context, Result, bail};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::ComponentHandle;
use tracing::error;
use windows::{
    core::{s, w},
    Win32::{
        Foundation::{HWND, LPARAM, RECT, WPARAM},
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
        System::{
            LibraryLoader::{GetProcAddress, LoadLibraryA},
            Threading::{GetCurrentProcess, GetCurrentThreadId, PROCESS_CREATION_FLAGS, PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetPriorityClass, SetProcessInformation},
        },
        UI::{
            Shell::SetWindowSubclass,
            WindowsAndMessaging::{CBT_CREATEWNDW, CallNextHookEx, FindWindowW, GWL_EXSTYLE, GetClassNameW, GetWindowLongPtrW, GetWindowRect, HCBT_CREATEWND, HHOOK, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, SetWindowsHookExW, UnhookWindowsHookEx, WH_CBT, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT},
        },
    },
};

use crate::{tray, ui};

pub static MAIN_HWND: AtomicUsize = AtomicUsize::new(0);
static WINDOW_HOOK: AtomicIsize = AtomicIsize::new(0);
static APP_MODE: AtomicBool = AtomicBool::new(true);

/// 处理当前 UI 线程的窗口创建：App 隐藏任务栏，其他页面安装 DPI 修补。
unsafe extern "system" fn window_hook_proc(code: i32, w_param: WPARAM, l_param: LPARAM) -> windows::Win32::Foundation::LRESULT {
    if code == HCBT_CREATEWND as i32 {
        // 获取窗口句柄
        let hwnd = HWND(w_param.0 as _);
        let mut class_name = [0u16; 256];
        let len = unsafe { GetClassNameW(hwnd, &mut class_name) };
        let name = String::from_utf16_lossy(&class_name[..len as usize]);

        // 判断主窗口
        if name.contains("Window Class") {
            let first_window = MAIN_HWND.load(Ordering::Relaxed) == 0;
            if APP_MODE.load(Ordering::Relaxed) && first_window {
                unsafe {
                    let creation = &mut *(l_param.0 as *mut CBT_CREATEWNDW);
                    (*creation.lpcs).dwExStyle &= !WS_EX_APPWINDOW;
                    (*creation.lpcs).dwExStyle |= WS_EX_TOOLWINDOW;
                    if !windows::Win32::UI::Shell::SetWindowSubclass(hwnd, Some(app_taskbar_proc), 1, 0).as_bool() {
                        error!("install App taskbar style protection during creation failed");
                    }
                }
            } else if !unsafe { windows::Win32::UI::Shell::SetWindowSubclass(hwnd, Some(page_dpi_proc), 2, 0) }.as_bool() {
                error!("install page DPI handling failed");
            }
            if !first_window {
                return unsafe { CallNextHookEx(None, code, w_param, l_param) };
            }
            let hwnd = hwnd.0 as usize;
            MAIN_HWND.store(hwnd, Ordering::Release);
            if APP_MODE.load(Ordering::Relaxed) {
                let _ = slint::invoke_from_event_loop(|| ui::use_view::<crate::view::AppView>().set_position());
                tray::setup();
            }

            unsafe {
                // 获取进程
                let handle = GetCurrentProcess();


                // 降低进程优先级，避免监控刷新影响前台程序。
                if let Err(err) = SetPriorityClass(handle, PROCESS_CREATION_FLAGS(0x40)) {
                    error!("Failed to set process priority: {}", err);
                }

                // 开启 Windows 进程电源节流，后台运行时减少 CPU 调度压力。
                let mut throttling = PROCESS_POWER_THROTTLING_STATE {
                    Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                    ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                    StateMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                };

                if let Err(err) = SetProcessInformation(
                    handle,
                    ProcessPowerThrottling,
                    &mut throttling as *mut _ as *mut _,
                    std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
                ) {
                    error!("Failed to set process power throttling: {}", err);
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, w_param, l_param) }
}

/// 安装 UI 线程窗口钩子；调试模式下第一个窗口也是普通页面。
pub fn install_window_hook(app_mode: bool) {
    APP_MODE.store(app_mode, Ordering::Relaxed);
    match unsafe { SetWindowsHookExW(WH_CBT, Some(window_hook_proc), None, GetCurrentThreadId()) } {
        Ok(hook) => WINDOW_HOOK.store(hook.0 as isize, Ordering::SeqCst),
        Err(err) => error!("install window hook failed: {}", err),
    }
}

/// 事件循环结束后卸载钩子，运行期间继续处理新创建的页面。
pub fn uninstall_window_hook() {
    let handle = WINDOW_HOOK.swap(0, Ordering::SeqCst);
    if handle != 0 {
        if let Err(err) = unsafe { UnhookWindowsHookEx(HHOOK(handle as _)) } {
            error!("uninstall window hook failed: {}", err);
        }
    }
}

/// 保护 App 的工具窗口样式，防止后端更新样式时重新显示任务栏按钮。
///
/// # Safety
/// 仅供本线程的窗口子类回调调用，消息参数必须来自 Windows。
unsafe extern "system" fn app_taskbar_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, subclass_id: usize, _data: usize) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::{Shell::{DefSubclassProc, RemoveWindowSubclass}, WindowsAndMessaging::{RegisterWindowMessageW, STYLESTRUCT, WM_NCDESTROY, WM_STYLECHANGING, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW}};
    static TASKBAR_BUTTON_CREATED: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let taskbar_message = *TASKBAR_BUTTON_CREATED.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) });
    if message == WM_STYLECHANGING && wparam.0 as i32 == GWL_EXSTYLE.0 && lparam.0 != 0 {
        let style = unsafe { &mut *(lparam.0 as *mut STYLESTRUCT) };
        style.styleNew = (style.styleNew & !WS_EX_APPWINDOW.0) | WS_EX_TOOLWINDOW.0;
    } else if taskbar_message != 0 && message == taskbar_message {
        let handle = hwnd.0 as usize;
        let _ = slint::invoke_from_event_loop(move || {
            if let Err(err) = hide_app_taskbar(handle) {
                error!("hide recreated App taskbar entry failed: {}", err);
            }
        });
    } else if message == WM_NCDESTROY {
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(app_taskbar_proc), subclass_id) };
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// 跨屏 DPI 切换时使用系统建议的外框，防止后端把窗口推回原显示器。
///
/// # Safety
/// 仅供窗口所属线程调用；消息中的 RECT、WINDOWPOS 必须是 Windows 提供的有效指针。
unsafe extern "system" fn page_dpi_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, subclass_id: usize, data: usize) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::{Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass}, WindowsAndMessaging::{WINDOWPOS, WM_DPICHANGED, WM_NCDESTROY, WM_WINDOWPOSCHANGING}};
    if message == WM_DPICHANGED && lparam.0 != 0 {
        let suggested = unsafe { *(lparam.0 as *const RECT) };
        if !unsafe { SetWindowSubclass(hwnd, Some(page_dpi_proc), subclass_id, &suggested as *const RECT as usize) }.as_bool() {
            error!("save page DPI bounds failed");
            return unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        }
        let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        let _ = unsafe { SetWindowSubclass(hwnd, Some(page_dpi_proc), subclass_id, data) };
        return result;
    }
    if message == WM_WINDOWPOSCHANGING && data != 0 && lparam.0 != 0 {
        let suggested = unsafe { &*(data as *const RECT) };
        let position = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
        if !position.flags.contains(SWP_NOMOVE) {
            position.x = suggested.left;
            position.y = suggested.top;
        }
        if !position.flags.contains(SWP_NOSIZE) {
            position.cx = suggested.right - suggested.left;
            position.cy = suggested.bottom - suggested.top;
        }
    } else if message == WM_NCDESTROY {
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(page_dpi_proc), subclass_id) };
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// 从已创建的 Slint 窗口取得 HWND；原生窗口尚未就绪时返回 None。
pub fn get_hwnd_by_window_handle<C: ComponentHandle>(view: &C) -> Option<HWND> {
    let provider = view.window().window_handle();
    match provider.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as _)),
        _ => None,
    }
}

/// 隐藏 App 的任务栏入口，并保护工具窗口样式。
pub fn hide_app_taskbar(hwnd: usize) -> Result<()> {
    let hwnd = HWND(hwnd as _);
    use windows::Win32::{System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize}, UI::Shell::{ITaskbarList, TaskbarList}};
    unsafe {
        if !SetWindowSubclass(hwnd, Some(app_taskbar_proc), 1, 0).as_bool() {
            bail!("install App taskbar style protection failed");
        }
        let style = (GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & !(WS_EX_APPWINDOW.0 as isize)) | WS_EX_TOOLWINDOW.0 as isize;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style);
        SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED)?;
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let result = (|| -> windows::core::Result<()> {
            let taskbar: ITaskbarList = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
            taskbar.HrInit()?;
            taskbar.DeleteTab(hwnd)
        })();
        if initialized {
            CoUninitialize();
        }
        result.context("hide App taskbar entry failed")
    }
}

/// 取得窗口所在屏幕的工作区，坐标为物理像素，不包含任务栏。
pub fn get_work_area(hwnd: usize) -> Option<(i32, i32, i32, i32)> {
    let hwnd = HWND(hwnd as _);
    let h_monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO::default();
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(h_monitor, &mut mi).as_bool() } {
        return Some((mi.rcWork.left, mi.rcWork.top, mi.rcWork.right, mi.rcWork.bottom));
    }
    None
}

/// 取得窗口所在屏幕的完整矩形，坐标为物理像素。
pub fn get_monitor_area(hwnd: usize) -> Option<(i32, i32, i32, i32)> {
    let hwnd = HWND(hwnd as _);
    let h_monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO::default();
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(h_monitor, &mut mi).as_bool() } {
        return Some((mi.rcMonitor.left, mi.rcMonitor.top, mi.rcMonitor.right, mi.rcMonitor.bottom));
    }
    None
}

/// 读取任务栏高度；没有可用任务栏窗口时按屏幕工作区推算。
pub fn get_taskbar_height(hwnd: usize) -> Option<i32> {
    let mut tray_rect = RECT::default();
    let tray_hwnd = unsafe { FindWindowW(w!("Shell_TrayWnd"), None).ok()? };
    if unsafe { GetWindowRect(tray_hwnd, &mut tray_rect).is_ok() } {
        let height = tray_rect.bottom - tray_rect.top;
        if height > 0 {
            return Some(height);
        }
    }

    let hwnd = HWND(hwnd as _);
    let h_monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO::default();
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(h_monitor, &mut mi).as_bool() } {
        let bottom_height = (mi.rcMonitor.bottom - mi.rcWork.bottom).max(0);
        let top_height = (mi.rcWork.top - mi.rcMonitor.top).max(0);
        return Some(bottom_height.max(top_height));
    }
    None
}

/// 取得窗口外框的屏幕坐标，依次返回左、上、右、下。
pub fn get_size(hwnd: usize) -> Option<(i32, i32, i32, i32)> {
    let hwnd = HWND(hwnd as _);
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect).is_ok() } {
        return Some((rect.left, rect.top, rect.right, rect.bottom));
    }
    None
}

/// 切换窗口的鼠标穿透状态，保留原有扩展样式。
pub fn set_mouse_passthrough(hwnd: usize, enable: bool) {
    let hwnd = HWND(hwnd as _);
    unsafe {
        let mut style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        style |= WS_EX_LAYERED.0 as isize;
        if enable {
            style |= WS_EX_TRANSPARENT.0 as isize;
        } else {
            style &= !(WS_EX_TRANSPARENT.0 as isize);
        }
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style);
        if let Err(err) = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE) {
            error!("SetWindowPos failed: {}", err);
        }
    }
}

/// 在主窗口所在屏幕居中显示页面，单页调试时使用页面所在屏幕。
pub fn center_window<C: ComponentHandle>(view: &C) {
    let mut hwnd = MAIN_HWND.load(Ordering::Relaxed);
    if hwnd == 0 {
        let Some(handle) = get_hwnd_by_window_handle(view) else { return; };
        hwnd = handle.0 as usize;
    }
    let Some((left, top, right, bottom)) = get_work_area(hwnd) else { return; };
    let window = view.window();
    let size = window.size();
    let x = (left + (right - left - size.width as i32) / 2).max(left);
    let y = (top + (bottom - top - size.height as i32) / 2).max(top);
    window.set_position(slint::PhysicalPosition::new(x, y));
}

/// 根据软件主题设置更新原生菜单配色。
pub fn set_menu_theme(theme_mode: ui::ThemeMode) {
    unsafe {
        let Ok(module) = LoadLibraryA(s!("uxtheme.dll")) else {
            return;
        };
        type SetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;
        type FlushMenuThemes = unsafe extern "system" fn();
        let mode = match theme_mode {
            ui::ThemeMode::System => 1,
            ui::ThemeMode::Dark => 2,
            ui::ThemeMode::Light => 3,
        };
        if let Some(handle) = GetProcAddress(module, windows::core::PCSTR(135usize as _)) {
            let set_preferred_app_mode: SetPreferredAppMode = std::mem::transmute(handle);
            set_preferred_app_mode(mode);
        }
        if let Some(handle) = GetProcAddress(module, windows::core::PCSTR(136usize as _)) {
            let flush_menu_themes: FlushMenuThemes = std::mem::transmute(handle);
            flush_menu_themes();
        }
    }
}
