use std::{sync::mpsc, thread, time::Duration};

use crate::ui;
use slint::{ComponentHandle, Model, ModelRc};
use sysinfo::{CpuRefreshKind, DiskRefreshKind, Disks, Networks, System};
use tracing::error;
use windows::Win32::System::{
    Performance::*,
    SystemInformation::GetPhysicallyInstalledSystemMemory,
    ProcessStatus::{EmptyWorkingSet, GetPerformanceInfo, PERFORMANCE_INFORMATION},
    Threading::{GetCurrentProcess, GetCurrentThread, GetProcessAffinityMask, SetThreadAffinityMask, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL},
};

const _zero_rate: &str = "0.00 KB";

struct MonitorRequest {
    show_cpu: bool,
    show_memory: bool,
    show_dimm_temp: bool,
    show_cpu_clock: bool,
    show_cpu_power: bool,
    show_cpu_temp: bool,
    show_disk_total: bool,
    show_disk_io: bool,
    show_network: bool,
    selected_disk_ids: Vec<(usize, String)>,
    selected_gpu_ids: Vec<String>,
    selected_drive_ids: Vec<String>,
}

#[derive(Default)]
struct CpuClock {
    query: PDH_HQUERY,
    counters: [PDH_HCOUNTER; 3],
}

impl Drop for CpuClock {
    fn drop(&mut self) {
        if !self.query.is_invalid() {
            unsafe { PdhCloseQuery(self.query); }
        }
    }
}

impl CpuClock {
    fn ghz(&mut self) -> Option<f32> {
        use windows::core::w;
        unsafe {
            if self.query.is_invalid() {
                if PdhOpenQueryW(None, 0, &mut self.query) != 0 { return None; }
                let paths = [
                    w!(r"\Processor Information(_Total)\Actual Frequency"),
                    w!(r"\Processor Information(_Total)\Processor Frequency"),
                    w!(r"\Processor Information(_Total)\% Processor Performance"),
                ];
                for (counter, path) in self.counters.iter_mut().zip(paths) {
                    PdhAddEnglishCounterW(self.query, path, 0, counter);
                }
            }
            if PdhCollectQueryData(self.query) != 0 { return None; }
            let read = |counter: PDH_HCOUNTER| {
                let mut value = PDH_FMT_COUNTERVALUE::default();
                // PDH_FMT_NOCAP100：睿频时性能百分比可以超过 100%。
                let format = PDH_FMT(PDH_FMT_DOUBLE.0 | 0x8000);
                if counter.is_invalid() || PdhGetFormattedCounterValue(counter, format, None, &mut value) != 0 || value.CStatus > 1 {
                    return None;
                }
                Some(value.Anonymous.doubleValue as f32)
            };
            let [actual, base, performance] = self.counters;
            let mhz = read(actual).filter(|v| *v > 0.0 && *v < 10000.0)
                .or_else(|| Some(read(base)? * read(performance)? / 100.0))?;
            (mhz > 0.0 && mhz < 10000.0).then_some(mhz / 1000.0)
        }
    }
}

#[test]
#[ignore = "需要 Windows 处理器性能计数器"]
fn live_cpu_clock() {
    let mut clock = CpuClock::default();
    clock.ghz();
    thread::sleep(Duration::from_millis(1500));
    println!("CPU: {:.2} GHz", clock.ghz().unwrap());
}

pub(crate) fn format_rate(bytes: u64) -> String {
    const units: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut value = bytes as f64 / 1024.0;
    let mut idx = 0usize;

    while value >= 1024.0 && idx < units.len() - 1 {
        value /= 1024.0;
        idx += 1;
    }

    // 1000 到 1024 之间只保留一位小数，读数最多五位数字。
    let decimals = if value >= 999.995 { 1 } else { 2 };
    format!("{value:.decimals$} {}", units[idx])
}

