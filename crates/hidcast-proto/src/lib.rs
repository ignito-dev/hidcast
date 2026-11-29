//! Shared protocol between the HIDCast host app and the receiver firmware.
//!
//! `no_std`, allocation-free. Everything that crosses the radio or USB, or is
//! written to the dongle's flash, is defined here so both sides agree.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

pub mod adv;
pub mod board;
pub mod crc;
pub mod crypto;
pub mod frame;
pub mod hid;
pub mod keypage;
pub mod msg;
pub mod os_detect;
pub mod session;
pub mod usb;

/// Bump on any incompatible change to wire formats.
pub const PROTO_VERSION: u8 = 1;
