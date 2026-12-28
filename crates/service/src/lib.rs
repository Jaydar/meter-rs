mod fps;
mod pawnio;
#[allow(dead_code)]
mod register;
mod server;

pub use server::dispatch;

pub struct Modules {
    pub amd: &'static [u8],
    pub intel: &'static [u8],
    pub piix4: &'static [u8],
    pub i801: &'static [u8],
}

// SCM 的服务入口是系统回调，便携版在注册回调前提供内嵌模块。
static EMBEDDED: std::sync::OnceLock<Modules> = std::sync::OnceLock::new();
