//! 隐藏控制台的查询命令，以及按次请求 UAC 的管理员命令。

use std::{fs, os::windows::process::CommandExt, process::{Command, Stdio}, sync::Mutex};

use anyhow::{Context, Result, bail};
use windows::{
    core::{HSTRING, Owned, PCWSTR, w},
    Win32::{
        Foundation::ERROR_CANCELLED,
        System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject},
        UI::{Shell::{IsUserAnAdmin, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW}, WindowsAndMessaging::SW_HIDE},
    },
};

use super::CREATE_NO_WINDOW;

static COMMAND_LOCK: Mutex<()> = Mutex::new(());

/// 创建隐藏的 PowerShell 命令，并统一使用 UTF-8 输出。
pub(crate) fn powershell_command(script: &str) -> Command {
    let mut command = Command::new("powershell.exe");
    let script = format!("[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8; {script}");
    command.creation_flags(CREATE_NO_WINDOW);
    command.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script]);
    tracing::info!("Windows command: powershell.exe -NoProfile -ExecutionPolicy Bypass -Command {}", script);
    command
}

/// 执行需要管理员权限的脚本；取消授权或命令失败时返回错误，临时文件随调用结束清理。
pub(crate) fn run_admin_script(script: &str) -> Result<()> {
    let _guard = COMMAND_LOCK.try_lock().map_err(|_| anyhow::anyhow!("另一个修改操作正在执行，请稍后再试"))?;
    let directory = tempfile::tempdir().context("create command directory failed")?;
    let script_path = directory.path().join("command.ps1");
    let result_path = directory.path().join("result.txt");
    let result_literal = result_path.to_string_lossy().replace('\'', "''");
    let contents = format!("\u{feff}$ErrorActionPreference = 'Stop'\ntry {{\n    $output = & {{\n{script}\n        if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) {{ throw \"命令执行失败，退出码 $LASTEXITCODE\" }}\n    }} 2>&1 | Out-String\n    [System.IO.File]::WriteAllText('{result_literal}', '')\n    exit 0\n}} catch {{\n    [System.IO.File]::WriteAllText('{result_literal}', ($_ | Out-String))\n    exit 1\n}}\n");
    fs::write(&script_path, contents).context("write command script failed")?;
    let powershell = std::path::PathBuf::from(std::env::var_os("SystemRoot").context("SystemRoot is not set")?).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    let exit_code = if unsafe { IsUserAnAdmin().as_bool() } {
        Command::new(&powershell).creation_flags(CREATE_NO_WINDOW)
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]).arg(&script_path)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .status().context("run administrator command failed")?.code().unwrap_or(1) as u32
    } else {
        let executable = HSTRING::from(powershell.as_os_str());
        let parameters = HSTRING::from(format!("-NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{}\"", script_path.display()));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(executable.as_ptr()),
            lpParameters: PCWSTR(parameters.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        if let Err(err) = unsafe { ShellExecuteExW(&mut info) } {
            if err.code() == windows::core::HRESULT::from_win32(ERROR_CANCELLED.0) {
                bail!("已取消管理员授权，操作未执行");
            }
            return Err(err).context("请求管理员权限失败");
        }
        if info.hProcess.is_invalid() {
            bail!("未取得管理员命令的进程句柄");
        }
        let process = unsafe { Owned::new(info.hProcess) };
        if unsafe { WaitForSingleObject(*process, INFINITE) }.0 != 0 {
            bail!("等待管理员命令失败");
        }
        let mut exit_code = 1;
        unsafe { GetExitCodeProcess(*process, &mut exit_code) }.context("read command exit code failed")?;
        exit_code
    };
    let result = fs::read_to_string(&result_path).context("读取命令执行结果失败")?;
    if exit_code != 0 {
        bail!("{}", if result.trim().is_empty() { format!("命令执行失败，退出码 {exit_code}") } else { result.trim().to_string() });
    }
    Ok(())
}
