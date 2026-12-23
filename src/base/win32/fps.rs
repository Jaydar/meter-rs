//! 取本轮活跃应用的最高持续提交率，无应用帧时回退到桌面，不代表显示器 Hz 或实际扫描输出帧率。
use std::{cell::RefCell, collections::HashMap, sync::{Arc, Mutex}, thread};

use anyhow::{Context, Result, ensure};
use windows::{
    core::{GUID, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::ERROR_ACCESS_DENIED,
        System::Diagnostics::Etw::*,
    },
};

const KERNEL: GUID = GUID::from_u128(0x802ec45a_1e99_4b83_9920_87c98277ba9d);
const DWM: GUID = GUID::from_u128(0x9e9bba3c_2e38_40cb_99f4_9e8281425164);

struct Chain {
    seen: i64,
    burst_start: i64,
    last: i64,
    intervals: [i64; 3],
    peak: Option<i64>,
}

#[derive(Default)]
struct Frames {
    observed: bool,
    active_rounds: u8,
    waiting: Option<slint::Weak<crate::ui::AppWindow>>,
    chains: HashMap<(u32, bool, u64), Chain>,
}

impl Frames {
    fn present(&mut self, header: &EVENT_HEADER, chain: u64) {
        if header.ProcessId == std::process::id() { return; }
        let tick = header.TimeStamp;
        let stream = self.chains.entry((header.ProcessId, header.ProviderId == DWM, chain))
            .or_insert(Chain { seen: tick, burst_start: tick, last: tick, intervals: [0; 3], peak: None });
        if tick > stream.seen {
            let previous = stream.seen;
            stream.seen = tick;
            // 亚毫秒间隔必须持续 10ms 才参与比较，避免短促的连续提交抢走最高值。
            let delta = if tick - previous < 10_000 {
                if tick - stream.burst_start < 100_000 { return; }
                tick - previous
            } else {
                stream.burst_start = tick;
                tick - stream.last
            };
            stream.last = tick;
            let [_, a, b] = stream.intervals;
            stream.intervals = [a, b, delta];
            // 连续三个间隔都达到的帧率才计入峰值，避免单次突发提交抬高读数。
            if stream.intervals[0] > 0 {
                let slowest = a.max(b).max(delta);
                stream.peak = Some(slowest.min(stream.peak.unwrap_or(slowest)));
            }
            // 只在等待首个有效读数时通知界面，不逐帧刷新。
            if let Some(weak) = self.waiting.take() {
                let _ = weak.upgrade_in_event_loop(|ui| {
                    use slint::ComponentHandle;
                    let runtime = ui.global::<crate::ui::RuntimeStore>();
                    if runtime.get_fps() == "--" && let Some(fps) = sample(true) {
                        runtime.set_fps(fps.to_string().into());
                    }
                });
            }
        }
    }

    fn event(&mut self, header: &EVENT_HEADER, data: &[u8]) {
        if header.ProviderId == KERNEL && header.EventDescriptor.Id == 184 {
            // DxgKrnl Present：按渲染上下文和窗口分开，忽略失败提交。
            let width = if header.Flags & EVENT_HEADER_FLAG_32_BIT_HEADER as u16 != 0 { 4 } else { 8 };
            let Some(status) = data.get(16 + width..).and_then(|bytes| bytes.first_chunk::<4>()) else { return; };
            if u32::from_le_bytes(*status) != 0 { return; }
            let key = u64::from_le_bytes(*data.first_chunk::<8>().unwrap());
            self.present(header, key);
            return;
        }
        if header.ProviderId == DWM {
            // 141: 桌面 Present 成功；196: 按合成表面分别统计更新，不能叠加。
            let surface = match header.EventDescriptor.Id {
                141 => 0,
                196 => {
                    let Some(id) = data.first_chunk::<8>() else { return; };
                    u64::from_le_bytes(*id)
                }
                _ => return,
            };
            self.present(header, surface);
        }
    }

