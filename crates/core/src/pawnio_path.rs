use windows::Win32::{System::Com::CoTaskMemFree, UI::Shell::{FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath}};

pub fn library_path() -> anyhow::Result<std::path::PathBuf> {
    let folder = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)? };
    let path = unsafe { folder.to_string() };
    unsafe { CoTaskMemFree(Some(folder.0.cast())) };
    Ok(std::path::PathBuf::from(path?).join(r"PawnIO\PawnIOLib.dll"))
}
