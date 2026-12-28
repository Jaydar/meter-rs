use std::{cell::OnceCell, env, fs, path::{Path, PathBuf}, process::Command, thread, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use slint::ComponentHandle;
use windows::{core::{HSTRING, w}, Win32::{Foundation::*, System::Registry::*}};

use crate::{base::config, delta, resource, service, tray, ui, view, win32};

thread_local! {
    static WINDOW: OnceCell<ui::InstallWindow> = const { OnceCell::new() };
}

pub fn busy() -> bool {
    WINDOW.with(|cell| cell.get().is_some_and(|window| window.get_busy()))
}

pub fn available() -> bool {
    use std::io::{Read, Seek, SeekFrom};
    static PACKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PACKED.get_or_init(|| {
        if crate::PERSIST { return false; }
        let Ok(mut file) = env::current_exe().and_then(fs::File::open) else { return false };
        let mut magic = [0; 8];
        file.seek(SeekFrom::End(-8)).and_then(|_| file.read_exact(&mut magic)).is_ok() && &magic == delta::MAGIC
    })
}

pub fn show() {
    WINDOW.with(|cell| {
        let window = cell.get_or_init(|| {
            let window = ui::InstallWindow::new().expect("create InstallWindow failed");
            if let Ok(path) = env::current_exe() {
                window.set_directory(path.parent().unwrap().to_string_lossy().as_ref().into());
            }
            window.window().on_close_requested(|| {
                if busy() { slint::CloseRequestResponse::KeepWindowShown } else { slint::CloseRequestResponse::HideWindow }
            });
            let weak = window.as_weak();
            window.on_cancel(move || { let _ = weak.unwrap().hide(); });
            let weak = window.as_weak();
            window.on_install(move || {
                let window = weak.unwrap();
                let app = &ui::use_view::<view::AppView>().ui;
                let runtime = app.global::<ui::RuntimeStore>();
                if runtime.get_cpu_sensor_pending() {
                    window.set_message("请等待服务操作完成".into());
                    return;
                }
                let settings = match config::snapshot(app) {
                    Ok(value) => value,
                    Err(err) => { window.set_message(err.to_string().into()); return; }
                };
                let dir = PathBuf::from(window.get_directory().trim());
                window.set_message("正在校验安装包并切换应用…".into());
                window.set_busy(true);
                runtime.set_cpu_sensor_pending(true);
                service::subscribe(app, 0);
                let weak = window.as_weak();
                thread::spawn(move || {
                    let result = install(&dir, settings);
                    let _ = weak.upgrade_in_event_loop(move |window| {
                        let Err(err) = result else {
                            let _ = slint::quit_event_loop();
                            return;
                        };
                        let app = &ui::use_view::<view::AppView>().ui;
                        app.global::<ui::RuntimeStore>().set_cpu_sensor_pending(false);
                        view::display::apply(app, None);
                        tray::sync_tray();
                        window.set_busy(false);
                        let cancelled = err.downcast_ref::<windows::core::Error>().is_some_and(|e| e.code() == ERROR_CANCELLED.to_hresult());
                        window.set_message(if cancelled { "".into() } else { format!("安装失败：{err:#}").into() });
                    });
                });
            });
            window
        });
        ui::set_theme(window, ui::use_view::<view::AppView>().ui.global::<ui::ConfigStore>().get_theme_mode());
        if let Err(err) = window.show() { tracing::error!("{err}"); return; }
        win32::center_window(window);
    });
}

const RUN: windows::core::PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

fn startup(source: &Path) -> Result<Option<String>> {
    let mut buf = vec![0u16; 32768];
    let mut len = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN, w!("Monix"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
    };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) { return Ok(None); }
    status.ok()?;
    let value = String::from_utf16(&buf[..len as usize / 2])?.trim_end_matches('\0').to_owned();
    ensure!(value.trim_matches('"').eq_ignore_ascii_case(&source.to_string_lossy()), "开机自启项属于其他程序");
    Ok(Some(value))
}

fn write_startup(value: &str) -> Result<()> {
    let data = HSTRING::from(value);
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN, w!("Monix"), REG_SZ.0, Some(data.as_ptr().cast()), (data.len() as u32 + 1) * 2).ok()?; }
    Ok(())
}

const FILES: [&str; 4] = ["resource", "monix-service.exe", "monix.yml", "monix-rs.exe"];

fn stage(dir: &Path, source: &Path, settings: String, [app, service]: [Vec<u8>; 2]) -> Result<tempfile::TempDir> {
    ensure!(dir.is_absolute(), "请输入完整安装路径");
    fs::create_dir_all(dir).context("无法创建安装目录")?;
    for name in FILES.into_iter().chain(["meter-rs.yml", "monix.log"]) {
        let path = dir.join(name);
        if path.symlink_metadata().is_ok() {
            ensure!(name == "monix-rs.exe" && path.canonicalize()? == source.canonicalize()?, "已有 {name}，请换一个目录");
        }
    }
    let stage = tempfile::Builder::new().prefix(".monix-stage-").tempdir_in(dir)?;
    fs::write(stage.path().join("monix-rs.exe"), app)?;
    fs::write(stage.path().join("monix-service.exe"), service)?;
    fs::write(stage.path().join("monix.yml"), settings)?;
    let modules = stage.path().join("resource/pawnio");
    fs::create_dir_all(&modules)?;
    for (name, bytes) in [
        ("PawnIO_setup.exe", resource!("PawnIO_setup.exe")),
        ("IntelMSR.bin", resource!("IntelMSR.bin")),
        ("AMDFamily17.bin", resource!("AMDFamily17.bin")),
        ("SmbusPIIX4.bin", resource!("SmbusPIIX4.bin")),
        ("SmbusI801.bin", resource!("SmbusI801.bin")),
        ("COPYING", resource!("COPYING")),
    ] {
        fs::write(modules.join(name), bytes)?;
    }
    Ok(stage)
}

