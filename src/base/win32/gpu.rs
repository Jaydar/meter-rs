use std::time::Instant;
use libloading::os::windows::Library;
use windows::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32;
use windows::{
    Wdk::Graphics::Direct3D::*,
    Win32::{Foundation::LUID, Graphics::Dxgi::*},
};

use crate::ui;

pub struct Gpu {
    pub id: String,
    pub title: slint::SharedString,
    luid: LUID,
    total: usize,
    vendor: u32,
    power: Option<Power>,
    running: Vec<Option<i64>>,
    last: Option<Instant>,
    segments: u32,
}

pub fn enumerate() -> Vec<Gpu> {
    let mut cards = Vec::<Gpu>::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return cards };
        for index in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(index) else { break };
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let name = String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_string();
            let key = format!("{:04x}-{:04x}-{:08x}-", desc.VendorId, desc.DeviceId, desc.SubSysId);
            let ordinal = cards.iter().filter(|gpu| gpu.id.starts_with(&key)).count();
            cards.push(Gpu {
                id: format!("{key}{ordinal}"),
                title: name.replace("NVIDIA GeForce ", "").replace(" Laptop GPU", "").replace("AMD Radeon(TM)", "Radeon").into(),
                luid: desc.AdapterLuid,
                total: desc.DedicatedVideoMemory,
                vendor: desc.VendorId,
                power: None,
                running: Vec::new(),
                last: None,
                segments: 0,
            });
        }
    }
    cards
}

impl Gpu {
    fn query(&self, kind: D3DKMT_QUERYSTATISTICS_TYPE, index: u32) -> Option<D3DKMT_QUERYSTATISTICS_RESULT> {
        let mut query = D3DKMT_QUERYSTATISTICS { Type: kind, AdapterLuid: self.luid, ..Default::default() };
        if kind == D3DKMT_QUERYSTATISTICS_NODE {
            query.Anonymous.QueryNode.NodeId = index;
        } else if kind == D3DKMT_QUERYSTATISTICS_SEGMENT {
            query.Anonymous.QuerySegment.SegmentId = index;
        }
        unsafe { D3DKMTQueryStatistics(&raw mut query).ok().ok()? };
        Some(query.QueryResult)
    }

    pub fn sample(&mut self) -> ui::GpuEntry {
        let mut entry = ui::GpuEntry {
            name: self.title.clone(),
            usage: -1.0,
            id: self.id.as_str().into(),
            used: -1.0,
            capacity: self.total as f32 / 1073741824.0,
            clock: -1,
            temp: -1,
            power: -1,
        };
        if self.running.is_empty() {
            let Some(result) = self.query(D3DKMT_QUERYSTATISTICS_ADAPTER, 0) else { return entry };
            let info = unsafe { result.AdapterInformation };
            self.running.resize(info.NodeCount as usize, None);
            self.segments = info.NbSegments;
            self.power = Power::open(self.vendor, self.luid);
        }
        if let Some(power) = &self.power {
            entry.power = power.watts().unwrap_or(-1);
        }

        // 各引擎可并行运行，取最忙引擎的利用率。RunningTime 单位为 100 ns。
        let now = Instant::now();
        let elapsed = self.last.replace(now).map(|last| (now - last).as_secs_f64() * 10_000_000.0).unwrap_or_default();
        for i in 0..self.running.len() {
            let Some(result) = self.query(D3DKMT_QUERYSTATISTICS_NODE, i as u32) else {
                self.running[i] = None;
                continue;
            };
            let node = unsafe { result.NodeInformation };
            let time = node.GlobalInformation.RunningTime;
            if let Some(prev) = self.running[i].replace(time) {
                if time >= prev && elapsed > 0.0 {
                    entry.usage = entry.usage.max(((time - prev) as f64 * 100.0 / elapsed).min(100.0) as f32);
                }
            }
            if i == 0 && node.NodePerfData.Frequency > 0 {
                entry.clock = (node.NodePerfData.Frequency / 1_000_000) as i32;
            }
        }

        let mut used = [0u64; 2];
        let mut complete = self.segments > 0;
        for i in 0..self.segments {
            let Some(result) = self.query(D3DKMT_QUERYSTATISTICS_SEGMENT, i) else {
                complete = false;
                break;
            };
            let segment = unsafe { result.SegmentInformation };
            used[(segment.Aperture != 0) as usize] += segment.BytesResident;
        }
        if complete {
            entry.used = used[(self.total == 0) as usize] as f32 / 1073741824.0;
        }

        if let Some(result) = self.query(D3DKMT_QUERYSTATISTICS_PHYSICAL_ADAPTER, 0) {
            let temp = unsafe { result.PhysAdapterInformation.AdapterPerfData.Temperature };
            if (1..=1500).contains(&temp) {
                entry.temp = (temp / 10) as i32;
            }
        }
        entry
    }

    pub fn reset(&mut self) {
        if self.last.take().is_some() {
            self.running.clear();
            self.power = None;
        }
    }
}

// NVML 和 ADL 的编号与 DXGI 不一定相同，按 PCI 地址匹配。
enum Power {
    Nvidia {
        _lib: Library,
        device: usize,
        read: unsafe extern "C" fn(usize, *mut u32) -> i32,
        shutdown: unsafe extern "C" fn() -> i32,
    },
    Amd {
        _lib: Library,
        context: usize,
        index: i32,
        read: unsafe extern "C" fn(usize, i32, *mut Metrics) -> i32,
        destroy: unsafe extern "C" fn(usize) -> i32,
    },
}