    fn sample(&mut self, preview: bool, now: i64) -> Option<u32> {
        // task.rs 每轮取一次峰值。预览不清空本轮，首批不足三个间隔时用最新值。
        let mut best = [None; 4];
        for ((_, desktop, _), stream) in &mut self.chains {
            let latest = stream.intervals[2];
            if latest == 0 { continue; }
            self.observed = true;
            let group = if *desktop { 2 } else { 0 };
            let candidate = if let Some(delta) = stream.peak {
                Some((group, delta))
            } else if now - stream.last <= (latest * 3).clamp(1_000_000, 5_000_000) {
                Some((group + 1, latest))
            } else { None };
            if let Some((index, delta)) = candidate {
                best[index] = Some(delta.min(best[index].unwrap_or(delta)));
            }
            if !preview {
                stream.peak = None;
                stream.intervals = [0; 3];
            }
        }
        if !preview {
            self.active_rounds = if best[0].is_some() { self.active_rounds.saturating_add(1) } else { 0 };
            self.chains.retain(|_, stream| now - stream.seen <= 20_000_000);
        }
        let Some(delta) = best.into_iter().flatten().next() else { return self.observed.then_some(0); };
        self.waiting = None;
        Some((10_000_000.0 / delta as f64).round() as u32)
    }
}

unsafe extern "system" fn on_event(record: *mut EVENT_RECORD) {
    // OpenTrace 的 Context 由消费线程持有，直到 ProcessTrace 返回。
    let record = unsafe { &*record };
    if record.UserContext.is_null() {
        return;
    }
    let frames = unsafe { &*record.UserContext.cast::<Mutex<Frames>>() };
    let data = if record.UserData.is_null() { &[][..] } else {
        unsafe { std::slice::from_raw_parts(record.UserData.cast::<u8>(), record.UserDataLength as usize) }
    };
    if let Ok(mut state) = frames.lock() {
        state.event(&record.EventHeader, data);
    }
}

#[repr(C)]
struct Properties {
    trace: EVENT_TRACE_PROPERTIES,
    name: [u16; 128],
}

