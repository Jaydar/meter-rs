use std::{os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle}, io, ptr::{null, null_mut}, thread, time::Duration};
use anyhow::{Context, Result, bail, ensure};
use windows::{core::{HSTRING, PCWSTR}, Win32::{
    System::{Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE}},
    UI::{Shell::*, WindowsAndMessaging::{MessageBoxW, MB_YESNO, MB_ICONQUESTION, IDYES}},
}};
use windows_sys::{core::w, Win32::{
    Foundation::*, Security::DACL_SECURITY_INFORMATION, System::Services::*,
}};
use monix_core::protocol::{Descriptor, NAME, FPS};

struct Handle(SC_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseServiceHandle(self.0); }
    }
}

fn service_command() -> Result<String> {
    let exe = std::env::current_exe()?;
    if cfg!(feature = "installed") {
        Ok(format!("\"{}\"", exe.with_file_name("monix-service.exe").display()))
    } else {
        Ok(format!("\"{}\" --service", exe.display()))
    }
}

fn open(access: u32) -> Result<Option<Handle>> {
    unsafe {
        let scm = Handle(OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT));
        if scm.0.is_null() { return Err(io::Error::last_os_error().into()); }
        let handle = OpenServiceW(scm.0, NAME, access | SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS);
        if handle.is_null() {
            if GetLastError() == ERROR_SERVICE_DOES_NOT_EXIST { return Ok(None); }
            return Err(io::Error::last_os_error().into());
        }
        let service = Handle(handle);
        let mut buffer = [0u64; 1024];
        let config = buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
        if QueryServiceConfigW(handle, config, 8192, &mut 0) == 0 { return Err(io::Error::last_os_error().into()); }
        let expected = service_command()?;
        ensure!((*config).dwServiceType == SERVICE_WIN32_OWN_PROCESS &&
            PCWSTR((*config).lpBinaryPathName).to_string()? == expected, "同名服务不属于 Monix");
        Ok(Some(service))
    }
}

impl Handle {
    fn status(&self) -> Result<SERVICE_STATUS_PROCESS> {
        let mut status = SERVICE_STATUS_PROCESS::default();
        unsafe {
            if QueryServiceStatusEx(self.0, SC_STATUS_PROCESS_INFO, (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
                size_of::<SERVICE_STATUS_PROCESS>() as u32, &mut 0) == 0 {
                return Err(io::Error::last_os_error().into());
            }
        }
        Ok(status)
    }

    fn stop(&self) -> Result<()> {
        for _ in 0..100 {
            match self.status()?.dwCurrentState {
                SERVICE_STOPPED => return Ok(()),
                SERVICE_RUNNING => unsafe {
                    if ControlService(self.0, SERVICE_CONTROL_STOP, &mut SERVICE_STATUS::default()) == 0 && GetLastError() != ERROR_SERVICE_NOT_ACTIVE {
                        return Err(io::Error::last_os_error().into());
                    }
                },
                _ => (),
            }
            thread::sleep(Duration::from_millis(100));
        }
        bail!("等待服务停止超时")
    }
}

pub(super) fn start() -> Result<u32> {
    let service = open(SERVICE_START)?.context("尚未安装采集服务")?;
    let mut started = false;
    for _ in 0..100 {
        let status = service.status()?;
        match status.dwCurrentState {
            SERVICE_RUNNING if status.dwProcessId != 0 => return Ok(status.dwProcessId),
            SERVICE_STOPPED => unsafe {
                ensure!(!started, "采集服务启动后意外退出");
                started = true;
                if StartServiceW(service.0, 0, null()) == 0 && GetLastError() != ERROR_SERVICE_ALREADY_RUNNING {
                    return Err(io::Error::last_os_error().into());
                }
            },
            _ => (),
        }
        thread::sleep(Duration::from_millis(100));
    }
    bail!("等待服务启动超时")
}

fn elevate(executable: &std::path::Path, args: &str) -> Result<OwnedHandle> {
    let params = HSTRING::from(args);
    let exe = HSTRING::from(executable.as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(w!("runas")),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: 0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info)?;
        ensure!(!info.hProcess.is_invalid(), "未取得安装进程");
        Ok(OwnedHandle::from_raw_handle(info.hProcess.0))
    }
}

pub(crate) fn installed() -> Option<bool> {
    match open(0) {
        Ok(service) => Some(service.is_some()),
        Err(_) => None,
    }
}

pub(crate) fn manage_exe(exe: &std::path::Path, install: bool) -> Result<()> {
    let process = elevate(exe, if install { "--install-service" } else { "--remove-service" })?;
    let handle = windows::Win32::Foundation::HANDLE(process.as_raw_handle());
    unsafe {
        ensure!(WaitForSingleObject(handle, INFINITE).0 == WAIT_OBJECT_0, "等待安装进程失败");
        let mut code = 1;
        GetExitCodeProcess(handle, &mut code)?;
        ensure!(code == 0, "采集服务操作失败");
    }
    Ok(())
}

pub(crate) fn manage(install: bool) -> Result<()> {
    if !unsafe { IsUserAnAdmin().as_bool() } {
        return manage_exe(&std::env::current_exe()?, install);
    }
    let command = service_command()?;
    let existing = open(SERVICE_ALL_ACCESS)?;
    if let Some(service) = &existing {
        service.stop()?;
    } else if !install {
        return Ok(());
    }
    if !install {
        let service = existing.unwrap();
        unsafe {
            if DeleteService(service.0) == 0 { return Err(io::Error::last_os_error().into()); }
        }
        return Ok(());
    }
    let service = if let Some(service) = existing { service } else {
        let command = HSTRING::from(command);
        unsafe {
            let scm = Handle(OpenSCManagerW(null(), null(), SC_MANAGER_CREATE_SERVICE));
            if scm.0.is_null() { return Err(io::Error::last_os_error().into()); }
            let handle = CreateServiceW(scm.0, NAME, NAME, SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS, SERVICE_DEMAND_START, SERVICE_ERROR_NORMAL,
                command.as_ptr(), null(), null_mut(), null(), null(), null());
            if handle.is_null() { return Err(io::Error::last_os_error().into()); }
            Handle(handle)
        }
    };
    // 交互用户仅允许查询配置、状态和启动，无权更改服务、停止其他用户的采集。
    let acl = Descriptor::new(w!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;CCLCRP;;;IU)"))?;
    unsafe {
        if SetServiceObjectSecurity(service.0, DACL_SECURITY_INFORMATION, acl.as_ptr()) == 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub(crate) fn prepare(added: u8) -> Result<bool> {
    if open(0)?.is_none() {
        let text = HSTRING::from(format!("注册按需启动的 Monix 采集服务？\n服务命令：\n{}", service_command()?));
        if unsafe { MessageBoxW(None, &text, PCWSTR(w!("Monix")), MB_ICONQUESTION | MB_YESNO) } != IDYES {
            return Ok(false);
        }
        manage(true)?;
    }
    if added & !FPS != 0 && !crate::win32::setup::install()? { return Ok(false); }
    Ok(true)
}
