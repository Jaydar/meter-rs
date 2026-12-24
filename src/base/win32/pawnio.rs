//! PawnIO 2.2.0，只读 CPU 温度、封装能耗和内存温度。
use std::{ffi::c_char, fs, os::windows::fs::OpenOptionsExt, path::PathBuf};

use anyhow::{Context, Result, bail, ensure};
use libloading::Library;
use windows::{
    core::{HRESULT, HSTRING, Owned, PCWSTR, w},
    Win32::{
        Foundation::{HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0},
        System::{Com::CoTaskMemFree, Threading::{CreateMutexW, GetExitCodeProcess, INFINITE, ReleaseMutex, WaitForSingleObject}},
        UI::{Shell::{FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHGetKnownFolderPath, ShellExecuteExW}, WindowsAndMessaging::{IDYES, MB_ICONQUESTION, MB_YESNO, MessageBoxW}},
    },
};

use crate::base::register::{amd_zen, intel};

fn library_path() -> Result<PathBuf> {
    let folder = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)? };
    let path = unsafe { folder.to_string() };
    unsafe { CoTaskMemFree(Some(folder.0.cast())) };
    Ok(PathBuf::from(path?).join(r"PawnIO\PawnIOLib.dll"))
}

/// 仅响应用户主动开启的请求，开机和监控轮询都不会安装驱动。
fn install() -> Result<bool> {
    let path = library_path()?;
    if path.try_exists()? {
        return Ok(true);
    }
    if unsafe { MessageBoxW(None, w!("读取 CPU 温度或功耗需要安装 PawnIO 2.2.0 驱动。驱动将保留在系统中，是否继续安装？"), w!("Meter RS"), MB_YESNO | MB_ICONQUESTION) } != IDYES {
        return Ok(false);
    }
    let dir = tempfile::tempdir()?;
    let setup = dir.path().join("PawnIO_setup.exe");
    let bytes = include_bytes!("../../../PawnIO_setup.exe");
    fs::write(&setup, bytes)?;
    // 授权期间保持只读共享，防止临时安装文件被替换。
    let _lock = fs::File::options().read(true).share_mode(1).open(&setup)?;
    ensure!(fs::read(&setup)? == bytes.as_slice(), "PawnIO 安装包校验失败");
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

// 普通权限被拒绝时，单独授权只读进程。每次收到固定采样信号只返回一次采样。
use std::{io::{Read, Write}, os::windows::io::FromRawHandle, sync::Mutex, time::{Duration, Instant}};
use windows::Win32::{Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX}, System::Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PeekNamedPipe}};

static READER: Mutex<Option<fs::File>> = Mutex::new(None);

pub(crate) fn stop_reader() {
    READER.lock().unwrap().take();
}

pub(crate) fn using_reader() -> bool {
    READER.lock().unwrap().is_some()
}

