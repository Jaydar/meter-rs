#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(non_upper_case_globals)]

use anyhow::Result;

const PERSIST: bool = !cfg!(feature = "portable") || cfg!(feature = "installed");

mod base;
#[cfg(feature = "delta")]
mod install;
mod service;
mod ui;
mod view;
#[cfg(feature = "delta")]
use monix_core::delta;

macro_rules! resource {
    ($name:literal) => {{
        #[cfg(feature = "installed")]
        let bytes = std::fs::read(std::env::current_exe()?.with_file_name("resource").join("pawnio").join($name))?;
        #[cfg(not(feature = "installed"))]
        let bytes = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/resources/pawnio/", $name)).as_slice();
        bytes
    }};
}
pub(crate) use resource;

pub use base::{log, logic, task, tools, tray, win32};
use crate::{base::cli::{self, PageEnum}, view::ViewTrait};

/// 创建普通模式或单页调试窗口，统一运行一个 UI 事件循环。
fn run_app(args: cli::Args) -> Result<()> {
    win32::install_window_hook(args.page.is_none());
    if let Some(page) = args.page {
        let app = ui::use_view::<view::AppView>();
        base::config::load(&app.ui);
        match page {
            PageEnum::Display => {
                task::start_monitor(&app.ui);
                ui::use_view::<view::DisplayView>().show()?;
            }
            PageEnum::Mac => ui::use_view::<view::MacAddressView>().show()?,
            PageEnum::Route => ui::use_view::<view::RouteManagerView>().show()?,
            PageEnum::PortProxy => ui::use_view::<view::PortProxyView>().show()?,
            PageEnum::About => ui::use_view::<view::AboutView>().show()?,
        }
    } else {
        ui::use_view::<view::AppView>().show()?;
        #[cfg(feature = "installed")]
        if let Some(dir) = std::env::var_os("MONIX_HANDOFF") {
            let dir = std::path::PathBuf::from(dir);
            anyhow::ensure!(dir.file_name().is_some_and(|s| s.to_string_lossy().starts_with(".monix-switch-")));
            let ready = dir.join("ready");
            std::fs::File::create_new(&ready)?;
            std::thread::spawn(move || {
                use std::io::{Read, Seek, SeekFrom};
                let backup = dir.join("portable.exe");
                for _ in 0..600 {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    if !dir.join("commit").is_file() { continue; }
                    let mut magic = [0; 8];
                    let Ok(mut file) = std::fs::File::open(&backup) else { break };
                    if file.seek(SeekFrom::End(-8)).and_then(|_| file.read_exact(&mut magic)).is_err() || &magic != b"MNXDLT01" { break; }
                    drop(file);
                    if std::fs::remove_file(&backup).is_ok() {
                        let _ = std::fs::remove_file(ready);
                        let _ = std::fs::remove_file(dir.join("commit"));
                        let _ = std::fs::remove_dir(dir);
                        return;
                    }
                }
                tracing::warn!("未清理便携版备份：{}", backup.display());
            });
        }
    }
    slint::run_event_loop()?;
    Ok(())
}

fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.len() == 1 {
        match args[0].as_str() {
            #[cfg(feature = "delta")]
            "--verify-pack" => {
                let bytes = std::fs::read(std::env::current_exe()?)?;
                delta::restore(&bytes)?;
                return Ok(());
            }
            #[cfg(all(feature = "embedded", not(feature = "installed")))]
            "--service" => return monix_service::dispatch(Some(monix_service::Modules {
                amd: resource!("AMDFamily17.bin"),
                intel: resource!("IntelMSR.bin"),
                piix4: resource!("SmbusPIIX4.bin"),
                i801: resource!("SmbusI801.bin"),
            })),
            "--install-service" => return service::manage(true),
            "--remove-service" => return service::manage(false),
            _ => (),
        }
    }
    desktop()
}

#[tokio::main]
async fn desktop() -> Result<()> {
    log::init();
    let args = base::cli::parse(std::env::args().skip(1))?;

    let result = run_app(args);
    win32::uninstall_window_hook();
    result
}