struct Session {
    desktop: bool,
    warmup: slint::Timer,
    handle: CONTROLTRACE_HANDLE,
    properties: Properties,
    frames: Arc<Mutex<Frames>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let status = unsafe { ControlTraceW(self.handle, PCWSTR::null(), &mut self.properties.trace, EVENT_TRACE_CONTROL_STOP) };
        if let Err(err) = status.ok() { tracing::error!("停止 FPS 会话失败: {err}"); } else {
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

fn enable_provider(handle: CONTROLTRACE_HANDLE, provider: GUID, keyword: u64, ids: [u16; 2]) -> Result<()> {
    // EVENT_FILTER_EVENT_ID 的尾部是变长事件编号数组。
    let filter = [1u16, if ids[1] == 0 { 1 } else { 2 }, ids[0], ids[1]];
    let mut desc = EVENT_FILTER_DESCRIPTOR { Ptr: filter.as_ptr() as u64, Size: 4 + 2 * filter[1] as u32, Type: EVENT_FILTER_TYPE_EVENT_ID };
    let params = ENABLE_TRACE_PARAMETERS { Version: ENABLE_TRACE_PARAMETERS_VERSION_2, EnableFilterDesc: &mut desc, FilterDescCount: 1, ..Default::default() };
    unsafe { EnableTraceEx2(handle, &provider, EVENT_CONTROL_CODE_ENABLE_PROVIDER.0, 0, keyword, 0, 0, Some(&params)) }.ok().context("启用 Present 事件失败")
}

pub(crate) fn enable(enabled: bool) -> Result<()> {
    if !enabled {
        SESSION.set(None);
        return Ok(());
    }
    let name = HSTRING::from(format!("Meter-rs-FPS-{}", std::process::id()));
    let mut properties = Properties { trace: EVENT_TRACE_PROPERTIES::default(), name: [0; 128] };
    properties.trace.Wnode.BufferSize = size_of::<Properties>() as u32;
    properties.trace.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    properties.trace.Wnode.ClientContext = 1;
    properties.trace.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    // 低流量时共享小缓冲，避免各处理器分别等待缓冲区交付。
    properties.trace.BufferSize = 8;
    properties.trace.MinimumBuffers = 32;
    properties.trace.LogFileMode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING;
    properties.trace.FlushTimer = 1;
    let mut handle = CONTROLTRACE_HANDLE::default();
    unsafe {
        let status = StartTraceW(&mut handle, &name, &mut properties.trace);
        ensure!(status != ERROR_ACCESS_DENIED, "当前账户没有 ETW 跟踪权限。请以管理员身份运行 Meter-rs 后再开启 FPS。");
        status.ok().context("启动 FPS 跟踪失败")?;
        let mut session = Session { desktop: true, warmup: slint::Timer::default(), handle, properties, frames: Arc::default(), worker: None };
        enable_provider(handle, KERNEL, 0x0800_0000, [184, 0])?;
        enable_provider(handle, DWM, 128, [141, 196])?;
        let frames = session.frames.clone();
        let mut log = EVENT_TRACE_LOGFILEW::default();
        log.LoggerName = PWSTR(name.as_ptr().cast_mut());
        log.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        log.Anonymous2.EventRecordCallback = Some(on_event);
        log.Context = Arc::as_ptr(&frames).cast_mut().cast();
        let trace = OpenTraceW(&mut log);
        ensure!(trace.Value != u64::MAX, "打开 FPS 事件流失败：{}", windows::core::Error::from_thread());
        let worker = thread::Builder::new().name("fps".into()).spawn(move || {
            crate::task::configure_monitor_thread();
            if let Err(err) = ProcessTrace(&[trace], None, None).ok() { tracing::error!("FPS 事件流中断: {err}"); }
            let _ = CloseTrace(trace);
            drop(frames);
        });
        if worker.is_err() {
            let _ = CloseTrace(trace);
        }
        session.worker = Some(worker?);
        SESSION.set(Some(session));
        sample(true);
    }
    Ok(())
}

/// 首次显示时提前交付事件。
pub(crate) fn warmup(view: &crate::ui::AppWindow) {
    use slint::ComponentHandle;
    let weak = view.as_weak();
    let mut ticks = 0;
    SESSION.with_borrow(|session| {
        let Some(session) = session else { return; };
        if let Ok(mut state) = session.frames.lock() {
            state.waiting = Some(weak.clone());
        }
        if session.warmup.running() { return; }
        session.warmup.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(50), move || {
            ticks += 1;
            let Some(ui) = weak.upgrade() else { return; };
            let runtime = ui.global::<crate::ui::RuntimeStore>();
            if matches!(runtime.get_fps().as_str(), "--" | "0") {
                if let Some(fps) = sample(true) {
                    runtime.set_fps(fps.to_string().into());
                }
            }
            SESSION.with_borrow_mut(|session| {
                let Some(session) = session else { return; };
                if ticks >= 30 || !matches!(runtime.get_fps().as_str(), "--" | "0") {
                    session.warmup.stop();
                } else if matches!(ticks, 1 | 2 | 4 | 8 | 16 | 24) {
                    // 仅首次显示前请求 ETW 提前交付缓冲事件。
                    if let Err(err) = unsafe { ControlTraceW(session.handle, PCWSTR::null(), &mut session.properties.trace, EVENT_TRACE_CONTROL_FLUSH) }.ok() {
                        tracing::warn!("提前交付 FPS 事件失败: {err}");
                    }
                }
            });
        });
    });
}

pub(crate) fn flush() {
    SESSION.with_borrow_mut(|session| {
        let Some(session) = session else { return; };
        if let Err(err) = unsafe { ControlTraceW(session.handle, PCWSTR::null(), &mut session.properties.trace, EVENT_TRACE_CONTROL_FLUSH) }.ok() {
            tracing::warn!("刷新 FPS 事件失败: {err}");
        }
    });
}

pub(crate) fn sample(preview: bool) -> Option<u32> {
    SESSION.with_borrow_mut(|session| {
        let session = session.as_mut()?;
        if session.worker.as_ref()?.is_finished() { return None; }
        // ETW 默认使用自 1601 年起的 FILETIME 时间戳。
        let now = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos() / 100) as i64 + 116_444_736_000_000_000;
        let mut state = session.frames.lock().ok()?;
        let value = state.sample(preview, now);
        let rounds = state.active_rounds;
        drop(state);
        // 连续两轮有应用帧才关闭桌面采集，避免来源频繁切换。
        if !preview && session.desktop && rounds >= 2 {
            let status = unsafe { EnableTraceEx2(session.handle, &DWM, EVENT_CONTROL_CODE_DISABLE_PROVIDER.0, 0, 0, 0, 0, None) };
            if status.is_ok() { session.desktop = false; }
        } else if !preview && !session.desktop && rounds == 0 {
            if let Err(err) = enable_provider(session.handle, DWM, 128, [141, 196]) {
                tracing::warn!("恢复桌面 FPS 采集失败: {err}");
            } else {
                session.desktop = true;
            }
        }
        value
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fastest_chain() {
        let mut frames = Frames::default();
        let mut h = EVENT_HEADER::default();
        h.ProviderId = KERNEL;
        h.EventDescriptor.Id = 184;
        for i in 0..=60 {
            h.TimeStamp = i * 10_000_000 / 60;
            let mut data = [0; 28];
            frames.event(&h, &data);
            if i % 2 == 0 {
                data[0] = 1;
                frames.event(&h, &data);
            }
        }
        assert_eq!(frames.sample(true, 10_000_000), Some(60));
        assert_eq!(frames.sample(false, 10_000_000), Some(60));
        assert_eq!(frames.sample(false, 25_000_000), Some(0));
    }

    #[test]
    fn sporadic_overlay_does_not_replace_game() {
        let mut frames = Frames::default();
        let mut h = EVENT_HEADER::default();
        h.ProviderId = KERNEL;
        for (chain, tick) in [(2, 1_000_000), (1, 9_833_333), (1, 10_000_000), (2, 10_010_000)] {
            h.TimeStamp = tick;
            frames.present(&h, chain);
        }
        assert_eq!(frames.sample(false, 10_020_000), Some(60));
        h.TimeStamp = 10_343_333;
        frames.present(&h, 2);
        assert_eq!(frames.sample(false, 10_350_000), Some(30));
        for tick in [10_750_000, 11_083_333] {
            h.TimeStamp = tick;
            frames.present(&h, 2);
        }
        assert_eq!(frames.sample(false, 11_090_000), Some(30));
    }

    #[test]
    fn reject_short_bursts_before_selecting_max() {
        let mut frames = Frames::default();
        let mut h = EVENT_HEADER::default();
        h.ProviderId = KERNEL;
        for tick in [0, 166_667, 168_667, 169_917] {
            h.TimeStamp = tick;
            frames.present(&h, 1);
        }
        assert_eq!(frames.sample(false, h.TimeStamp), Some(60));
        h.TimeStamp = 333_334;
        frames.present(&h, 1);
        assert_eq!(frames.sample(true, h.TimeStamp), Some(60));
        for i in 0..=20 {
            h.TimeStamp = 333_334 + i * 5_000;
            frames.present(&h, 2);
            assert_eq!(frames.sample(true, h.TimeStamp), Some(if i < 20 { 60 } else { 2000 }));
        }
    }

    #[test]
    fn sustained_peak_resets_each_refresh() {
        let mut frames = Frames::default();
        let mut h = EVENT_HEADER::default();
        h.ProviderId = KERNEL;
        // 90 FPS，随后一次极短提交和一次 1 秒停顿，不能被误判为 500 或 1 FPS。
        for tick in [0, 111_111, 222_222, 333_333, 353_333, 10_353_333] {
            h.TimeStamp = tick;
            frames.present(&h, 1);
        }
        assert_eq!(frames.sample(true, 15_000_000), Some(90));
        assert_eq!(frames.sample(false, 15_000_000), Some(90));
        assert_eq!(frames.active_rounds, 1);
        for i in 0..=30 {
            h.TimeStamp = 15_000_000 + i * 10_000_000 / 30;
            frames.present(&h, 1);
        }
        assert_eq!(frames.sample(false, 30_000_000), Some(30));
        assert_eq!(frames.active_rounds, 2);
        assert_eq!(frames.sample(false, 45_000_000), Some(0));
        assert_eq!(frames.active_rounds, 0);
    }

    #[test]
    fn swap_chain_recovery() {
        let mut frames = Frames::default();
        let mut h = EVENT_HEADER::default();
        h.ProcessId = 17;
        h.ProviderId = KERNEL;
        frames.present(&h, 1);
        assert_eq!(frames.sample(false, 0), None);
        h.TimeStamp = 166_667;
        frames.present(&h, 1);
        assert_eq!(frames.sample(false, h.TimeStamp), Some(60));
        h.TimeStamp += 100;
        frames.present(&h, 2);
        h.TimeStamp += 69_444;
        frames.present(&h, 2);
        assert_eq!(frames.sample(false, h.TimeStamp), Some(144));
    }

    #[test]
    fn separate_video_and_game() {
        let mut frames = Frames::default();
        let mut h = EVENT_HEADER::default();
        h.ProviderId = KERNEL;
        h.EventDescriptor.Id = 184;
        for (pid, interval) in [(19, 83_333), (18, 333_333)] {
            h.ProcessId = pid;
            let data = [0; 28];
            for tick in [1_000_000 - interval, 1_000_000] {
                h.TimeStamp = tick;
                frames.event(&h, &data);
            }
        }
        assert_eq!(frames.sample(true, 1_000_000), Some(120));
        assert_eq!(frames.sample(false, 1_000_000), Some(120));
    }

    #[test]
    fn kernel_present() {
        let mut frames = Frames::default();
        let mut h = EVENT_HEADER::default();
        h.ProviderId = KERNEL;
        h.ProcessId = 17;
        h.EventDescriptor.Id = 184;
        let mut data = [0; 28];
        frames.event(&h, &data);
        h.TimeStamp = 166_667;
        frames.event(&h, &data);
        h.TimeStamp += 100;
        data[24] = 1;
        frames.event(&h, &data);
        frames.event(&h, &data[..8]);
        assert_eq!(frames.sample(false, h.TimeStamp), Some(60));
    }

    #[test]
    fn desktop_fallback() {
        let mut frames = Frames::default();
        let mut h = EVENT_HEADER::default();
        h.ProviderId = DWM;
        h.EventDescriptor.Id = 196;
        for i in 0..=4 {
            h.TimeStamp = i * 100_000;
            frames.event(&h, &1u64.to_le_bytes());
        }
        assert_eq!(frames.sample(true, 400_000), Some(100));
        h.ProviderId = KERNEL;
        for i in 0..=4 {
            h.TimeStamp = i * 200_000;
            frames.present(&h, 1);
        }
        assert_eq!(frames.sample(false, 800_000), Some(50));
    }

    #[test]
    #[ignore = "需要 Windows ETW 会话权限"]
    fn live_session() -> Result<()> {
        enable(true)?;
        for _ in 0..4 {
            thread::sleep(std::time::Duration::from_millis(1500));
            flush();
            thread::sleep(std::time::Duration::from_millis(15));
            println!("FPS: {:?}", sample(false));
        }
        enable(false)?;
        enable(true)?;
        enable(false)
    }
}