pub(crate) fn reader_sample(temp: bool, power: bool) -> Option<[f32; 2]> {
    use std::os::windows::io::AsRawHandle;
    let mut pipe = READER.lock().unwrap().as_ref()?.try_clone().ok()?;
    pipe.write_all(&[temp as u8 | ((power as u8) << 1)]).ok()?;
    let mut bytes = [0; 8];
    let start = std::time::Instant::now();
    loop {
        let mut available = 0;
        unsafe { PeekNamedPipe(HANDLE(pipe.as_raw_handle()), None, 0, None, Some(&mut available), None) }.ok()?;
        if available >= 8 {
            pipe.read_exact(&mut bytes).ok()?;
            break;
        }
        if start.elapsed() >= Duration::from_millis(150) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    Some([f32::from_le_bytes(bytes[..4].try_into().ok()?), f32::from_le_bytes(bytes[4..].try_into().ok()?)])
}

pub(crate) fn prepare() -> Result<bool> {
    if !install()? {
        return Ok(false);
    }
    match CpuSensor::open() {
        Ok(_) => return Ok(true),
        Err(err) if err.downcast_ref::<windows::core::Error>().is_some_and(|e| e.code() == HRESULT::from_win32(5)) => (),
        Err(err) => return Err(err),
    }
    let id = std::process::id();
    let name = HSTRING::from(format!(r"\\.\pipe\Meter-rs-temp-{id}"));
    let exe = HSTRING::from(std::env::current_exe()?.as_os_str());
    let args = HSTRING::from(format!("--cpu-temp-reader {id}"));
    unsafe {
        let handle = CreateNamedPipeW(&name, PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_REJECT_REMOTE_CLIENTS, 1, 64, 64, 0, None);
        ensure!(!handle.is_invalid(), "创建传感器通道失败：{}", windows::core::Error::from_thread());
        let mut pipe = fs::File::from_raw_handle(handle.0);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            ..Default::default()
        };
        ShellExecuteExW(&mut info).context("未完成 CPU 传感器授权")?;
        ensure!(!info.hProcess.is_invalid(), "未取得传感器进程句柄");
        let process = Owned::new(info.hProcess);
        for _ in 0..100 {
            let mut available = 0;
            if PeekNamedPipe(handle, None, 0, None, Some(&mut available), None).is_ok() && available >= 1 {
                let mut client = 0;
                windows::Win32::System::Pipes::GetNamedPipeClientProcessId(handle, &mut client)?;
                ensure!(client == windows::Win32::System::Threading::GetProcessId(*process), "传感器通道来源不匹配");
                let mut ready = [0];
                pipe.read_exact(&mut ready)?;
                ensure!(ready == [1], "传感器进程初始化失败");
                *READER.lock().unwrap() = Some(pipe);
                return Ok(true);
            }
            ensure!(WaitForSingleObject(*process, 50) != WAIT_OBJECT_0, "传感器进程未能读取 PawnIO，请检查驱动和 CPU 支持情况");
        }
    }
    bail!("等待 CPU 传感器超时")
}

pub(crate) fn run_reader(id: u32) -> Result<()> {

    use windows::Win32::Storage::FileSystem::{SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT};
    let mut pipe = fs::File::options().read(true).write(true).security_qos_flags((SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS).0)
        .open(format!(r"\\.\pipe\Meter-rs-temp-{id}"))?;
    crate::task::configure_monitor_thread();
    let mut sensor = CpuSensor::open()?;
    pipe.write_all(&[1])?;
    let mut request = [0];
    while pipe.read_exact(&mut request).is_ok() && (1..=3).contains(&request[0]) {
        let [temp, power] = sensor.sample(request[0] & 1 != 0, request[0] & 2 != 0);
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&temp.to_le_bytes());
        bytes[4..].copy_from_slice(&power.to_le_bytes());
        pipe.write_all(&bytes)?;
    }
    Ok(())
}

type Execute = unsafe extern "system" fn(HANDLE, *const c_char, *const u64, usize, *mut u64, usize, *mut usize) -> HRESULT;

struct Module {
    _library: Library,
    handle: HANDLE,
    execute: Execute,
    close: unsafe extern "system" fn(HANDLE) -> HRESULT,
}

pub(crate) struct CpuSensor {
    module: Module,
    pci: Option<Owned<HANDLE>>,
    tj_max: u32,
    energy: Option<(Instant, u32, f32)>,
}

impl Drop for Module {
    fn drop(&mut self) {
        let _ = unsafe { (self.close)(self.handle) };
    }
}