pub(crate) fn format_storage(used: u64, total: u64) -> ui::Storage {
    if total == 0 { return ui::Storage::default(); }
    let size = |bytes: u64| {
        if bytes == 0 { return "0 GB".to_string(); }
        if (1 << 30..1 << 40).contains(&bytes) { format!("{} GB", bytes >> 30) } else { format_rate(bytes) }
    };
    let used = size(used);
    let total = size(total);
    let short = used.rsplit_once(' ').filter(|(_, unit)| total.ends_with(unit)).map_or(used.as_str(), |(value, _)| value);
    let combined = format!("{short} / {total}");
    ui::Storage { used: used.into(), total: total.into(), combined: combined.into() }
}

#[test]
fn storage_units() {
    let gb = 1u64 << 30;
    let sizes = format_storage(715 * gb - 1, 954 * gb - 1);
    assert_eq!(sizes.used, "714 GB");
    assert_eq!(sizes.combined, "714 / 953 GB");
    assert_eq!(format_storage(715 * gb, 1536 * gb).combined, "715 GB / 1.50 TB");
    assert_eq!(format_storage(1280 * gb, 1536 * gb).combined, "1.25 / 1.50 TB");
    assert!(format_storage(0, 0).total.is_empty());
    assert_eq!(format_rate(gb), "1.00 GB");
    assert_eq!(format_rate(1023990), "999.99 KB");
    assert_eq!(format_rate(1024000), "1000.0 KB");
    assert_eq!(format_rate(1048576), "1.00 MB");
}

fn get_computer_name() -> String {
    System::host_name().unwrap_or_else(|_| "Unknown".to_string())
}

fn disk_id(disk: &sysinfo::Disk) -> String {
    disk.mount_point().to_string_lossy().to_string()
}

fn disk_letter(disk: &sysinfo::Disk) -> String {
    disk.mount_point().to_string_lossy().trim_end_matches('\\').to_string()
}

fn disk_name(disk: &sysinfo::Disk) -> String {
    let letter = disk_letter(disk);
    let name = disk.name().to_string_lossy().trim().to_string();
    if name.is_empty() || name.eq_ignore_ascii_case(&letter) { letter } else { format!("{letter} {name}") }
}

fn retain_selected_disk_ids(selected_ids: &[String], valid_ids: &[String]) -> Vec<String> {
    selected_ids.iter().filter(|id| valid_ids.iter().any(|valid_id| valid_id == *id)).cloned().collect()
}

fn trim_working_set() {
    unsafe {
        let handle = GetCurrentProcess();
        if let Err(err) = EmptyWorkingSet(handle) {
            error!("EmptyWorkingSet failed: {}", err);
        }
    }
}

pub fn refresh_disk_menu(view: &ui::AppWindow) {
    let Ok(mut disks) = Disks::new() else {
        error!("create disks info failed");
        return;
    };
    disks.refresh_specifics(true, DiskRefreshKind::nothing().with_storage());

    let runtime_store = view.global::<ui::RuntimeStore>();
    let model = runtime_store.get_disk_menu_entries();
    let mut selected_ids = Vec::new();
    for i in 0..model.row_count() {
        if let Some(entry) = model.row_data(i) {
            if entry.checked {
                selected_ids.push(entry.id.to_string());
            }
        }
    }

    let disk_options = { disks.iter().map(|disk| (disk_id(disk), disk_name(disk))).collect::<Vec<_>>() };

    let valid_ids = disk_options.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
    let selected_ids = retain_selected_disk_ids(&selected_ids, &valid_ids);
    let disk_menu_entries = disk_options
        .iter()
        .map(|(id, name)| ui::DeviceMenuEntry {
            id: id.clone().into(),
            name: name.clone().into(),
            checked: selected_ids.iter().any(|selected_id| selected_id == id),
        })
        .collect::<Vec<_>>();
    runtime_store.set_disk_menu_entries(ModelRc::from(disk_menu_entries.as_slice()));
}

