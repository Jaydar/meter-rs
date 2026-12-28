use std::{cell::RefCell, time::Duration};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::{base::config, service, tray, ui, view::{AppView, ViewTrait}, win32};

const GROUPS: [(&str, &str); 6] = [
    ("system", "系统"), ("cpu", "CPU"), ("dimm", "内存"),
    ("drive", "磁盘"), ("gpu", "GPU"), ("partition", "分区"),
];

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Layouts {
    cards: Layout,
    simple: Layout,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct Layout {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    hidden: Vec<String>,
    items: Vec<Choice>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct Choice {
    key: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    enabled: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    system: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    value: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    total: bool,
}

struct Metric {
    kind: &'static str,
    label: &'static str,
    origin: &'static str,
    id: String,
    index: i32,
    name: String,
    initial: Choice,
}

impl Metric {
    fn home(&self) -> &str {
        if matches!(self.origin, "gpu" | "drive" | "dimm") && !self.id.is_empty() { &self.id } else { self.origin }
    }

    fn group(&self, choice: &Choice) -> &str {
        if choice.system { "system" } else { self.home() }
    }

    fn caption(&self, simple: bool) -> String {
        if simple && self.kind == "gpu_temp" { return "GPU温度".into(); }
        if simple && self.origin == "dimm" { return format!("内存{}", self.label); }
        if simple && self.origin == "drive" {
            return format!("磁盘{}", self.label.trim_start_matches("空间"));
        }
        if self.origin == "gpu" && !self.name.is_empty() { return format!("{} · {}", self.label, self.name); }
        if self.name.is_empty() { self.label.into() } else { format!("{} · {}", self.name, self.label) }
    }
}

#[derive(Default)]
struct State {
    layouts: Layouts,
    catalog: Vec<Metric>,
    editor: Option<slint::Weak<ui::DisplayWindow>>,
    collapsed: [Vec<String>; 2],
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

pub fn load(layouts: Layouts) {
    STATE.with_borrow_mut(|state| state.layouts = layouts);
}

pub fn saved_layouts() -> Layouts {
    STATE.with_borrow(|state| state.layouts.clone())
}

impl State {
    fn layout(&self, simple: bool) -> &Layout {
        if simple { &self.layouts.simple } else { &self.layouts.cards }
    }

    fn entries(&self, simple: bool) -> impl Iterator<Item = (&Choice, &Metric)> + Clone {
        self.layout(simple).items.iter().filter_map(|choice| {
            self.catalog.iter().find(|m| m.initial.key == choice.key).map(|m| (choice, m))
        })
    }

    fn populate(&mut self, simple: bool, reset: bool) {
        let layout = if simple { &mut self.layouts.simple } else { &mut self.layouts.cards };
        if reset { *layout = Layout::default(); }
        // 合并旧的上传、下载项，优先保留已启用项的位置和分组。
        if let Some(item) = layout.items.iter_mut().filter(|item| matches!(item.key.as_str(), "tx" | "rx")).min_by_key(|item| !item.enabled) {
            item.key = "traffic".into();
            layout.items.retain(|item| !matches!(item.key.as_str(), "tx" | "rx"));
        }
        for metric in &self.catalog {
            if layout.items.iter().any(|item| item.key == metric.initial.key) { continue; }
            let mut choice = metric.initial.clone();
            if reset {
                choice.enabled = matches!(metric.kind, "cpu" | "memory" | "disk");
            }
            if simple { choice.total = false; }
            layout.items.push(choice);
        }
        // 合入系统后，原先整组隐藏的指标仍保持关闭。
        layout.hidden.retain(|group| {
            let keys: &[&str] = match group.as_str() {
                "memory" => &["memory", "commit"],
                "storage" => &["disk", "io"],
                "network" => &["traffic"],
                _ => return true,
            };
            for item in &mut layout.items {
                if !item.system && keys.contains(&item.key.as_str()) { item.enabled = false; }
            }
            false
        });
        if simple { layout.items.sort_by_key(|item| !item.enabled); }
    }

    fn rows(&self, simple: bool, pending: bool) -> Vec<ui::SettingRow> {
        let row = |(item, metric): (&Choice, &Metric)| ui::SettingRow {
            key: item.key.as_str().into(),
            kind: metric.kind.into(), id: metric.id.as_str().into(), index: metric.index,
            label: if matches!(metric.origin, "gpu" | "drive" | "dimm") && !item.system && !(simple && item.enabled) {
                metric.label.into()
            } else {
                metric.caption(simple).into()
            },
            group: metric.group(item).into(), origin: metric.home().into(),
            checked: item.enabled, format_index: item.value as i32, total: item.total,
            capacity: matches!(metric.kind, "memory" | "commit" | "disk" | "space" | "vram" | "volume"),
            locked: pending && matches!(metric.kind, "temp" | "power" | "fps" | "dimm_temp"),
            ..Default::default()
        };
        let mut rows = Vec::new();
        let mut entries = self.entries(simple).collect::<Vec<_>>();
        if simple {
            rows.extend(entries.iter().copied().filter(|(item, _)| item.enabled).map(row));
            entries = self.catalog.iter().filter_map(|metric| {
                self.layouts.simple.items.iter().find(|item| !item.enabled && item.key == metric.initial.key)
                    .map(|item| (item, metric))
            }).collect();
        }
        let mut groups = Vec::new();
        for (key, name) in GROUPS {
            if matches!(key, "gpu" | "drive" | "dimm") {
                for metric in self.catalog.iter().filter(|m| m.origin == key) {
                    if !groups.iter().any(|&(id, _)| id == metric.home()) {
                        groups.push((metric.home(), format!("{name} · {}", metric.name)));
                    }
                }
            } else {
                groups.push((key, name.to_string()));
            }
        }
        for (group, name) in groups {
            let members = entries.iter().copied().filter(|(item, metric)| metric.group(item) == group);
            let count = members.clone().count();
            if simple && count == 0 { continue; }
            let selected = members.clone().filter(|(item, _)| item.enabled).count();
            let collapsed = self.collapsed[simple as usize].iter().any(|id| id == group);
            rows.push(ui::SettingRow {
                key: group.into(), label: name.into(), header: true, collapsed,
                count: if simple { count.to_string() } else { format!("{selected} / {count}") }.into(),
                checked: !simple && selected > 0 && !self.layouts.cards.hidden.iter().any(|id| id == group),
                locked: count == 0 || pending,
                ..Default::default()
            });
            if !collapsed { rows.extend(members.map(row)); }
        }
        rows
    }

    fn change(&mut self, simple: bool, action: &str, key: &str, target: Option<&ui::SettingRow>) {
        if action == "reset" {
            self.populate(simple, true);
            self.collapsed[simple as usize].clear();
            return;
        }
        if action == "fold" {
            let collapsed = &mut self.collapsed[simple as usize];
            if collapsed.iter().any(|id| id == key) {
                collapsed.retain(|id| id != key);
            } else {
                collapsed.push(key.into());
            }
            return;
        }
        let layout = if simple { &mut self.layouts.simple } else { &mut self.layouts.cards };
        if action == "group" && !simple {
            let group = |item: &Choice| self.catalog.iter().any(|m| m.initial.key == item.key && m.group(item) == key);
            let hidden = layout.hidden.iter().any(|id| id == key);
            layout.hidden.retain(|id| id != key);
            if !layout.items.iter().any(|item| group(item) && item.enabled) {
                for item in layout.items.iter_mut().filter(|item| group(item)) { item.enabled = true; }
            } else if !hidden {
                layout.hidden.push(key.into());
            }
            return;
        }
        let Some(from) = layout.items.iter().position(|item| item.key == key) else { return };
        let item = &mut layout.items[from];
        let Some(metric) = self.catalog.iter().find(|m| m.initial.key == key) else { return };
        match action {
            "toggle" => {
                item.enabled = !item.enabled;
                if simple {
                    layout.items.sort_by_key(|item| !item.enabled);
                } else if item.enabled {
                    layout.hidden.retain(|id| id != metric.group(item));
                }
            }
            "total" if !simple => item.total = !item.total,
            "value" | "percent" => item.value = action == "value",
            "move" | "drag" => {
                let mut to = usize::MAX;
                let group = if let Some(dest) = target {
                    if dest.key == key || (simple && (!item.enabled || !dest.checked)) { return; }
                    if dest.header { dest.key.as_str() } else { dest.group.as_str() }
                } else if item.system { metric.home() } else { "system" };
                if !simple {
                    if group != "system" && group != metric.home() { return; }
                    item.system = group == "system" && metric.origin != "system";
                    if item.enabled { layout.hidden.retain(|id| id != group); }
                }
                if let Some(dest) = target.filter(|d| !d.header) {
                    let Some(index) = layout.items.iter().position(|choice| choice.key == dest.key.as_str()) else { return };
                    to = index;
                }
                let item = layout.items.remove(from);
                layout.items.insert(to.min(layout.items.len()), item);
            }
            _ => {}
        }
    }
}

pub fn initialize(app: &ui::AppWindow) {
    let c = app.global::<ui::ConfigStore>();
    let r = app.global::<ui::RuntimeStore>();
    let mut catalog = Vec::new();
    let mut add = |origin, kind, label, enabled, device: Option<(usize, &ui::DeviceMenuEntry)>| {
        let (index, id, name) = device.map(|(i, d)| (i as i32, d.id.to_string(), d.name.to_string())).unwrap_or_default();
        let initial = Choice {
            key: if id.is_empty() { String::from(kind) } else { format!("{kind}:{id}") },
            enabled, system: false,
            value: matches!(kind, "commit" | "vram"),
            total: matches!(kind, "memory" | "commit" | "disk" | "vram"),
        };
        catalog.push(Metric { kind, label, origin, id, index, name, initial });
    };
    add("system", "hostname", "主机名", c.get_show_hostname(), None);
    add("system", "fps", "FPS", c.get_show_fps(), None);
    add("cpu", "cpu", "CPU 占用", c.get_show_cpu(), None);
    add("cpu", "clock", "CPU 主频", c.get_show_cpu_clock(), None);
    add("cpu", "power", "CPU 功耗", c.get_show_cpu_power(), None);
    add("cpu", "temp", "CPU 温度", c.get_show_cpu_temp(), None);
    add("system", "memory", "内存占用", c.get_show_memory(), None);
    add("system", "commit", "虚拟内存", c.get_show_virtual_memory(), None);
    add("system", "disk", "磁盘占用", c.get_show_disk_total(), None);
    add("system", "io", "磁盘读写", c.get_show_disk_io(), None);
    let dimms = r.get_dimms();
    for (i, module) in dimms.iter().enumerate() {
        let name = if dimms.iter().any(|d| d.name == module.name && d.id != module.id) {
            format!("{} #{}", module.name, i + 1).into()
        } else { module.name };
        let device = ui::DeviceMenuEntry { id: module.id, name, checked: false };
        for (kind, label) in [("dimm_capacity", "容量"), ("dimm_temp", "温度"), ("dimm_speed", "速率"), ("dimm_max", "最高速率")] {
            add("dimm", kind, label, false, Some((i, &device)));
        }
    }
    let drives = r.get_drive_menu_entries();
    let gpus = r.get_gpu_menu_entries();
    for (origin, devices, metrics) in [
        ("drive", &drives, [("space", "空间占用"), ("busy", "活动时间"), ("drive_temp", "温度"), ("health", "健康度"), ("drive_io", "读写")]),
        ("gpu", &gpus, [("gpu", "GPU 占用"), ("vram", "GPU 显存"), ("gpu_clock", "GPU 主频"), ("gpu_power", "GPU 功耗"), ("gpu_temp", "GPU 温度")]),
    ] {
        for (i, mut d) in devices.iter().enumerate() {
            if devices.iter().any(|other| other.name == d.name && other.id != d.id) {
                d.name = format!("{} #{}", d.name, i + 1).into();
            }
            for (kind, label) in metrics {
                add(origin, kind, label, d.checked, Some((i, &d)));
            }
        }
    }
    for (i, d) in r.get_disk_menu_entries().iter().enumerate() {
        add("partition", "volume", "空间占用", d.checked, Some((i, &d)));
        add("partition", "volume_io", "读写", d.checked, Some((i, &d)));
    }
    add("system", "traffic", "上传 / 下载", c.get_show_network(), None);
    STATE.with_borrow_mut(|state| {
        // 将旧版整组隐藏设置迁移到各设备的稳定 ID。
        let hidden = &mut state.layouts.cards.hidden;
        if hidden.iter().any(|id| id == "gpu") {
            hidden.retain(|id| id != "gpu");
            hidden.extend(gpus.iter().map(|d| d.id.to_string()));
        }
        if hidden.iter().any(|id| id == "drive") {
            hidden.retain(|id| id != "drive");
            hidden.push("storage".into());
            hidden.extend(drives.iter().map(|d| d.id.to_string()));
        }
        state.catalog = catalog;
        state.populate(false, false);
        state.populate(true, false);
    });
    // 旧配置只作为首次布局的来源，采集状态从当前布局重新生成。
    c.set_show_fps(false);
    c.set_show_cpu_power(false);
    c.set_show_cpu_temp(false);
}

pub fn apply(app: &ui::AppWindow, rollback: Option<(Layouts, ui::DisplayMode)>) {
    let c = app.global::<ui::ConfigStore>();
    let r = app.global::<ui::RuntimeStore>();
    let simple = c.get_display_mode() != ui::DisplayMode::Normal;
    let previous = (c.get_show_fps() as u8) * service::FPS | (c.get_show_cpu_temp() as u8) * service::TEMP
        | (c.get_show_cpu_power() as u8) * service::POWER | (r.get_show_dimm_temp() as u8) * service::DIMM;
    let mask = STATE.with_borrow(|state| {
        let active = state.entries(simple).filter(|(item, metric)| {
            item.enabled && (simple || !state.layouts.cards.hidden.iter().any(|id| id == metric.group(item)))
        }).collect::<Vec<_>>();
        let has = |kind: &str| active.iter().any(|(_, m)| m.kind == kind);
        c.set_show_hostname(has("hostname"));
        c.set_show_cpu(has("cpu"));
        if !has("clock") { r.set_cpu_clock(-1.0); }
        c.set_show_cpu_clock(has("clock"));
        c.set_show_memory(has("memory"));
        c.set_show_virtual_memory(has("commit"));
        c.set_show_disk_total(has("disk"));
        c.set_show_disk_io(has("io"));
        c.set_show_network(has("traffic"));
        let select = |model: ModelRc<ui::DeviceMenuEntry>, origin| {
            model.iter().map(|mut entry| {
                entry.checked = active.iter().any(|(_, m)| m.origin == origin && m.id == entry.id.as_str());
                entry
            }).collect::<Vec<_>>()
        };
        let drives = select(r.get_drive_menu_entries(), "drive");
        let gpus = select(r.get_gpu_menu_entries(), "gpu");
        let partitions = select(r.get_disk_menu_entries(), "partition");
        r.set_drive_menu_entries(ModelRc::from(drives.as_slice()));
        r.set_gpu_menu_entries(ModelRc::from(gpus.as_slice()));
        r.set_disk_menu_entries(ModelRc::from(partitions.as_slice()));

        let mut cards: Vec<(String, String, Vec<ui::DisplayMetric>)> = Vec::new();
        let mut compact = Vec::new();
        for (group, _) in GROUPS {
            for &(item, m) in &active {
                if !simple && (if item.system { "system" } else { m.origin }) != group { continue; }
                let metric = ui::DisplayMetric {
                    kind: m.kind.into(), id: m.id.as_str().into(), index: m.index,
                    label: if !simple && item.system && !m.name.is_empty() {
                        format!("{} · {}", m.label, m.name).into()
                    } else if simple { m.caption(simple).into() } else { m.label.into() },
                    value: item.value, total: !simple && item.total,
                };
                if simple {
                    compact.push(metric);
                    continue;
                }
                let key = if item.system || m.id.is_empty() { group } else { &m.id };
                let idx = cards.iter().position(|(id, _, _)| id == key).unwrap_or_else(|| {
                    let title = if item.system { String::new() } else { m.name.clone() };
                    cards.push((key.into(), title, Vec::new()));
                    cards.len() - 1
                });
                cards[idx].2.push(metric);
            }
            if simple { break; }
        }
        let cards = cards.into_iter().map(|(_, title, rows)| ui::DisplayCard {
            title: title.into(), metrics: ModelRc::from(rows.as_slice()),
        }).collect::<Vec<_>>();
        r.set_cards(ModelRc::from(cards.as_slice()));
        r.set_compact(ModelRc::from(compact.as_slice()));
        (has("fps") as u8) * service::FPS | (has("temp") as u8) * service::TEMP
            | (has("power") as u8) * service::POWER | (has("dimm_temp") as u8) * service::DIMM
    });
    refresh_editor(app);
    if !app.window().is_visible() { return; }
    let added = mask & !previous;
    if !r.get_cpu_sensor_pending() {
        if added != 0 && let Some((layouts, mode)) = rollback {
            r.set_cpu_sensor_pending(true);
            refresh_editor(app);
            std::thread::spawn(move || {
                let result = service::prepare(added);
                let _ = slint::invoke_from_event_loop(move || {
                    let app = &ui::use_view::<AppView>().ui;
                    app.global::<ui::RuntimeStore>().set_cpu_sensor_pending(false);
                    if !matches!(result, Ok(true)) {
                        if let Err(err) = result { tracing::warn!("采集服务: {err:#}"); }
                        load(layouts);
                        app.global::<ui::ConfigStore>().set_display_mode(mode);
                    }
                    apply(app, None);
                    tray::sync_tray();
                    config::save(app);
                });
            });
        } else {
            c.set_show_fps(mask & service::FPS != 0);
            c.set_show_cpu_temp(mask & service::TEMP != 0);
            c.set_show_cpu_power(mask & service::POWER != 0);
            r.set_show_dimm_temp(mask & service::DIMM != 0);
            service::subscribe(app, mask);
        }
    }

    // 增减卡片时保留原来贴住的右边或下边，避免新卡片伸到屏幕外。
    let hwnd = crate::win32::MAIN_HWND.load(std::sync::atomic::Ordering::Relaxed);
    let area = if app.global::<ui::ConfigStore>().get_snap_mode() == ui::SnapMode::FullScreen {
        crate::win32::get_monitor_area(hwnd)
    } else {
        crate::win32::get_work_area(hwnd)
    };
    if let Some((left, top, right, bottom)) = area {
        let weak = app.as_weak();
        let pos = app.window().position();
        let old = app.window().size();
        slint::Timer::single_shot(Duration::from_millis(60), move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.window().position() != pos { return; }
            let size = ui.window().size();
            let x = right - size.width as i32;
            let y = bottom - size.height as i32;
            let x = if pos.x + old.width as i32 == right { x } else { pos.x.min(x) };
            let y = if pos.y + old.height as i32 == bottom { y } else { pos.y.min(y) };
            ui.window().set_position(slint::PhysicalPosition::new(x.max(left), y.max(top)));
        });
    }
}

pub fn visible_editor() -> Option<ui::DisplayWindow> {
    STATE.with_borrow(|state| state.editor.as_ref()?.upgrade().filter(|editor| editor.window().is_visible()))
}

fn refresh_editor(app: &ui::AppWindow) {
    STATE.with_borrow(|state| {
        let Some(editor) = state.editor.as_ref().and_then(|weak| weak.upgrade()) else { return };
        let simple = editor.get_simple();
        let active = app.global::<ui::ConfigStore>().get_display_mode() != ui::DisplayMode::Normal;
        editor.set_active(active == simple);
        let rows = state.rows(simple, app.global::<ui::RuntimeStore>().get_cpu_sensor_pending());
        editor.set_rows(ModelRc::new(VecModel::from(rows)));
    });
}

pub struct DisplayView {
    ui: ui::DisplayWindow,
}

impl ViewTrait for DisplayView {
    fn new() -> Self {
        let ui = ui::DisplayWindow::new().expect("create DisplayWindow failed");
        #[cfg(feature = "delta")]
        {
            ui.set_portable(crate::install::available());
            ui.on_install(crate::install::show);
        }
        STATE.with_borrow_mut(|state| state.editor = Some(ui.as_weak()));
        ui.on_edit({
            let weak = ui.as_weak();
            move |action, index, target| {
                let Some(editor) = weak.upgrade() else { return };
                let app = &ui::use_view::<AppView>().ui;
                let simple = editor.get_simple();
                if app.global::<ui::RuntimeStore>().get_cpu_sensor_pending() && action != "tab" && action != "fold" {
                    refresh_editor(app);
                    return;
                }
                if action == "activate" {
                    tray::set_display_mode(if simple { ui::DisplayMode::Simple } else { ui::DisplayMode::Normal });
                    return;
                }
                let rows = editor.get_rows();
                let row = rows.row_data(index as usize).unwrap_or_default();
                let dest = rows.row_data(target as usize);
                if action == "drag" && dest.is_none() { return; }
                let before = saved_layouts();
                STATE.with_borrow_mut(|state| state.change(simple, action.as_str(), row.key.as_str(), dest.as_ref()));
                if action == "fold" || action == "tab" {
                    refresh_editor(app);
                    return;
                }
                if editor.get_active() {
                    apply(app, Some((before, app.global::<ui::ConfigStore>().get_display_mode())));
                    if app.global::<ui::RuntimeStore>().get_cpu_sensor_pending() { return; }
                } else {
                    refresh_editor(app);
                }
                config::save(app);
            }
        });
        Self { ui }
    }

    fn show(&self) -> anyhow::Result<()> {
        let app = &ui::use_view::<AppView>().ui;
        let c = app.global::<ui::ConfigStore>();
        self.set_theme(c.get_theme_mode());
        self.ui.global::<ui::RuntimeStore>().set_dimms(app.global::<ui::RuntimeStore>().get_dimms());
        self.ui.set_simple(c.get_display_mode() != ui::DisplayMode::Normal);
        refresh_editor(app);
        self.ui.show()?;
        win32::center_window(&self.ui);
        Ok(())
    }

    fn set_theme(&self, mode: ui::ThemeMode) {
        ui::set_theme(&self.ui, mode);
    }

    fn as_any(&self) -> &dyn std::any::Any { self }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        let mut state = State::default();
        for (origin, kind, enabled) in [("cpu", "cpu", true), ("system", "memory", true), ("gpu", "vram", false)] {
            state.catalog.push(Metric {
                kind, origin, label: kind, id: String::new(), index: 0, name: String::new(),
                initial: Choice { key: kind.into(), enabled, total: kind == "memory", ..Default::default() },
            });
        }
        state.populate(false, false);
        state.populate(true, false);
        state
    }

    #[test]
    fn system_drop_and_empty_group() {
        let mut state = state();
        let rows = state.rows(false, false);
        state.change(false, "group", "gpu", None);
        state.change(false, "drag", "vram", Some(&rows[0]));
        let rows = state.rows(false, false);
        assert_eq!(rows[1].key, "memory");
        assert_eq!(rows[2].key, "vram");
        assert!(rows[2].checked);
        assert!(rows.iter().find(|r| r.key == "gpu").unwrap().locked);
        state.change(false, "group", "system", None);
        let rows = state.rows(false, false);
        assert!(!rows[0].checked && rows[1].checked && rows[2].checked);
        state.change(false, "move", "vram", None);
        assert!(state.rows(false, false).iter().find(|r| r.key == "gpu").unwrap().checked);
    }

    #[test]
    fn independent_order_and_defaults() {
        let mut state = state();
        state.change(false, "total", "memory", None);
        state.change(true, "toggle", "vram", None);
        state.change(true, "value", "vram", None);
        let rows = state.rows(true, false);
        state.change(true, "drag", "vram", Some(&rows[0]));
        state.change(true, "toggle", "cpu", None);
        assert!(!state.layout(false).items[1].total);
        state.change(false, "reset", "", None);
        assert!(state.layout(false).items[1].total);
        let rows = state.rows(true, false);
        assert_eq!(rows[0].key, "vram");
        assert!(rows[0].format_index == 1 && rows[0].checked);
        assert!(rows[2].header && rows[2].key == "cpu");
        assert!(!rows[3].checked && rows[3].key == "cpu");
        assert!(rows.iter().all(|r| !r.total));
        state.change(true, "reset", "", None);
        assert_eq!(state.rows(true, false)[0].key, "cpu");
    }

    #[test]
    fn separate_gpu_groups_and_compact_selection() {
        let mut state = State::default();
        for (i, (id, name)) in [("device-a", "RTX 5060"), ("device-b", "Radeon 610M")].into_iter().enumerate() {
            for (kind, label) in [("gpu", "GPU 占用"), ("vram", "GPU 显存")] {
                state.catalog.push(Metric {
                    origin: "gpu", kind, label, index: i as i32, id: id.into(), name: name.into(),
                    initial: Choice { key: format!("{kind}:{id}"), ..Default::default() },
                });
            }
        }
        state.populate(false, false);
        state.populate(true, false);
        state.change(false, "group", "device-a", None);
        let rows = state.rows(false, false);
        assert!(rows.iter().find(|r| r.key == "device-a").unwrap().checked);
        assert!(!rows.iter().find(|r| r.key == "device-b").unwrap().checked);
        state.change(false, "move", "vram:device-a", None);
        assert_eq!(state.rows(false, false)[1].label, "GPU 显存 · RTX 5060");
        state.change(false, "move", "vram:device-a", None);
        state.change(true, "toggle", "vram:device-b", None);
        let rows = state.rows(true, false);
        assert_eq!(rows[0].label, "GPU 显存 · Radeon 610M");
        assert_eq!(rows.iter().filter(|row| row.key == "vram:device-b").count(), 1);
        state.change(true, "toggle", "vram:device-b", None);
        let rows = state.rows(true, false);
        assert_eq!(rows[3].label, "GPU · Radeon 610M");
        assert_eq!(rows[4].label, "GPU 占用");
        assert_eq!(rows[5].label, "GPU 显存");
        assert_eq!(rows[5].group, "device-b");
    }

    #[test]
    fn merge_network_directions() {
        let mut state = State::default();
        state.layouts.cards.items = vec![
            Choice { key: "tx".into(), ..Default::default() },
            Choice { key: "cpu".into(), ..Default::default() },
            Choice { key: "rx".into(), enabled: true, system: true, ..Default::default() },
        ];
        state.populate(false, false);
        let items = &state.layouts.cards.items;
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].key, "traffic");
        assert!(items[1].enabled && items[1].system);
    }

    #[test]
    fn hidden_groups_merge_into_system() {
        let mut state = State::default();
        let cards = &mut state.layouts.cards;
        cards.hidden = vec!["memory".into(), "storage".into(), "network".into(), "device-a".into()];
        for key in ["disk", "io", "traffic", "memory", "commit"] {
            cards.items.push(Choice { key: key.into(), enabled: true, system: key == "io", ..Default::default() });
        }
        state.populate(false, false);
        assert_eq!(state.layouts.cards.hidden, ["device-a"]);
        assert_eq!(state.layouts.cards.items.iter().map(|item| item.enabled).collect::<Vec<_>>(), [false, true, false, false, false]);
    }

    #[test]
    fn compact_gpu_temperature() {
        let metric = Metric {
            origin: "gpu", kind: "gpu_temp", label: "GPU 温度", index: 0,
            id: "device-a".into(), name: "RTX 5060".into(), initial: Choice::default(),
        };
        assert_eq!(metric.caption(true), "GPU温度");
        assert_eq!(metric.caption(false), "GPU 温度 · RTX 5060");
    }

    #[test]
    fn independent_drive_groups() {
        let mut state = State::default();
        for (index, id) in ["KIOXIA", "Lexar"].into_iter().enumerate() {
            state.catalog.push(Metric {
                origin: "drive", kind: "space", label: "空间占用", index: index as i32, id: id.into(), name: id.into(),
                initial: Choice { key: format!("space:{id}"), ..Default::default() },
            });
        }
        state.populate(false, false);
        state.populate(true, false);
        state.change(false, "group", "Lexar", None);
        state.change(false, "fold", "KIOXIA", None);
        let rows = state.rows(false, false);
        assert!(!rows.iter().any(|r| r.key == "space:KIOXIA"));
        let second = rows.iter().find(|r| r.key == "space:Lexar").unwrap();
        assert!(second.checked && second.index == 1 && second.label == "空间占用");
        assert!(rows.iter().any(|r| r.header && r.label == "磁盘 · Lexar" && r.checked));
        state.change(true, "toggle", "space:Lexar", None);
        let rows = state.rows(true, false);
        assert_eq!(rows[0].label, "磁盘占用");
        assert_eq!(rows[1].label, "磁盘 · KIOXIA");
    }

    #[test]
    fn yaml_preserves_device_and_group_settings() {
        let mut state = state();
        state.change(false, "group", "system", None);
        state.layouts.cards.items[2].key = r"volume:E:\".into();
        let yaml = serde_yaml::to_string(&state.layouts).unwrap();
        let saved: Layouts = ::config::Config::builder()
            .add_source(::config::File::from_str(&yaml, ::config::FileFormat::Yaml))
            .build().unwrap().try_deserialize().unwrap();
        assert_eq!(saved.cards.hidden, ["system"]);
        assert_eq!(saved.cards.items[2].key, r"volume:E:\");
        assert!(saved.cards.items[1].total && !saved.simple.items[1].total);
    }
}
