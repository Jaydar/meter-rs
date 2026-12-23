use std::{sync::mpsc, thread, time::Duration};

use crate::ui;
use slint::{ComponentHandle, Model, ModelRc};
use sysinfo::{CpuRefreshKind, DiskRefreshKind, Disks, MemoryRefreshKind, Networks, System};
use tracing::error;
use windows::Win32::System::{
    Performance::*,
    ProcessStatus::EmptyWorkingSet,
    Threading::{GetCurrentProcess, GetCurrentThread, GetProcessAffinityMask, SetThreadAffinityMask, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL},
};

const _zero_rate: &str = "0.00 KB";

struct MonitorRequest {
    show_cpu_clock: bool,
    show_cpu_power: bool,
    show_cpu_temp: bool,
    show_disk_total: bool,
    show_disk_io: bool,
    show_network: bool,
    selected_disk_ids: Vec<String>,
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

fn format_rate(bytes: u64) -> String {
    const units: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut value = bytes as f64 / 1024.0;
    let mut idx = 0usize;

    while value >= 1024.0 && idx < units.len() - 1 {
        value /= 1024.0;
        idx += 1;
    }

    format!("{value:.2} {}", units[idx])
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
        .map(|(id, name)| ui::DiskMenuEntry {
            id: id.clone().into(),
            name: name.clone().into(),
            checked: selected_ids.iter().any(|selected_id| selected_id == id),
        })
        .collect::<Vec<_>>();
    let has_monitored_disks = !selected_ids.is_empty();

    runtime_store.set_disk_menu_entries(ModelRc::from(disk_menu_entries.as_slice()));
    runtime_store.set_has_monitored_disks(has_monitored_disks);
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

pub fn start_monitor(view: &ui::AppWindow) {
    let runtime_store = view.global::<ui::RuntimeStore>();
    if view.global::<ui::ConfigStore>().get_show_fps() {
        crate::tray::set_show_fps(true);
    }
    runtime_store.set_computer_name(get_computer_name().into());
    let model = runtime_store.get_disk_menu_entries();
    let mut has_monitored_disks = false;
    for i in 0..model.row_count() {
        if let Some(entry) = model.row_data(i) {
            if entry.checked {
                has_monitored_disks = true;
                break;
            }
        }
    }
    runtime_store.set_has_monitored_disks(has_monitored_disks);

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
                    let model = runtime_store.get_disk_menu_entries();
                    let mut selected_disk_ids = Vec::new();
                    for i in 0..model.row_count() {
                        if let Some(entry) = model.row_data(i) {
                            if entry.checked {
                                selected_disk_ids.push(entry.id.to_string());
                            }
                        }
                    }

                    if let Err(err) = request_tx.send(MonitorRequest {
                        show_cpu_clock: config_store.get_show_cpu_clock(),
                        show_cpu_power: config_store.get_show_cpu_power(),
                        show_cpu_temp: config_store.get_show_cpu_temp(),
                        show_disk_total: config_store.get_show_disk_total(),
                        show_disk_io: config_store.get_show_disk_io(),
                        show_network: config_store.get_show_network(),
                        selected_disk_ids,
                    }) {
                        error!("send monitor request failed: {}", err);
                    }
                })
                .is_err()
            {
                break;
            }

            let Ok(mut request) = request_rx.recv() else {
                break;
            };
            let had_monitored_disks = !request.selected_disk_ids.is_empty();

            let (cpu_usage, memory_usage) = {
                system.refresh_cpu_specifics(CpuRefreshKind::nothing().with_usage());
                system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());

