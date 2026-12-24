use std::{
    fs::{File, OpenOptions},
    hash::{DefaultHasher, Hash, Hasher},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    time::{Duration, Instant},
};
use windows::{
    Win32::{Foundation::HANDLE, Storage::FileSystem::*, System::{IO::DeviceIoControl, Ioctl::*}},
    core::PCWSTR,
};

use crate::ui;

pub struct Drive {
    pub id: String,
    pub name: String,
    number: u32,
    nvme: bool,
    volumes: Vec<String>,
    file: Option<File>,
    previous: Option<DISK_PERFORMANCE>,
    sensors: Option<Instant>,
    health: Option<Instant>,
    entry: ui::DriveEntry,
}

fn open(path: &str) -> Option<File> {
    OpenOptions::new().read(true).access_mode(0).share_mode(3).open(path).ok()
}

fn ioctl(file: &File, code: u32, input: &[u32], output: &mut [u8]) -> Option<usize> {
    let mut size = 0;
    unsafe {
        DeviceIoControl(HANDLE(file.as_raw_handle()), code, Some(input.as_ptr().cast()), size_of_val(input) as u32,
            Some(output.as_mut_ptr().cast()), output.len() as u32, Some(&mut size), None).ok()?;
    }
    Some(size as usize)
}

fn descriptor(file: &File) -> Option<(String, String, bool)> {
    let mut buf = [0u8; 4096];
    let size = ioctl(file, IOCTL_STORAGE_QUERY_PROPERTY, &[StorageDeviceProperty.0 as u32, 0, 0], &mut buf)?;
    if size < size_of::<STORAGE_DEVICE_DESCRIPTOR>() { return None; }
    let desc = unsafe { buf.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>().read_unaligned() };
    if desc.DeviceType != 0 || matches!(desc.BusType, BusTypeVirtual | BusTypeFileBackedVirtual | BusTypeSpaces) {
        return None;
    }
    let field = |offset: u32| {
        if offset == 0 || offset as usize >= size { return String::new(); }
        let data = &buf[offset as usize..size];
        String::from_utf8_lossy(data.split(|b| *b == 0).next().unwrap_or_default()).trim().to_string()
    };
    let name = field(desc.ProductIdOffset);
    let serial = field(desc.SerialNumberOffset);
    Some((name, serial, desc.BusType == BusTypeNvme))
}

