mod manager;
mod client;
#[cfg(feature = "delta")]
pub(crate) use manager::manage_exe;

pub(crate) use client::subscribe;
pub(crate) use manager::{installed, manage, prepare};
pub(crate) use monix_core::protocol::{FPS, TEMP, POWER, DIMM};