                let cpu = system.global_cpu_usage();
                let mem = (system.used_memory() as f32 / system.total_memory().max(1) as f32) * 100.0;
                (cpu, mem)
            };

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
                            Err(err) => reason = Some(format!("{err:#}")),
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
                        let message = reason.clone().unwrap_or_else(|| if is_power { "无法读取 CPU 封装能耗" } else { "无法读取 CPU 温度" }.into());
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            let config = ui.global::<ui::ConfigStore>();
                            let enabled = if is_power { config.get_show_cpu_power() } else { config.get_show_cpu_temp() };
                            if enabled {
                                crate::tray::cpu_sensor_error(is_power, message);
                            }
                        });
                    }
                }
            } else {
                sensor = None;
                failures = [0; 2];
            }

            let mut disk_usage = 0.0;
            let mut disk_total_read = _zero_rate.to_string();
            let mut disk_total_write = _zero_rate.to_string();
            let mut monitored_disks = Vec::new();
            let mut has_monitored_disks = had_monitored_disks;

            if request.show_disk_total || request.show_disk_io || had_monitored_disks {
                let mut disk_refresh_kind = DiskRefreshKind::nothing();
                if request.show_disk_total || had_monitored_disks {
                    disk_refresh_kind = disk_refresh_kind.with_storage();
                }
                if request.show_disk_io || had_monitored_disks {
                    disk_refresh_kind = disk_refresh_kind.with_io_usage();
                }

                let (next_disk_usage, next_disk_total_read, next_disk_total_write, next_monitored_disks, next_has_monitored_disks, next_selected_disk_ids) = {
                    disks.refresh_specifics(true, disk_refresh_kind);

                    let selected_ids = if had_monitored_disks {
                        let valid_ids = disks.iter().map(disk_id).collect::<Vec<_>>();
                        retain_selected_disk_ids(&request.selected_disk_ids, &valid_ids)
                    } else {
                        Vec::new()
                    };
                    let has_monitored_disks = !selected_ids.is_empty();

                    let disk_usage = if request.show_disk_total {
                        let (total_space, used_space) = disks.iter().fold((0u64, 0u64), |(total, used), disk| (total + disk.total_space(), used + disk.total_space().saturating_sub(disk.available_space())));
                        if total_space == 0 { 0.0 } else { (used_space as f32 / total_space as f32) * 100.0 }
                    } else {
                        0.0
                    };

                    let mut total_read = 0u64;
                    let mut total_write = 0u64;
                    let mut monitored = Vec::new();
                    if request.show_disk_io || has_monitored_disks {
                        for disk in disks.iter() {
                            let usage = disk.usage();
                            if request.show_disk_io {
                                total_read += usage.read_bytes;
                                total_write += usage.written_bytes;
                            }

                            let id = disk_id(disk);
                            if selected_ids.iter().any(|selected| selected == &id) {
                                let percent = if disk.total_space() == 0 { 0.0 } else { ((disk.total_space().saturating_sub(disk.available_space())) as f32 / disk.total_space() as f32) * 100.0 };
                                monitored.push(ui::DiskIoEntry {
                                    id: id.into(),
                                    name: disk_name(disk).into(),
                                    usage: percent,
                                    read: format_rate(usage.read_bytes).into(),
                                    write: format_rate(usage.written_bytes).into(),
                                });
                            }
                        }
                    }

                    (disk_usage, if request.show_disk_io { format_rate(total_read) } else { _zero_rate.to_string() }, if request.show_disk_io { format_rate(total_write) } else { _zero_rate.to_string() }, monitored, has_monitored_disks, selected_ids)
                };

                disk_usage = next_disk_usage;
                disk_total_read = next_disk_total_read;
                disk_total_write = next_disk_total_write;
                monitored_disks = next_monitored_disks;
                has_monitored_disks = next_has_monitored_disks;
                request.selected_disk_ids = next_selected_disk_ids;
            }

            let (network_rx, network_tx) = if request.show_network {
                networks.refresh(true);

                let (rx, tx) = networks.iter().fold((0u64, 0u64), |(received, sent), (_, data)| (received + data.received(), sent + data.transmitted()));
                (format_rate(rx), format_rate(tx))
            } else {
                (_zero_rate.to_string(), _zero_rate.to_string())
            };

            let weak = weak.clone();
            let selected_disk_ids = request.selected_disk_ids;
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
                runtime_store.set_cpu_usage(cpu_usage);
                if request.show_cpu_clock {
                    runtime_store.set_cpu_clock(cpu_clock);
                }
                if power {
                    runtime_store.set_cpu_power(values[1].max(-1.0));
                }
                if temp {
                    runtime_store.set_cpu_temp(values[0].max(-1.0).round() as i32);
                }
                runtime_store.set_memory_usage(memory_usage);
                runtime_store.set_disk_usage(disk_usage);
                runtime_store.set_network_rx(network_rx.into());
                runtime_store.set_network_tx(network_tx.into());
                runtime_store.set_disk_total_read(disk_total_read.into());
                runtime_store.set_disk_total_write(disk_total_write.into());
                runtime_store.set_monitored_disks(ModelRc::from(monitored_disks.as_slice()));

                if had_monitored_disks {
                    let model = runtime_store.get_disk_menu_entries();
                    let mut entries = Vec::new();
                    for i in 0..model.row_count() {
                        if let Some(mut entry) = model.row_data(i) {
                            entry.checked = selected_disk_ids.iter().any(|selected_id| selected_id == &entry.id.to_string());
                            entries.push(entry);
                        }
                    }
                }

                runtime_store.set_has_monitored_disks(has_monitored_disks);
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
