use std::{io, os::windows::io::AsRawHandle, ptr::null_mut, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt}, net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    sync::{Notify, mpsc, watch}, time::{Instant, sleep_until, timeout},
};
use windows_sys::Win32::{
    Foundation::*, Security::SECURITY_ATTRIBUTES,
    System::{Pipes::*, Services::*, Threading::*},
};
use anyhow::{Result, ensure};
use windows_sys::core::w;
use monix_core::{dimm, protocol::*};
#[cfg(test)]
const PIPE: &str = r"\\.\pipe\MonixMonitor.test.v1";
use crate::{EMBEDDED, Modules, fps, pawnio::{CpuSensor, DimmSensor}};

static STOP: Notify = Notify::const_new();
const PERIOD: Duration = Duration::from_millis(1500);

pub fn dispatch(modules: Option<Modules>) -> Result<()> {
    if let Some(modules) = modules {
        ensure!(EMBEDDED.set(modules).is_ok(), "服务已初始化");
    }
    let entries = [SERVICE_TABLE_ENTRYW { lpServiceName: NAME.cast_mut(), lpServiceProc: Some(main) }, Default::default()];
    if unsafe { StartServiceCtrlDispatcherW(entries.as_ptr()) } == 0 { return Err(io::Error::last_os_error().into()); }
    Ok(())
}

unsafe extern "system" fn control(code: u32, _: u32, _: *mut std::ffi::c_void, _: *mut std::ffi::c_void) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => STOP.notify_one(),
        SERVICE_CONTROL_INTERROGATE => (),
        _ => return ERROR_CALL_NOT_IMPLEMENTED,
    }
    NO_ERROR
}

unsafe extern "system" fn main(_: u32, _: *mut *mut u16) {
    let handle = unsafe { RegisterServiceCtrlHandlerExW(NAME, Some(control), null_mut()) };
    if handle.is_null() { return; }
    let report = |state, error| {
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS, dwCurrentState: state, dwWin32ExitCode: error,
            dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
            dwWaitHint: if matches!(state, SERVICE_START_PENDING | SERVICE_STOP_PENDING) { 10000 } else { 0 },
            ..Default::default()
        };
        unsafe { SetServiceStatus(handle, &status); }
    };
    report(SERVICE_START_PENDING, 0);
    monix_core::monitor::configure_monitor_thread();
    let result = std::panic::catch_unwind(|| -> Result<()> {
        tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            let pipe = listener(true)?;
            report(SERVICE_RUNNING, 0);
            let result = serve(pipe).await;
            report(SERVICE_STOP_PENDING, 0);
            let _ = fps::enable(false);
            result
        })
    });
    report(SERVICE_STOPPED, if matches!(result, Ok(Ok(()))) { 0 } else { ERROR_GEN_FAILURE });
}

fn listener(first: bool) -> Result<NamedPipeServer> {
    // 只授予本机交互用户读取和写入数据的权限，不授予创建管道实例的权限。
    #[cfg(test)]
    let acl = Descriptor::new(w!("D:P(A;;GA;;;SY)(A;;GA;;;OW)"))?;
    #[cfg(not(test))]
    let acl = Descriptor::new(w!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x120083;;;IU)"))?;
    let mut attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: acl.as_ptr(), bInheritHandle: 0,
    };
    Ok(unsafe { ServerOptions::new().first_pipe_instance(first).reject_remote_clients(true)
        .create_with_security_attributes_raw(format!("{PIPE}.{}", std::process::id()), (&mut attrs as *mut SECURITY_ATTRIBUTES).cast())? })
}

struct Client {
    session: u32,
    pid: u32,
    mask: u8,
    tx: watch::Sender<Option<Snapshot>>,
}

fn identity(pipe: &NamedPipeServer) -> Result<(u32, u32)> {
    let mut pid = 0;
    let mut session = 0;
    unsafe {
        let handle = pipe.as_raw_handle();
        ensure!(GetNamedPipeClientProcessId(handle, &mut pid) != 0 &&
            GetNamedPipeClientSessionId(handle, &mut session) != 0 && session != 0, "无效桌面会话");
        #[cfg(test)]
        if pid == std::process::id() { return Ok((session, pid)); }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        ensure!(!process.is_null(), "客户端不可用");
        let mut image = [0u16; 1024];
        let mut len = image.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, image.as_mut_ptr(), &mut len);
        CloseHandle(process);
        ensure!(ok != 0, "无法查询客户端");
        let image = String::from_utf16(&image[..len as usize])?;
        let exe = std::env::current_exe()?;
        let exe = if EMBEDDED.get().is_none() { exe.with_file_name("monix-rs.exe") } else { exe };
        ensure!(image.eq_ignore_ascii_case(&exe.to_string_lossy()), "客户端路径与服务不一致");
    }
    Ok((session, pid))
}