pub(crate) fn configure_monitor_thread() {
    unsafe {
        let thread = GetCurrentThread();
        if let Err(err) = SetThreadPriority(thread, THREAD_PRIORITY_BELOW_NORMAL) {
            error!("SetThreadPriority failed: {err}");
        }
        let (mut allowed, mut system) = (0, 0);
        if let Err(err) = GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system) {
            error!("GetProcessAffinityMask failed: {err}");
        } else if allowed != 0 && SetThreadAffinityMask(thread, 1usize << (usize::BITS - 1 - allowed.leading_zeros())) == 0 {
            error!("SetThreadAffinityMask failed: {}", windows::core::Error::from_thread());
        }
    }
}

pub fn init_devices(view: &ui::AppWindow) -> (Vec<crate::win32::drive::Drive>, Vec<crate::win32::gpu::Gpu>) {
    let runtime_store = view.global::<ui::RuntimeStore>();
    runtime_store.set_dimms(ModelRc::from(crate::win32::dimm::enumerate().as_slice()));
    let drives = crate::win32::drive::enumerate();
    let selected = runtime_store.get_drive_menu_entries();
    let entries = drives.iter().map(|drive| ui::DeviceMenuEntry {
        id: drive.id.clone().into(),
        name: drive.name.clone().into(),
        checked: selected.iter().any(|entry| entry.checked && entry.id.as_str() == drive.id),
    }).collect::<Vec<_>>();
    runtime_store.set_drive_menu_entries(ModelRc::from(entries.as_slice()));
    let gpus = crate::win32::gpu::enumerate();
    let selected = runtime_store.get_gpu_menu_entries();
    let entries = gpus.iter().map(|gpu| ui::DeviceMenuEntry {
        id: gpu.id.clone().into(),
        name: gpu.title.clone(),
        checked: selected.iter().any(|entry| entry.checked && entry.id.as_str() == gpu.id),
    }).collect::<Vec<_>>();
    runtime_store.set_gpu_menu_entries(ModelRc::from(entries.as_slice()));
    refresh_disk_menu(view);
    crate::view::display::initialize(view);
    (drives, gpus)
}

