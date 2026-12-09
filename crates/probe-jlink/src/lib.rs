//! J-Link backend: runtime binding of the J-Link library (DESIGN §5.2).

mod ffi;
mod flash;
mod hss;
mod jlink;
mod rtt;

pub use jlink::{list_devices, DeviceEntry, JLink, JLinkOptions};