async fn connection(mut pipe: NamedPipeServer, events: mpsc::Sender<Option<Client>>) -> Result<()> {
    let (session, pid) = identity(&pipe)?;
    let mut header = [0; 2];
    timeout(Duration::from_secs(2), pipe.read_exact(&mut header)).await??;
    let [version, mask] = header;
    ensure!(version == VERSION && mask != 0 && mask & !ALL == 0, "无效订阅");
    let (tx, mut rx) = watch::channel(None);
    events.send(Some(Client { session, pid, mask, tx })).await?;
    loop {
        tokio::select! {
            _ = pipe.read_u8() => break,
            changed = rx.changed() => {
                if changed.is_err() { break; }
                let Some(data) = rx.borrow_and_update().clone() else { continue; };
                if !matches!(timeout(Duration::from_secs(2), pipe.write_all(&data.encode(mask))).await, Ok(Ok(()))) { break; }
            }
        }
    }
    drop(rx);
    let _ = events.send(None).await;
    Ok(())
}

#[derive(Default)]
struct Sensors {
    cpu: Option<CpuSensor>,
    memory: Option<DimmSensor>,
    modules: Vec<dimm::DimmEntry>,
    data: Snapshot,
}

impl Sensors {
    fn update(&mut self, mask: u8) {
        self.data = Snapshot::default();
        if mask & (TEMP | POWER) != 0 {
            if self.cpu.is_none() { self.cpu = CpuSensor::open().ok(); }
            if let Some(cpu) = &mut self.cpu {
                let [temp, power] = cpu.sample(mask & TEMP != 0, mask & POWER != 0);
                self.data.temp = temp.max(-1.0).round() as i32;
                self.data.power = power.max(-1.0);
                if !temp.is_finite() && !power.is_finite() { self.cpu = None; }
            }
        } else { self.cpu = None; }
        if mask & DIMM != 0 {
            if self.modules.is_empty() { self.modules = dimm::enumerate(); }
            // 无法从 SMBus 地址可靠推断多条内存的插槽顺序。
            if self.memory.is_none() && let [module] = self.modules.as_slice() {
                self.memory = DimmSensor::open(module.generation).ok();
            }
            if let Some(sensor) = &mut self.memory {
                let mut temps = vec![-1; self.modules.len()];
                sensor.sample(&mut temps);
                for (dst, value) in self.data.dimms.iter_mut().zip(temps) { *dst = value as i8; }
            }
        } else { self.memory = None; }
    }
}

async fn serve(mut pipe: NamedPipeServer) -> Result<()> {
    let (tx, mut events) = mpsc::channel(16);
    let mut clients: Vec<Client> = Vec::new();
    let mut sensors = Sensors::default();
    let mut mask = 0;
    let mut next = Instant::now() + Duration::from_secs(10);
    let mut warmup = 0u8;
    let mut tracing = false;
    let limit = std::sync::Arc::new(tokio::sync::Semaphore::new(16));
    loop {
        tokio::select! {
            _ = STOP.notified() => break,
            connected = pipe.connect() => {
                connected?;
                let peer = std::mem::replace(&mut pipe, listener(false)?);
                if let Ok(permit) = limit.clone().try_acquire_owned() {
                    let sender = tx.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let _ = connection(peer, sender).await;
                    });
                }
                continue;
            }
            Some(event) = events.recv() => {
                if let Some(client) = event { clients.push(client); }
                clients.retain(|c| !c.tx.is_closed());
                let previous = mask;
                mask = clients.iter().fold(0, |bits, c| bits | c.mask);
                if mask == 0 {
                    fps::enable(false)?;
                    tracing = false;
                    sensors = Sensors::default();
                    next = Instant::now() + Duration::from_millis(400);
                    continue;
                }
                if mask & FPS != 0 && !tracing {
                    tracing = !cfg!(test) && fps::enable(true).is_ok();
                    warmup = if tracing { 8 } else { 0 };
                } else if mask & FPS == 0 && tracing {
                    fps::enable(false)?;
                    tracing = false;
                    warmup = 0;
                }
                if tracing {
                    fps::subscribe(clients.iter().filter(|c| c.mask & FPS != 0).map(|c| c.session),
                        clients.iter().map(|c| c.pid));
                }
                if previous != mask { sensors.update(mask); }
            }
            _ = sleep_until(next) => {
                if mask == 0 { break; }
                if tracing { fps::flush(); }
                if warmup == 0 { sensors.update(mask); }
            }
        }
        let mut rates = std::collections::HashMap::new();
        let mut ready = true;
        for client in &clients {
            let mut snapshot = sensors.data.clone();
            if client.mask & FPS != 0 {
                snapshot.fps = *rates.entry(client.session).or_insert_with(|| {
                    fps::sample(client.session, warmup > 0).map_or(-1, |v| v as i32)
                });
                ready &= snapshot.fps >= 0;
            }
            if client.mask & TEMP == 0 { snapshot.temp = -1; }
            if client.mask & POWER == 0 { snapshot.power = -1.0; }
            if client.mask & DIMM == 0 { snapshot.dimms = [-1; 8]; }
            let _ = client.tx.send(Some(snapshot));
        }
        warmup = if ready { 0 } else { warmup.saturating_sub(1) };
        next = Instant::now() + if warmup > 0 { Duration::from_millis(65) } else { PERIOD };
    }
    Ok(())
}

#[cfg(test)]
mod tests;
