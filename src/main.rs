#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(non_upper_case_globals)]

use anyhow::Result;
use std::process::Command;
use tracing::error;

mod base;
mod ui;
mod view;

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
    }
    slint::run_event_loop()?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--cpu-temp-reader") {
        let id = std::env::args().nth(2).ok_or_else(|| anyhow::anyhow!("missing reader id"))?.parse()?;
        return win32::pawnio::run_reader(id);
    }
    log::init();
    let args = base::cli::parse(std::env::args().skip(1))?;

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_app(args)));
    let _ = win32::fps::enable(false);
    win32::uninstall_window_hook();
    match result {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(err)) => error!("application failed: {:#}", err),
        Err(panic) => error!("application panicked: {:?}", panic),
    }
    if std::env::var("SLINT_BACKEND").ok().as_deref() == Some("winit-software") {
        return Ok(());
    }

    let exe = std::env::current_exe()?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(err) = Command::new(exe).args(args).env("SLINT_BACKEND", "winit-software").spawn() {
        error!("restart application failed: {}", err);
        return Err(err.into());
    }
    std::process::exit(0);
}