pub fn enumerate() -> Vec<Drive> {
    let mut names = vec![0u16; 65536];
    let size = unsafe { QueryDosDeviceW(PCWSTR::null(), Some(&mut names)) } as usize;
    let mut drives = Vec::new();
    for raw in names[..size].split(|c| *c == 0) {
        let path = String::from_utf16_lossy(raw);
        let Some(number) = path.strip_prefix("PhysicalDrive").and_then(|s| s.parse::<u32>().ok()) else { continue };
        let Some(file) = open(&format!(r"\\.\{path}")) else { continue };
        let Some((mut name, serial, nvme)) = descriptor(&file) else { continue };
        if name.is_empty() { name = format!("磁盘 {number}"); }
        let mut hash = DefaultHasher::new();
        name.hash(&mut hash);
        if serial.is_empty() { number.hash(&mut hash); } else { serial.hash(&mut hash); }
        drives.push(Drive {
            id: format!("{:016x}", hash.finish()),
            name, number, nvme, volumes: Vec::new(), file: None, previous: None, sensors: None, health: None,
            entry: ui::DriveEntry { usage: -1.0, busy: -1.0, temp: -1, health: "--".into(), ..Default::default() },
        });
    }
    drives.sort_by_key(|drive| drive.number);
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26 {
        if mask & (1 << i) == 0 { continue; }
        let letter = (b'A' + i) as char;
        let Some(file) = open(&format!(r"\\.\{letter}:")) else { continue };
        let mut device = [0u8; 12];
        if ioctl(&file, IOCTL_STORAGE_GET_DEVICE_NUMBER, &[], &mut device) != Some(12) { continue; }
        let number = u32::from_le_bytes(device[4..8].try_into().unwrap());
        if let Some(drive) = drives.iter_mut().find(|drive| drive.number == number) {
            drive.volumes.push(format!(r"{letter}:\"));
        }
    }
    for drive in &mut drives {
        drive.entry.id = drive.id.as_str().into();
        drive.entry.name = drive.name.clone().into();
    }
    drives
}

fn health(file: &File, nvme: bool) -> String {
    let mut buf = [0u8; 1024];
    if nvme {
        // NVMe SMART / Health Information Log 02h，第 5 字节是已消耗的寿命百分比。
        for property in [StorageDeviceProtocolSpecificProperty, StorageAdapterProtocolSpecificProperty] {
            let input = [property.0 as u32, 0, ProtocolTypeNvme.0 as u32, NVMeDataTypeLogPage.0 as u32, 2, 0, 40, 512, 0, 0, 0, 0];
            let Some(n) = ioctl(file, IOCTL_STORAGE_QUERY_PROPERTY, &input, &mut buf) else { continue };
            if n < 48 { continue; }
            let offset = u32::from_le_bytes(buf[24..28].try_into().unwrap()) as usize;
            if offset < 40 || offset > n - 14 { continue; }
            let log = &buf[8 + offset..n];
            if log[0] & 0x1c != 0 { return "异常".into(); }
            if log[3] > 100 || log[..6] == [0; 6] { continue; }
            return format!("{}%", 100u8.saturating_sub(log[5]));
        }
    } else if ioctl(file, IOCTL_STORAGE_PREDICT_FAILURE, &[], &mut buf).is_some_and(|n| n >= 4) {
        return if buf[..4] == [0; 4] { "正常" } else { "异常" }.into();
    }
    "--".into()
}

impl Drive {
    pub fn reset(&mut self) {
        self.file = None;
        self.previous = None;
        self.sensors = None;
        self.health = None;
    }

    pub fn sample(&mut self, disks: &sysinfo::Disks) -> ui::DriveEntry {
        if self.file.is_none() {
            self.file = open(&format!(r"\\.\PhysicalDrive{}", self.number));
        }
        let v = &mut self.entry;
        v.busy = -1.0;
        v.read = "--".into();
        v.write = "--".into();
        let mut total = 0;
        let mut used = 0;
        for disk in disks.iter().filter(|d| self.volumes.iter().any(|vol| d.mount_point() == std::path::Path::new(vol))) {
            total += disk.total_space();
            used += disk.total_space().saturating_sub(disk.available_space());
        }
        v.storage = crate::task::format_storage(used, total);
        v.usage = if total == 0 { -1.0 } else { used as f32 * 100.0 / total as f32 };
        let Some(file) = &self.file else {
            v.temp = -1;
            v.health = "--".into();
            return v.clone();
        };
        let mut buf = [0u8; 1024];
        if ioctl(file, IOCTL_DISK_PERFORMANCE, &[], &mut buf).is_some_and(|n| n >= size_of::<DISK_PERFORMANCE>()) {
            let now = unsafe { buf.as_ptr().cast::<DISK_PERFORMANCE>().read_unaligned() };
            if let Some(last) = self.previous.replace(now) {
                let elapsed = (now.QueryTime - last.QueryTime) as f64;
                if elapsed > 0.0 && now.IdleTime >= last.IdleTime {
                    v.busy = (100.0 - (now.IdleTime - last.IdleTime) as f64 * 100.0 / elapsed).clamp(0.0, 100.0) as f32;
                    let rate = |bytes: i64| crate::task::format_rate((bytes as f64 * 10_000_000.0 / elapsed) as u64);
                    v.read = rate(now.BytesRead - last.BytesRead).into();
                    v.write = rate(now.BytesWritten - last.BytesWritten).into();
                }
            }
        } else {
            self.previous = None;
        }
        if self.sensors.is_none_or(|time| time.elapsed() >= Duration::from_secs(10)) {
            self.sensors = Some(Instant::now());
            v.temp = -1;
            for prop in [StorageDeviceTemperatureProperty, StorageAdapterTemperatureProperty] {
                let Some(n) = ioctl(file, IOCTL_STORAGE_QUERY_PROPERTY, &[prop.0 as u32, 0, 0], &mut buf) else { continue };
                if n < size_of::<STORAGE_TEMPERATURE_DATA_DESCRIPTOR>() { continue; }
                let data = unsafe { buf.as_ptr().cast::<STORAGE_TEMPERATURE_DATA_DESCRIPTOR>().read_unaligned() };
                let temp = data.TemperatureInfo[0].Temperature;
                if data.InfoCount == 0 || !(0..=150).contains(&temp) { continue; }
                v.temp = temp as i32;
                v.warning = data.WarningTemperature as i32;
                v.critical = data.CriticalTemperature as i32;
                break;
            }
        }
        if self.health.is_none_or(|time| time.elapsed() >= Duration::from_secs(300)) {
            self.health = Some(Instant::now());
            v.health = health(file, self.nvme).into();
        }
        v.clone()
    }
}

#[test]
#[ignore]
fn live_drives() {
    let mut drives = enumerate();
    assert!(!drives.is_empty());
    let mut disks = sysinfo::Disks::new().unwrap();
    disks.refresh_specifics(true, sysinfo::DiskRefreshKind::nothing().with_storage());
    for drive in &mut drives { drive.sample(&disks); }
    std::thread::sleep(Duration::from_millis(1500));
    for drive in &mut drives {
        let v = drive.sample(&disks);
        println!("{} {}: {}% busy {}% {}°C {}/{} health {} R {} W {}", drive.id, v.name, v.usage, v.busy, v.temp, v.warning, v.critical, v.health, v.read, v.write);
        assert!(v.busy < 0.0 || v.busy <= 100.0);
    }
}