impl CpuSensor {
    pub(crate) fn open() -> Result<Self> {
        use std::arch::x86_64::__cpuid;
        let cpu = __cpuid(0);
        let vendor = [cpu.ebx.to_le_bytes(), cpu.edx.to_le_bytes(), cpu.ecx.to_le_bytes()].concat();
        let (blob, pci): (&[u8], _) = match vendor.as_slice() {
            b"AuthenticAMD" => {
                let eax = __cpuid(1).eax;
                let family = ((eax >> 8) & 15) + ((eax >> 20) & 255);
                ensure!((0x17..=0x1A).contains(&family), "暂不支持该 AMD 处理器");
                let mutex = unsafe { Owned::new(CreateMutexW(None, false, w!("Global\\Access_PCI"))?) };
                (include_bytes!("../../../resources/pawnio/AMDFamily17.bin"), Some(mutex))
            }
            b"GenuineIntel" if cpu.eax >= 6 && __cpuid(6).eax & (1 << 6) != 0 => (include_bytes!("../../../resources/pawnio/IntelMSR.bin"), None),
            _ => bail!("当前处理器不支持读取 CPU 封装温度"),
        };
        let mut sensor = Self { module: Module::load(blob)?, pci, tj_max: 0, energy: None };
        if sensor.pci.is_none() {
            sensor.tj_max = (sensor.read(intel::IA32_TEMPERATURE_TARGET)? >> 16) & 0xff;
            ensure!((50..=125).contains(&sensor.tj_max), "Intel TjMax 无效");
        }
        Ok(sensor)
    }
}

impl Module {
    fn load(blob: &[u8]) -> Result<Self> {
        // 函数指针与官方 PawnIOLib.h 一致，库的寿命覆盖句柄关闭操作。
        unsafe {
            let lib = Library::new(library_path()?).context("请重新开启 CPU 温度或功耗以安装 PawnIO")?;
            let open = lib.get::<unsafe extern "system" fn(*mut HANDLE) -> HRESULT>(b"pawnio_open")?;
            let load = *lib.get::<unsafe extern "system" fn(HANDLE, *const u8, usize) -> HRESULT>(b"pawnio_load")?;
            let execute = *lib.get::<Execute>(b"pawnio_execute")?;
            let close = *lib.get::<unsafe extern "system" fn(HANDLE) -> HRESULT>(b"pawnio_close")?;
            let mut handle = HANDLE::default();
            open(&mut handle).ok().context("无法连接 PawnIO，请检查驱动状态和访问权限")?;
            let module = Self { handle, execute, close, _library: lib };
            load(handle, blob.as_ptr(), blob.len()).ok().context("加载 PawnIO 模块失败")?;
            Ok(module)
        }
    }
}

pub(crate) struct DimmSensor {
    module: Module,
    bus: Owned<HANDLE>,
    addresses: Option<Vec<u64>>,
    ddr5: bool,
}

impl DimmSensor {
    pub(crate) fn open(generation: i32) -> Result<Self> {
        ensure!(matches!(generation, 26 | 34), "仅支持 DDR4 和 DDR5");
        let cpu = std::arch::x86_64::__cpuid(0);
        let blob: &[u8] = match &cpu.ebx.to_le_bytes() {
            b"Auth" => include_bytes!("../../../resources/pawnio/SmbusPIIX4.bin"),
            b"Genu" => include_bytes!("../../../resources/pawnio/SmbusI801.bin"),
            _ => bail!("未知 SMBus 控制器"),
        };
        let bus = unsafe { Owned::new(CreateMutexW(None, false, w!("Global\\Access_SMBUS"))?) };
        Ok(Self { module: Module::load(blob)?, bus, addresses: None, ddr5: generation == 34 })
    }

    // 只读 Byte Data / Word Data，不切换 SPD 页，不写传感器配置。
    fn read(&self, address: u64, register: u64, protocol: u64) -> Option<u16> {
        let input = [address, 1, register, protocol, 0, 0, 0, 0, 0];
        let mut output = [0; 5];
        let mut count = 0;
        unsafe {
            (self.module.execute)(self.module.handle, c"ioctl_smbus_xfer".as_ptr(), input.as_ptr(), input.len(),
                output.as_mut_ptr(), output.len(), &mut count).ok().ok()?;
        }
        (count > 0).then_some(output[0] as u16)
    }