fn install(dir: &Path, settings: String) -> Result<()> {
    let source = env::current_exe()?;
    let registered = service::installed().context("无法确认同名服务的归属")?;
    let startup = startup(&source)?;
    let binaries = delta::restore(&fs::read(&source)?).context("安装包损坏")?;
    let stage = stage(dir, &source, settings, binaries)?;
    switch_app(dir, &source, stage, registered, startup)
}

fn switch_app(dir: &Path, source: &Path, stage: tempfile::TempDir, registered: bool, startup: Option<String>) -> Result<()> {
    let switch = tempfile::Builder::new().prefix(".monix-switch-").tempdir_in(source.parent().unwrap())?;
    let backup = switch.path().join("portable.exe");
    let exe = dir.join("monix-rs.exe");
    if registered { service::manage(false)?; }
    // 运行中的映像可以改名，不能覆盖。备份不能交给 TempDir 自动删除。
    let switch = switch.keep();
    let mut moved = 0;
    let mut renamed = false;
    let mut migrated = false;
    let mut child = None;
    let result = (|| -> Result<()> {
        if startup.is_some() {
            unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("Monix")).ok()?; }
        }
        move_new(source, &backup).context("无法重命名便携程序")?;
        renamed = true;
        for name in FILES {
            move_new(&stage.path().join(name), &dir.join(name))?;
            moved += 1;
        }
        if startup.is_some() {
            write_startup(&format!("\"{}\"", exe.display()))?;
        }
        if registered {
            service::manage_exe(&exe, true)?;
            migrated = true;
        }
        child = Some(Command::new(&exe).current_dir(dir).env("MONIX_HANDOFF", &switch).spawn()?);
        for _ in 0..300 {
            ensure!(child.as_mut().unwrap().try_wait()?.is_none(), "安装版启动失败");
            if switch.join("ready").is_file() {
                fs::File::create_new(switch.join("commit"))?;
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        bail!("等待安装版启动超时")
    })();
    if let Err(err) = result {
        if let Some(mut child) = child {
            let _ = child.kill();
            child.wait()?;
        }
        if migrated { service::manage_exe(&exe, false).context("无法撤销新服务")?; }
        let restore_startup = startup.as_deref().map(write_startup).transpose();
        for name in FILES[..moved].iter().rev() {
            move_new(&dir.join(name), &stage.path().join(name))?;
        }
        if renamed { move_new(&backup, source).with_context(|| format!("便携版保留在 {}", backup.display()))?; }
        let _ = fs::remove_file(switch.join("ready"));
        let _ = fs::remove_dir(switch);
        if registered { service::manage(true).context("请重新安装原采集服务")?; }
        restore_startup.context("无法恢复自启项")?;
        return Err(err);
    }
    Ok(())
}

fn move_new(from: &Path, to: &Path) -> Result<()> {
    use windows::Win32::Storage::FileSystem::MoveFileW;
    unsafe { MoveFileW(&HSTRING::from(from.as_os_str()), &HSTRING::from(to.as_os_str())) }
        .with_context(|| format!("无法移动到 {}", to.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protect_existing_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("测试 安装");
        fs::create_dir(&dir)?;
        for name in FILES.into_iter().chain(["meter-rs.yml", "monix.log"]) {
            let path = dir.join(name);
            fs::write(&path, "original")?;
            assert!(stage(&dir, &root.path().join("portable.exe"), String::new(), Default::default()).is_err());
            assert_eq!(fs::read_to_string(&path)?, "original");
            fs::remove_file(path)?;
        }
        Ok(())
    }

    #[test]
    fn running_image_can_be_replaced() -> Result<()> {
        if let Some(root) = env::var_os("MONIX_TEST_IMAGE") {
            let source = env::current_exe()?;
            let dir = source.parent().unwrap();
            assert_eq!(dir, Path::new(&root));
            assert_eq!(source.file_name().unwrap(), "monix-rs.exe");
            let backup = dir.join("portable.exe");
            move_new(&source, &backup)?;
            use std::io::Write;
            fs::File::create_new(&source)?.write_all(b"installed")?;
            assert!(move_new(&backup, &source).is_err());
            assert_eq!(fs::read_to_string(&source)?, "installed");
            fs::remove_file(&source)?;
            move_new(&backup, &source)?;
            return Ok(());
        }
        let root = tempfile::tempdir()?;
        let exe = root.path().join("monix-rs.exe");
        fs::copy(env::current_exe()?, &exe)?;
        let status = Command::new(exe).env("MONIX_TEST_IMAGE", root.path())
            .args(["--exact", "install::tests::running_image_can_be_replaced"]).status()?;
        assert!(status.success());
        Ok(())
    }

    #[test]
    fn rollback_in_place() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let source = dir.join("monix-rs.exe");
        fs::write(&source, "portable")?;
        let staged = stage(dir, &source, "theme_mode: dark".into(), [b"invalid exe".to_vec(), b"service".to_vec()])?;
        assert_eq!(fs::read_dir(staged.path().join("resource/pawnio"))?.count(), 6);
        assert_eq!(fs::read_to_string(staged.path().join("monix.yml"))?, "theme_mode: dark");
        assert!(switch_app(dir, &source, staged, false, None).is_err());
        assert_eq!(fs::read_to_string(source)?, "portable");
        assert_eq!(fs::read_dir(dir)?.count(), 1);
        Ok(())
    }
}
