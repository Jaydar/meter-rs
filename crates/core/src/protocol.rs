use std::{os::windows::{io::{AsRawHandle, IntoRawHandle}, fs::OpenOptionsExt}, time::Duration};
use tokio::{io::{AsyncWriteExt}, net::windows::named_pipe::NamedPipeClient, time::{timeout, sleep}};
use windows_sys::Win32::{Storage::FileSystem::{FILE_FLAG_OVERLAPPED, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT}, System::Pipes::GetNamedPipeServerProcessId};
use windows_sys::{core::w, Win32::{Foundation::LocalFree, Security::Authorization::*}};
use anyhow::{Result, ensure};

pub const NAME: *const u16 = w!("monix service");
pub const PIPE: &str = r"\\.\pipe\MonixMonitor.v1";
const PIPE_ACCESS: u32 = 0x120083;
pub const VERSION: u8 = 1;
pub const FPS: u8 = 1;
pub const TEMP: u8 = 2;
pub const POWER: u8 = 4;
pub const DIMM: u8 = 8;
pub const ALL: u8 = FPS | TEMP | POWER | DIMM;

pub const SIZE: usize = 24;


pub struct Descriptor(*mut std::ffi::c_void);

impl Descriptor {
    pub fn as_ptr(&self) -> *mut std::ffi::c_void {
        self.0
    }

    pub fn new(sddl: *const u16) -> Result<Self> {
        let mut ptr = std::ptr::null_mut();
        unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, SDDL_REVISION_1, &mut ptr, std::ptr::null_mut()) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        Ok(Self(ptr))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0); }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub fps: i32,
    pub temp: i32,
    pub power: f32,
    pub dimms: [i8; 8],
}

impl Default for Snapshot {
    fn default() -> Self {
        Self { fps: -1, temp: -1, power: -1.0, dimms: [-1; 8] }
    }
}

impl Snapshot {
    pub fn encode(&self, mask: u8) -> [u8; SIZE] {
        let mut bytes = [0; SIZE];
        bytes[..2].copy_from_slice(&[VERSION, mask]);
        bytes[4..8].copy_from_slice(&self.fps.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.temp.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.power.to_le_bytes());
        bytes[16..].copy_from_slice(&self.dimms.map(|v| v as u8));
        bytes
    }

    pub fn decode(bytes: [u8; SIZE], mask: u8) -> Result<Self> {
        ensure!(bytes[..4] == [VERSION, mask, 0, 0], "采集服务协议不匹配");
        Ok(Self {
            fps: i32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            temp: i32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            power: f32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            dimms: bytes[16..].try_into().map(|v: [u8; 8]| v.map(|n| n as i8)).unwrap(),
        })
    }
}

pub async fn connect(pipe_name: &str, pid: u32, mask: u8) -> Result<NamedPipeClient> {
    let mut pipe = timeout(Duration::from_secs(2), async {
        loop {
            let file = std::fs::OpenOptions::new().access_mode(PIPE_ACCESS)
                .custom_flags(FILE_FLAG_OVERLAPPED).security_qos_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION)
                .open(format!("{pipe_name}.{pid}"));
            match file {
                Ok(file) => break unsafe { NamedPipeClient::from_raw_handle(file.into_raw_handle()) },
                Err(err) if matches!(err.raw_os_error(), Some(2 | 231)) => sleep(Duration::from_millis(50)).await,
                Err(err) => break Err(err),
            }
        }
    }).await??;
    let mut server = 0;
    ensure!(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server) } != 0 && server == pid, "服务进程不匹配");
    pipe.write_all(&[VERSION, mask]).await?;
    Ok(pipe)
}

#[test]
fn wire_format() {
    let data = Snapshot { fps: 0, temp: 47, power: 13.5, dimms: [33, 41, -1, -1, -1, -1, -1, -1] };
    assert_eq!(Snapshot::decode(data.encode(ALL), ALL).unwrap(), data);
    assert!(Snapshot::decode(data.encode(ALL), FPS).is_err());
    assert!(Snapshot::decode([0; SIZE], FPS).is_err());
}
