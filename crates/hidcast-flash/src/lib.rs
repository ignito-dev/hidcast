//! HIDCast flashing and USB management (host side).
//!
//! - [`detect`]: find UF2 bootloader drives, Nordic Open DFU serial ports and
//!   running HIDCast receivers (read-only).
//! - [`image`]: load ELF / raw binary firmware and validate it against a
//!   [`hidcast_proto::board::BoardProfile`].
//! - [`uf2`]: UF2 writer and reader.
//! - [`flash`]: the [`flash::Flasher`] trait with UF2 (drive copy) and Nordic
//!   Secure DFU implementations; provisioning appends the key page.
//! - [`dfu`]: Nordic Secure DFU serial protocol (port of `nrfdfu-rs`).
//! - [`mgmt`]: vendor control requests to a running receiver.

#![forbid(unsafe_code)]

pub mod detect;
pub mod dfu;
pub mod error;
pub mod flash;
pub mod image;
pub mod mgmt;
pub mod uf2;

pub use error::{Error, Result};
pub use flash::{Activation, Flasher, Mode, Progress};
pub use image::FlashImage;
