use std::{fs, os::windows::fs::OpenOptionsExt};
use anyhow::{Context, Result, bail, ensure};
use windows::{
    core::{HSTRING, Owned, PCWSTR, w},
    Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject},
        UI::{Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW}, WindowsAndMessaging::{IDYES, MB_ICONQUESTION, MB_YESNO, MessageBoxW}},
    },
};

/// 仅响应用户主动开启的请求，开机和监控轮询都不会安装驱动。
pub(crate) fn install() -> Result<bool> {
    let path = monix_core::pawnio_path::library_path()?;
    if path.try_exists()? {
        return Ok(true);
    }
    if unsafe { MessageBoxW(None, w!("读取 CPU 温度、功耗或内存温度需要安装 PawnIO 2.2.0 驱动。驱动将保留在系统中，是否继续安装？"), w!("Monix"), MB_YESNO | MB_ICONQUESTION) } != IDYES {
        return Ok(false);
    }
    let dir = tempfile::tempdir()?;
    let setup = dir.path().join("PawnIO_setup.exe");
    let bytes = crate::resource!("PawnIO_setup.exe");
    fs::write(&setup, &bytes)?;
    // 授权期间保持只读共享，防止临时安装文件被替换。
    let _lock = fs::File::options().read(true).share_mode(1).open(&setup)?;
    ensure!(fs::read(&setup)? == bytes[..], "PawnIO 安装包校验失败");
    let file = HSTRING::from(setup.as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: w!("-install -silent"),
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).context("未完成 PawnIO 安装授权")?;
        ensure!(!info.hProcess.is_invalid(), "未取得安装程序句柄");
        let process = Owned::new(info.hProcess);
        ensure!(WaitForSingleObject(*process, INFINITE) == WAIT_OBJECT_0, "等待 PawnIO 安装失败");
        let mut code = 1;
        GetExitCodeProcess(*process, &mut code)?;
        match code {
            0 => ensure!(path.is_file(), "未找到已安装的 PawnIOLib.dll"),
            3010 => bail!("PawnIO 已安装，请重启系统后重新开启 CPU 温度或功耗"),
            _ => bail!("PawnIO 安装失败，退出码 {code}"),
        }
    }
    Ok(true)
}