    pub(crate) fn sample(&mut self, temps: &mut [i32]) {
        if !matches!(unsafe { WaitForSingleObject(*self.bus, 10) }, WAIT_OBJECT_0 | WAIT_ABANDONED) { return; }
        if self.addresses.is_none() {
            let start = if self.ddr5 { 0x50 } else { 0x18 };
            self.addresses = Some((start..start + 8).filter(|&addr| {
                if self.ddr5 {
                    self.read(addr, 0, 3) == Some(0x1851)
                } else {
                    matches!(self.read(addr, 7, 3), Some(id) if id & 0xff == 0x22)
                }
            }).collect());
        }
        // 数量不符时不按顺序猜测缺失的传感器。
        if let Some(addresses) = self.addresses.as_ref().filter(|a| a.len() == temps.len()) {
            for (&addr, temp) in addresses.iter().zip(temps) {
                let raw = if self.ddr5 {
                    if !self.read(addr, 5, 2).is_some_and(|v| v & 2 != 0) || self.read(addr, 0x1a, 2) != Some(0) { continue; }
                    self.read(addr, 0x31, 3).map(|v| v & 0x1ffc)
                } else {
                    self.read(addr, 5, 3).map(|v| v.swap_bytes() & 0x1fff)
                };
                if let Some(value @ 0..=2000) = raw { *temp = (value as i32 + 8) / 16; }
            }
        }
        unsafe { let _ = ReleaseMutex(*self.bus); }
    }
}

#[cfg(test)]
#[test]
#[ignore = "需要 PawnIO 和可访问的内存温度传感器"]
fn live_dimm_temperatures() -> Result<()> {
    let modules = crate::win32::dimm::enumerate();
    let mut sensor = DimmSensor::open(modules.first().context("未发现内存")?.generation)?;
    let mut temps = vec![-1; modules.len()];
    sensor.sample(&mut temps);
    println!("SMBus: {:?}, 温度: {temps:?}", sensor.addresses);
    ensure!(temps.iter().any(|&v| v >= 0), "未取得内存温度");
    Ok(())
}

impl CpuSensor {
    fn read(&self, address: u32) -> Result<u32> {
        let mut value = 0u64;
        let mut count = 0;
        let smn = self.pci.as_ref().filter(|_| address == amd_zen::THM_TCON_CUR_TMP);
        let name = if smn.is_some() { c"ioctl_read_smn" } else { c"ioctl_read_msr" };
        unsafe {
            if let Some(lock) = smn {
                ensure!(matches!(WaitForSingleObject(**lock, 50), WAIT_OBJECT_0 | WAIT_ABANDONED), "PCI 正忙");
            }
            let status = (self.module.execute)(self.module.handle, name.as_ptr(), &u64::from(address), 1, &mut value, 1, &mut count);
            if let Some(lock) = smn {
                ReleaseMutex(**lock)?;
            }
            status.ok()?;
        }
        ensure!(count == 1, "CPU 寄存器读取失败");
        Ok(value as u32)
    }

    pub(crate) fn temperature(&self) -> Result<f32> {
        let address = if self.pci.is_some() { amd_zen::THM_TCON_CUR_TMP } else { intel::IA32_PACKAGE_THERM_STATUS };
        let raw = self.read(address)?;
        ensure!(raw != 0 && raw != u32::MAX, "CPU 温度寄存器无效");
        Self::decode(raw, self.tj_max)
    }