pub fn start_monitor(view: &ui::AppWindow) {
    let runtime_store = view.global::<ui::RuntimeStore>();
    runtime_store.set_computer_name(get_computer_name().into());
    // 安装容量仅用于显示，占用率仍按 Windows 可管理的物理内存计算。
    let mut installed_kb = 0;
    if unsafe { GetPhysicallyInstalledSystemMemory(&mut installed_kb) }.is_ok() {
        runtime_store.set_installed_memory(installed_kb as f32 / 1048576.0);
    }
    let (mut drives, mut gpus) = init_devices(view);
    let dimms = runtime_store.get_dimms();
    let dimm_count = dimms.row_count();
    let generation = dimms.row_data(0).map_or(0, |d| d.generation);
    crate::view::display::apply(view, false);

    let weak = view.as_weak();

    let pool = rayon::ThreadPoolBuilder::new().num_threads(1).start_handler(|_| configure_monitor_thread()).build().map_err(|err| {
        error!("create monitor pool failed: {}", err);
    });
    let Ok(pool) = pool else {
        return;
    };

    pool.spawn(move || {

        let Ok(mut system) = System::new() else {
            error!("create system info failed");
            return;
        };
        let Ok(mut disks) = Disks::new() else {
            error!("create disks info failed");
            return;
        };
        let Ok(mut networks) = Networks::new() else {
            error!("create networks info failed");
            return;
        };

        // cpu 测试
        // let test_until = std::time::Instant::now() + Duration::from_secs(1000000);
        // while std::time::Instant::now() < test_until {
        //     std::hint::spin_loop();
        // }

        let mut sensor: Option<crate::win32::pawnio::CpuSensor> = None;
        let mut dimm_sensor = None;
        let mut clock = None;
        let mut failures = [0; 2];
        let mut trimmed_after_start = false;

        loop {
            let (request_tx, request_rx) = mpsc::sync_channel(1);
            let weak_request = weak.clone();
            if weak_request
                .upgrade_in_event_loop(move |ui| {
                    let config_store = ui.global::<ui::ConfigStore>();
                    let runtime_store = ui.global::<ui::RuntimeStore>();
                    if config_store.get_show_fps() {
                        crate::win32::fps::flush();
                    }
                    let preview = crate::view::display::visible_editor().is_some();
                    let selected_disk_ids = runtime_store.get_disk_menu_entries().iter().enumerate()
                        .filter(|(_, entry)| preview || entry.checked).map(|(i, entry)| (i, entry.id.to_string())).collect();

                    if let Err(err) = request_tx.send(MonitorRequest {
                        show_cpu: preview || config_store.get_show_cpu(),
                        show_dimm_temp: preview || runtime_store.get_show_dimm_temp(),
                        show_memory: preview || config_store.get_show_memory() || config_store.get_show_virtual_memory(),
                        show_cpu_clock: preview || config_store.get_show_cpu_clock(),
                        show_cpu_power: config_store.get_show_cpu_power(),
                        show_cpu_temp: config_store.get_show_cpu_temp(),
                        show_disk_total: preview || config_store.get_show_disk_total(),
                        show_disk_io: preview || config_store.get_show_disk_io(),
                        show_network: preview || config_store.get_show_network(),
                        selected_disk_ids,
                        selected_drive_ids: runtime_store.get_drive_menu_entries().iter().filter(|entry| preview || entry.checked).map(|entry| entry.id.to_string()).collect(),
                        selected_gpu_ids: runtime_store.get_gpu_menu_entries().iter().filter(|entry| preview || entry.checked).map(|entry| entry.id.to_string()).collect(),
                    }) {
                        error!("send monitor request failed: {}", err);
                    }
                })
                .is_err()
            {
                break;
            }

            let Ok(request) = request_rx.recv() else {
                break;
            };
            let mut dimm_temps = Vec::new();
            if request.show_dimm_temp && dimm_count > 0 {
                dimm_temps.resize(dimm_count, -1);
                if let Ok(sensor) = dimm_sensor.get_or_insert_with(|| crate::win32::pawnio::DimmSensor::open(generation)) {
                    sensor.sample(&mut dimm_temps);
                }
            } else {
                dimm_sensor = None;
            }
            let mut monitored_gpus = Vec::new();
            // 设置页和主窗口共用设备序号，未采集的位置留空，避免只选第二个设备时错位。
            for (index, gpu) in gpus.iter_mut().enumerate() {
                if request.selected_gpu_ids.contains(&gpu.id) {
                    monitored_gpus.resize_with(index, ui::GpuEntry::default);
                    monitored_gpus.push(gpu.sample());
                } else {
                    gpu.reset();
                }
            }
            let had_monitored_disks = !request.selected_disk_ids.is_empty();

            let cpu_usage = if request.show_cpu {
                system.refresh_cpu_specifics(CpuRefreshKind::nothing().with_usage());
                system.global_cpu_usage()
            } else {
                -1.0
            };
            let mut info = PERFORMANCE_INFORMATION::default();
            let mut memory = [0.0; 4];
            if request.show_memory && unsafe { GetPerformanceInfo(&mut info, size_of::<PERFORMANCE_INFORMATION>() as u32) }.is_ok() {
                let gb = info.PageSize as f64 / 1073741824.0;
                memory = [info.PhysicalTotal.saturating_sub(info.PhysicalAvailable), info.PhysicalTotal, info.CommitTotal, info.CommitLimit]
                    .map(|pages| (pages as f64 * gb) as f32);
            }

            let cpu_clock = if request.show_cpu_clock {
                clock.get_or_insert_with(CpuClock::default).ghz().unwrap_or(-1.0)
            } else {
                clock = None;
                -1.0
            };
            let (temp, power) = (request.show_cpu_temp, request.show_cpu_power);
            let mut values = [f32::NAN; 2];
            if temp || power {
                let mut reason = None;
                if crate::win32::pawnio::using_reader() {
                    sensor = None;
                    values = crate::win32::pawnio::reader_sample(temp, power).unwrap_or(values);
                } else {
                    if sensor.is_none() {
                        match crate::win32::pawnio::CpuSensor::open() {
                            Ok(cpu) => sensor = Some(cpu),
                            Err(err) => reason = Some(std::sync::Arc::new(err)),
                        }
                    }
                    if let Some(cpu) = &mut sensor {
                        values = cpu.sample(temp, power);
                    }
                }
                for (index, enabled) in [temp, power].into_iter().enumerate() {
                    if !enabled || values[index].is_finite() {
                        failures[index] = 0;
                        continue;
                    }
                    failures[index] += 1;
                    if reason.is_some() || failures[index] >= 3 {
                        failures[index] = 0;
                        let is_power = index == 1;
                        let reason = reason.clone();
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            let config = ui.global::<ui::ConfigStore>();
                            let enabled = if is_power { config.get_show_cpu_power() } else { config.get_show_cpu_temp() };
                            if enabled {
                                crate::tray::cpu_sensor_error(is_power, reason.as_deref());
                            }
                        });
                    }
                }
            } else {
                sensor = None;
                failures = [0; 2];
            }

            let mut disk_usage = 0.0;
            let mut disk_storage = ui::Storage::default();
            let mut disk_total_read = _zero_rate.to_string();
            let mut disk_total_write = _zero_rate.to_string();
            let mut monitored_disks = Vec::new();

            let need_storage = request.show_disk_total || had_monitored_disks || !request.selected_drive_ids.is_empty();
            if need_storage || request.show_disk_io {
                let mut disk_refresh_kind = DiskRefreshKind::nothing();
                if need_storage {
                    disk_refresh_kind = disk_refresh_kind.with_storage();
                }
                if request.show_disk_io || had_monitored_disks {
                    disk_refresh_kind = disk_refresh_kind.with_io_usage();
                }

                let (next_disk_usage, next_disk_total_read, next_disk_total_write, next_monitored_disks) = {
                    disks.refresh_specifics(true, disk_refresh_kind);

                    let disk_usage = if request.show_disk_total {
                        let (total_space, used_space) = disks.iter().fold((0u64, 0u64), |(total, used), disk| (total + disk.total_space(), used + disk.total_space().saturating_sub(disk.available_space())));
                        if total_space == 0 {
                            0.0
                        } else {
                            disk_storage = format_storage(used_space, total_space);
                            (used_space as f32 / total_space as f32) * 100.0
                        }
                    } else {
                        0.0
                    };

                    let mut total_read = 0u64;
                    let mut total_write = 0u64;
                    let mut monitored = vec![ui::DiskIoEntry::default(); request.selected_disk_ids.last().map_or(0, |(i, _)| i + 1)];
                    if request.show_disk_io || had_monitored_disks {
                        for disk in disks.iter() {
                            let usage = disk.usage();
                            if request.show_disk_io {
                                total_read += usage.read_bytes;
                                total_write += usage.written_bytes;
                            }

                            let id = disk_id(disk);
                            if let Some((index, _)) = request.selected_disk_ids.iter().find(|(_, selected)| selected == &id) {
                                let total = disk.total_space();
                                let used = total.saturating_sub(disk.available_space());
                                monitored[*index] = ui::DiskIoEntry {
                                    id: id.into(),
                                    name: disk_name(disk).into(),
                                    usage: if total == 0 { -1.0 } else { used as f32 * 100.0 / total as f32 },
                                    storage: format_storage(used, total),
                                    read: format_rate(usage.read_bytes).into(),
                                    write: format_rate(usage.written_bytes).into(),
                                };
                            }
                        }
                    }

                    (disk_usage, if request.show_disk_io { format_rate(total_read) } else { _zero_rate.to_string() }, if request.show_disk_io { format_rate(total_write) } else { _zero_rate.to_string() }, monitored)
                };

                disk_usage = next_disk_usage;
                disk_total_read = next_disk_total_read;
                disk_total_write = next_disk_total_write;
                monitored_disks = next_monitored_disks;
            }

            let mut monitored_drives = Vec::new();
            for (index, drive) in drives.iter_mut().enumerate() {
                if request.selected_drive_ids.contains(&drive.id) {
                    monitored_drives.resize_with(index, ui::DriveEntry::default);
                    monitored_drives.push(drive.sample(&disks));
                } else {
                    drive.reset();
                }
            }

            let (network_rx, network_tx) = if request.show_network {
                networks.refresh(true);

                let (rx, tx) = networks.iter().fold((0u64, 0u64), |(received, sent), (_, data)| (received + data.received(), sent + data.transmitted()));
                (format_rate(rx), format_rate(tx))
            } else {
                (_zero_rate.to_string(), _zero_rate.to_string())
            };

            let weak = weak.clone();
            if let Err(err) = weak.upgrade_in_event_loop(move |ui| {
                let runtime_store = ui.global::<ui::RuntimeStore>();
                if ui.global::<ui::ConfigStore>().get_show_fps() {
                    let fps = crate::win32::fps::sample(false);
                    let value = fps.map(|value| value.to_string()).unwrap_or_else(|| "--".into());
                    if runtime_store.get_fps().as_str() != value {
                        if fps.is_none() { crate::win32::fps::warmup(&ui); }
                        runtime_store.set_fps(value.into());
                    }
                }
                let editor = crate::view::display::visible_editor();
                let temperatures = ModelRc::from(dimm_temps.as_slice());
                let drives = ModelRc::from(monitored_drives.as_slice());
                let gpus = ModelRc::from(monitored_gpus.as_slice());
                let disks = ModelRc::from(monitored_disks.as_slice());
                if let Some(editor) = &editor {
                    let preview = editor.global::<ui::RuntimeStore>();
                    preview.set_computer_name(runtime_store.get_computer_name());
                    preview.set_installed_memory(runtime_store.get_installed_memory());
                    preview.set_fps(runtime_store.get_fps());
                }
                for store in std::iter::once(runtime_store).chain(editor.as_ref().map(|e| e.global::<ui::RuntimeStore>())) {
                    if temperatures.row_count() > 0 || store.get_dimm_temps().row_count() > 0 {
                        store.set_dimm_temps(temperatures.clone());
                    }
                    if drives.row_count() > 0 || store.get_monitored_drives().row_count() > 0 {
                        store.set_monitored_drives(drives.clone());
                    }
                    if gpus.row_count() > 0 || store.get_monitored_gpus().row_count() > 0 {
                        store.set_monitored_gpus(gpus.clone());
                    }
                    store.set_cpu_usage(cpu_usage);
                    store.set_cpu_clock(cpu_clock);
                    store.set_cpu_power(values[1].max(-1.0));
                    store.set_cpu_temp(values[0].max(-1.0).round() as i32);
                    store.set_memory_used(memory[0]);
                    store.set_memory_total(memory[1]);
                    store.set_commit_used(memory[2]);
                    store.set_commit_limit(memory[3]);
                    store.set_disk_usage(disk_usage);
                    store.set_disk_storage(disk_storage.clone());
                    store.set_network_rx(network_rx.as_str().into());
                    store.set_network_tx(network_tx.as_str().into());
                    store.set_disk_total_read(disk_total_read.as_str().into());
                    store.set_disk_total_write(disk_total_write.as_str().into());
                    store.set_monitored_disks(disks.clone());
                }
            }) {
                error!("update monitor UI failed: {}", err);
            }

            if !trimmed_after_start {
                trimmed_after_start = true;
                trim_working_set();
            }

            thread::sleep(Duration::from_millis(1500));
        }
    });
}
