use std::{time::Duration, cell::RefCell};
use anyhow::Result;
use tokio::{io::AsyncReadExt, time::{timeout, sleep}};
use monix_core::protocol::{connect, Snapshot, PIPE, SIZE};
use slint::{ComponentHandle, Model, ModelRc};
use super::manager;
use crate::ui;

thread_local! {
    static CONNECTION: RefCell<Option<(u8, tokio::task::JoinHandle<()>)>> = const { RefCell::new(None) };
}

fn publish(app: &ui::AppWindow, data: Snapshot) {
    let runtime = app.global::<ui::RuntimeStore>();
    let editor = crate::view::display::visible_editor();
    let count = runtime.get_dimms().row_count();
    let temps = ModelRc::from((0..count).map(|i| data.dimms.get(i).copied().unwrap_or(-1) as i32).collect::<Vec<_>>().as_slice());
    for store in std::iter::once(runtime).chain(editor.as_ref().map(|e| e.global::<ui::RuntimeStore>())) {
        store.set_fps(if data.fps < 0 { "--".into() } else { data.fps.to_string().into() });
        store.set_cpu_temp(data.temp);
        store.set_cpu_power(data.power);
        store.set_dimm_temps(temps.clone());
    }
}

async fn receive(app: slint::Weak<ui::AppWindow>, mask: u8) -> Result<()> {
    let pid = tokio::task::spawn_blocking(manager::start).await??;
    let mut pipe = connect(PIPE, pid, mask).await?;
    loop {
        let mut bytes = [0; SIZE];
        timeout(Duration::from_secs(5), pipe.read_exact(&mut bytes)).await??;
        let data = Snapshot::decode(bytes, mask)?;
        app.upgrade_in_event_loop(move |app| {
            if CONNECTION.with_borrow(|c| c.as_ref().is_some_and(|v| v.0 == mask)) { publish(&app, data); }
        })?;
    }
}

pub(crate) fn subscribe(app: &ui::AppWindow, mask: u8) {
    CONNECTION.with_borrow_mut(|current| {
        if current.as_ref().is_some_and(|(m, task)| *m == mask && !task.is_finished()) { return; }
        if let Some((_, task)) = current.take() { task.abort(); }
        publish(app, Snapshot::default());
        if mask == 0 { return; }
        let weak = app.as_weak();
        let task = tokio::spawn(async move {
            for delay in [0, 1, 3] {
                if delay > 0 { sleep(Duration::from_secs(delay)).await; }
                if let Err(err) = receive(weak.clone(), mask).await {
                    tracing::warn!("采集服务不可用: {err:#}");
                    let _ = weak.upgrade_in_event_loop(move |app| {
                        if CONNECTION.with_borrow(|c| c.as_ref().is_some_and(|v| v.0 == mask)) { publish(&app, Snapshot::default()); }
                    });
                }
            }
        });
        *current = Some((mask, task));
    });
}