    fn power(&mut self) -> Result<f32> {
        let (unit, energy) = if self.pci.is_some() {
            (amd_zen::MSR_PWR_UNIT, amd_zen::MSR_PKG_ENERGY_STAT)
        } else {
            (intel::MSR_RAPL_POWER_UNIT, intel::MSR_PKG_ENERGY_STATUS)
        };
        let joules = match self.energy {
            Some((_, _, scale)) => scale,
            None => {
                let exponent = (self.read(unit)? >> 8) & 31;
                ensure!(exponent != 0 && exponent != 31, "封装能耗单位无效");
                1.0 / (1u32 << exponent) as f32
            }
        };
        let raw = self.read(energy)?;
        let now = Instant::now();
        // 首次采样仅保存基线；32 位能耗计数器会回绕。
        let Some((last, previous, _)) = self.energy.replace((now, raw, joules)) else { return Ok(-1.0); };
        let watts = raw.wrapping_sub(previous) as f32 * joules / (now - last).as_secs_f32();
        ensure!((0.0..=600.0).contains(&watts), "CPU 功耗超出范围");
        Ok(watts)
    }

    pub(crate) fn sample(&mut self, temp: bool, power: bool) -> [f32; 2] {
        let temperature = if temp { self.temperature().unwrap_or(f32::NAN) } else { f32::NAN };
        let watts = if power { self.power().unwrap_or(f32::NAN) } else {
            self.energy = None;
            f32::NAN
        };
        [temperature, watts]
    }

    fn decode(raw: u32, tj_max: u32) -> Result<f32> {
        let temp = if tj_max == 0 {

            (raw >> 21) as f32 * 0.125 - if raw & (1 << 19) != 0 { 49.0 } else { 0.0 }
        } else {

            ensure!(raw & (1 << 31) != 0, "Intel 封装温度暂不可用");
            tj_max as f32 - ((raw >> 16) & 0x7f) as f32
        };
        ensure!((-40.0..=150.0).contains(&temp), "CPU 温度超出范围");
        Ok(temp)
    }
}

#[test]
#[ignore = "需要已安装的 PawnIO，验证温度和功耗"]
fn read_cpu_temperature() -> Result<()> {
    let mut sensor = CpuSensor::open()?;
    println!("CPU: {:.1} °C", sensor.temperature()?);
    assert_eq!(sensor.power()?, -1.0);
    std::thread::sleep(Duration::from_millis(1500));
    println!("CPU: {:.2} W", sensor.power()?);
    Ok(())
}

#[test]
fn decode_temperature() -> Result<()> {
    assert_eq!(CpuSensor::decode(400 << 21, 0)?, 50.0);
    assert_eq!(CpuSensor::decode((800 << 21) | (1 << 19), 0)?, 51.0);
    assert_eq!(CpuSensor::decode((1 << 31) | (35 << 16), 100)?, 65.0);
    assert!(CpuSensor::decode(35 << 16, 100).is_err());
    assert!(CpuSensor::decode(u32::MAX, 0).is_err());
    Ok(())
}

#[test]
fn temperature_pipe() -> Result<()> {
    let name = format!(r"\\.\pipe\Meter-rs-test-{}", std::process::id());
    let handle = unsafe { CreateNamedPipeW(&HSTRING::from(&name), PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_REJECT_REMOTE_CLIENTS, 1, 64, 64, 0, None) };
    ensure!(!handle.is_invalid(), "创建测试管道失败");
    *READER.lock().unwrap() = Some(unsafe { fs::File::from_raw_handle(handle.0) });
    let mut client = fs::File::options().read(true).write(true).open(name)?;
    let worker = std::thread::spawn(move || {
        let mut request = [0];
        for value in [42f32, 53.5, f32::NAN] {
            client.read_exact(&mut request).unwrap();
            assert_eq!(request, [3]);
            client.write_all(&value.to_le_bytes()).unwrap();
            client.write_all(&23.5f32.to_le_bytes()).unwrap();
        }
        assert!(client.read_exact(&mut request).is_err());
    });
    assert_eq!(reader_sample(true, true), Some([42.0, 23.5]));
    assert_eq!(reader_sample(true, true), Some([53.5, 23.5]));
    assert!(reader_sample(true, true).unwrap()[0].is_nan());
    stop_reader();
    worker.join().unwrap();
    Ok(())
}