#[repr(C)]
struct Metrics {
    size: i32,
    sensors: [[i32; 2]; 256],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AdapterInfo {
    size: i32,
    index: i32,
    udid: [u8; 256],
    pci: [u32; 3],
    vendor: i32,
    names: [u8; 512],
    present: i32,
    exists: i32,
    paths: [u8; 768],
    display: i32,
}

impl Power {
    fn open(vendor: u32, luid: LUID) -> Option<Self> {
        let dll = match vendor {
            0x10de => "nvml.dll",
            0x1002 => "atiadlxx.dll",
            _ => return None,
        };
        unsafe {
            let mut open = D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: luid, ..Default::default() };
            D3DKMTOpenAdapterFromLuid(&mut open).ok().ok()?;
            let mut pci = D3DKMT_ADAPTERADDRESS::default();
            let status = D3DKMTQueryAdapterInfo(&mut D3DKMT_QUERYADAPTERINFO {
                hAdapter: open.hAdapter,
                Type: KMTQAITYPE_ADAPTERADDRESS,
                pPrivateDriverData: (&raw mut pci).cast(),
                PrivateDriverDataSize: size_of_val(&pci) as u32,
            });
            let _ = D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: open.hAdapter });
            status.ok().ok()?;
            let lib = Library::load_with_flags(dll, LOAD_LIBRARY_SEARCH_SYSTEM32.0).ok()?;
            if vendor == 0x10de {
                let init = *lib.get::<unsafe extern "C" fn() -> i32>(b"nvmlInit_v2").ok()?;
                let lookup = *lib.get::<unsafe extern "C" fn(*const i8, *mut usize) -> i32>(b"nvmlDeviceGetHandleByPciBusId_v2").ok()?;
                let read = *lib.get(b"nvmlDeviceGetPowerUsage").ok()?;
                let shutdown = *lib.get::<unsafe extern "C" fn() -> i32>(b"nvmlShutdown").ok()?;
                let address = format!("0000:{:02x}:{:02x}.{}\0", pci.BusNumber, pci.DeviceNumber, pci.FunctionNumber);
                let mut device = 0;
                if init() != 0 { return None; }
                if lookup(address.as_ptr().cast(), &mut device) != 0 {
                    shutdown();
                    return None;
                }
                return Some(Self::Nvidia { _lib: lib, device, read, shutdown });
            }

            unsafe extern "C" fn alloc(size: i32) -> *mut std::ffi::c_void {
                unsafe extern "C" { fn malloc(size: usize) -> *mut std::ffi::c_void; }
                unsafe { malloc(size as usize) }
            }
            let init = *lib.get::<unsafe extern "C" fn(unsafe extern "C" fn(i32) -> *mut std::ffi::c_void, i32, *mut usize) -> i32>(b"ADL2_Main_Control_Create").ok()?;
            let count = *lib.get::<unsafe extern "C" fn(usize, *mut i32) -> i32>(b"ADL2_Adapter_NumberOfAdapters_Get").ok()?;
            let info = *lib.get::<unsafe extern "C" fn(usize, *mut AdapterInfo, i32) -> i32>(b"ADL2_Adapter_AdapterInfo_Get").ok()?;
            let read = *lib.get(b"ADL2_New_QueryPMLogData_Get").ok()?;
            let destroy = *lib.get::<unsafe extern "C" fn(usize) -> i32>(b"ADL2_Main_Control_Destroy").ok()?;
            let mut context = 0;
            if init(alloc, 1, &mut context) != 0 { return None; }
            let mut n = 0;
            if count(context, &mut n) == 0 && n > 0 {
                let mut adapters = vec![std::mem::zeroed::<AdapterInfo>(); n as usize];
                if info(context, adapters.as_mut_ptr(), size_of_val(adapters.as_slice()) as i32) == 0 {
                    if let Some(adapter) = adapters.iter().find(|a| a.pci == [pci.BusNumber, pci.DeviceNumber, pci.FunctionNumber]) {
                        return Some(Self::Amd { _lib: lib, context, index: adapter.index, read, destroy });
                    }
                }
            }
            destroy(context);
            None
        }
    }

    fn watts(&self) -> Option<i32> {
        unsafe {
            match self {
                Self::Nvidia { device, read, .. } => {
                    let mut mw = 0;
                    (read(*device, &mut mw) == 0).then_some((mw / 1000) as i32)
                }
                Self::Amd { context, index, read, .. } => {
                    let mut data = Metrics { size: size_of::<Metrics>() as i32, sensors: [[0; 2]; 256] };
                    if read(*context, *index, &mut data) != 0 { return None; }
                    // 同时上报 CPU 功耗的 APU 只取 GFX，避免把整包功耗算给核显。
                    const BOARD: usize = 73;
                    const ASIC: usize = 23;
                    const GFX: usize = 30;
                    const CPU: usize = 33;
                    let sensors: &[usize] = if data.sensors[CPU][0] != 0 { &[GFX] } else { &[BOARD, GFX, ASIC] };
                    sensors.iter().find_map(|&i| {
                        let [supported, watts] = data.sensors[i];
                        (supported != 0 && watts >= 0).then_some(watts)
                    })
                }
            }
        }
    }
}

impl Drop for Power {
    fn drop(&mut self) {
        unsafe {
            match self {
                Self::Nvidia { shutdown, .. } => shutdown(),
                Self::Amd { context, destroy, .. } => destroy(*context),
            };
        }
    }
}

#[test]
#[ignore]
fn live_gpu() {
    let mut cards = enumerate();
    assert!(!cards.is_empty());
    for card in &mut cards { card.sample(); }
    std::thread::sleep(std::time::Duration::from_millis(1500));
    for card in &mut cards {
        let v = card.sample();
        println!("{}: {}% {} {} MHz {} C {} W", v.name, v.usage, v.used, v.clock, v.temp, v.power);
        assert!((0.0..=100.0).contains(&v.usage));
    }
}
