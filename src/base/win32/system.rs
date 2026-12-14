//! 电源、内存清理、资源管理器和开机自启。

use std::{env, os::windows::process::CommandExt, process::Command};

use tracing::error;
use windows::{
    Win32::{
        Foundation::{CloseHandle, LPARAM, WPARAM},
        System::{
            Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS},
            Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
            ProcessStatus::EmptyWorkingSet,
            Threading::{GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, SetProcessWorkingSetSize},
        },
        UI::WindowsAndMessaging::{HWND_BROADCAST, SC_MONITORPOWER, SendMessageW, WM_SYSCOMMAND},
    },
};

use super::CREATE_NO_WINDOW;

/// 切换当前线程的休眠请求；启用时同时保持系统和显示器唤醒。
pub fn set_prevent_sleep(enable: bool) {
    unsafe {
        let flags = if enable { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS };
        if SetThreadExecutionState(flags).0 == 0 {
            error!("SetThreadExecutionState failed");
        }
    }
}

/// 向系统窗口广播关闭显示器的命令。
pub fn turn_off_display() {
    unsafe {
        let result = SendMessageW(HWND_BROADCAST, WM_SYSCOMMAND, Some(WPARAM(SC_MONITORPOWER as usize)), Some(LPARAM(2)));
        if result.0 == 0 {
            error!("SendMessageW monitor power failed");
        }
    }
}

/// 结束资源管理器后重新启动，用于刷新桌面和任务栏。
pub fn restart_explorer() {
    tracing::info!("Windows command: taskkill /F /IM explorer.exe");
    match Command::new("taskkill").creation_flags(CREATE_NO_WINDOW).args(["/F", "/IM", "explorer.exe"]).status() {
        Ok(status) if status.success() => {}
        Ok(status) => error!("taskkill explorer.exe failed with status {}", status),
        Err(err) => error!("run taskkill explorer.exe failed: {}", err),
    }
    tracing::info!("Windows command: explorer.exe");
    if let Err(err) = Command::new("explorer.exe").creation_flags(CREATE_NO_WINDOW).spawn() {
        error!("start explorer.exe failed: {}", err);
    }
}

/// 在后台尝试收缩各进程工作集，跳过无权访问的进程。
pub fn clean_memory() {
    tokio::task::spawn_blocking(|| unsafe {
        match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            Ok(snapshot) => {
            let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };

            if Process32FirstW(snapshot, &mut entry).is_ok() {
                loop {
                    let pid = entry.th32ProcessID;
                    if pid != 0 {
                        if let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA, false, pid) {
                            if let Err(err) = SetProcessWorkingSetSize(process, usize::MAX, usize::MAX) {
                                error!("SetProcessWorkingSetSize for process {} failed: {}", pid, err);
                            }
                            if let Err(err) = EmptyWorkingSet(process) {
                                error!("EmptyWorkingSet for process {} failed: {}", pid, err);
                            }
                            if let Err(err) = CloseHandle(process) {
                                error!("close process {} handle failed: {}", pid, err);
                            }
                        } else {
                            error!("open process {} for memory cleanup failed", pid);
                        }
                    }

                    if Process32NextW(snapshot, &mut entry).is_err() {
                        break;
                    }
                }
            }

            if let Err(err) = CloseHandle(snapshot) {
                error!("close process snapshot failed: {}", err);
            }
            }
            Err(err) => error!("create process snapshot failed: {}", err),
        }

        trim_memory();
    });
}

/// 收缩当前进程的工作集，失败时只记录日志。
pub fn trim_memory() {
    unsafe {
        let handle = GetCurrentProcess();
        if let Err(err) = SetProcessWorkingSetSize(handle, usize::MAX, usize::MAX) {
            error!("SetProcessWorkingSetSize failed: {}", err);
        }
        if let Err(err) = EmptyWorkingSet(handle) {
            error!("EmptyWorkingSet failed: {}", err);
        }
    }
}

/// 检查当前用户的 Run 注册表项中是否存在 Meter RS。
pub fn is_auto_start() -> bool {
    let app_name = "Meter RS";
    tracing::info!("Windows command: reg query ... /v {}", app_name);
    let status = reg_command().args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", app_name]).output();
    match status {
        Ok(output) => {
            if !output.status.success() {
                error!("reg query auto start failed: {}", String::from_utf8_lossy(&output.stderr).trim());
            }
            output.status.success()
        }
        Err(err) => {
            error!("run reg query auto start failed: {}", err);
            false
        }
    }
}

/// 添加或移除当前用户的开机自启项。
pub fn set_auto_start(enable: bool) {
    let app_name = "Meter RS";
    if enable {
        if let Ok(current_exe) = env::current_exe() {
            let exe_path = current_exe.to_str().unwrap_or("");
            tracing::info!("Windows command: reg add ... /v {} /d {} /f", app_name, exe_path);
            match reg_command().args(["add", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", app_name, "/t", "REG_SZ", "/d", exe_path, "/f"]).status() {
                Ok(status) if status.success() => {}
                Ok(status) => error!("reg add auto start failed with status {}", status),
                Err(err) => error!("run reg add auto start failed: {}", err),
            }
        }
    } else {
        match reg_command().args(["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", app_name, "/f"]).status() {
            Ok(status) if status.success() => {}
            Ok(status) => error!("reg delete auto start failed with status {}", status),
            Err(err) => error!("run reg delete auto start failed: {}", err),
        }
    }
}

/// 创建不显示控制台窗口的 reg 命令。
fn reg_command() -> Command {
    let mut command = Command::new("reg");
    command.creation_flags(CREATE_NO_WINDOW);
    tracing::info!("Windows command: reg");
    command
}
