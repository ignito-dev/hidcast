//! Interface 3: vendor class (0xFF) management interface, control-only.
//! Windows binds WinUSB through the MS OS 2.0 descriptors registered in
//! `usb::start`; macOS/Linux need no driver.
//!
//! Requests are `bmRequestType = Vendor | Interface`, `wIndex` = this
//! interface's number; codes in `hidcast_proto::usb::request`.

use embassy_usb::control::{InResponse, OutResponse, Recipient, Request, RequestType};
use embassy_usb::Handler;
use hidcast_proto::usb::{DeviceInfo, Flavor, LinkState, request};

use crate::board::PROFILE;
use crate::{keypage, led};

/// Identify blink length.
const IDENTIFY_MS: u32 = 2000;

pub struct VendorHandler {
    iface: u16,
}

impl VendorHandler {
    pub const fn new(iface: u8) -> Self {
        Self { iface: iface as u16 }
    }

    fn is_ours(&self, req: &Request) -> bool {
        req.request_type == RequestType::Vendor
            && req.recipient == Recipient::Interface
            && (req.index & 0xFF) == self.iface
    }
}

const fn parse_u8(s: &str) -> u8 {
    let b = s.as_bytes();
    let mut i = 0;
    let mut v: u32 = 0;
    while i < b.len() {
        v = v * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    assert!(v <= 255);
    v as u8
}

pub const FW_VERSION: (u8, u8, u8) = (
    parse_u8(env!("CARGO_PKG_VERSION_MAJOR")),
    parse_u8(env!("CARGO_PKG_VERSION_MINOR")),
    parse_u8(env!("CARGO_PKG_VERSION_PATCH")),
);

pub fn device_info() -> DeviceInfo {
    let mut board = heapless::String::new();
    let _ = board.push_str(PROFILE.name);
    DeviceInfo {
        proto: hidcast_proto::PROTO_VERSION,
        fw_version: FW_VERSION,
        board,
        dev_id: keypage::dev_id(),
        last_reset: crate::board::reset_info(),
        flavor: Some(FLAVOR),
        target_os: Some(super::os::target_os()),
        lf_clock: Some(crate::clock::chosen()),
        lf_crystal_ppm: crate::clock::crystal_ppm(),
    }
}

/// The Bluetooth link for `GET_LINK`: what the light shows.
fn link_state() -> LinkState {
    match led::link() {
        led::Link::Idle => LinkState::Idle,
        led::Link::Advertising => LinkState::Advertising,
        led::Link::Connected => LinkState::Connected,
        led::Link::SessionActive => LinkState::SessionActive,
    }
}

/// Dev = any of the conveniences that weaken security (test typing over
/// USB, bootloader over USB, panic → bootloader); see firmware/build.sh.
pub const FLAVOR: Flavor =
    if cfg!(any(feature = "bootloader-anytime", feature = "test-mode", feature = "panic-bootloader")) {
        Flavor::Dev
    } else {
        Flavor::Release
    };

/// Lets the host tell dev from release images before flashing them
/// (`hidcast_proto::usb::FLAVOR_MARKER` + name + NUL).
#[used]
static FLAVOR_MARK: &[u8] = match FLAVOR {
    Flavor::Dev => b"HIDCAST-FLAVOR:dev\0",
    Flavor::Release => b"HIDCAST-FLAVOR:release\0",
};

impl Handler for VendorHandler {
    fn control_out(&mut self, req: Request, _data: &[u8]) -> Option<OutResponse> {
        if !self.is_ours(&req) {
            return None;
        }
        Some(match req.request {
            // Dev builds only. In release builds whoever is on USB (normally
            // the target PC) must not reach the bootloader: UF2 bootloaders
            // expose the key page in CURRENT.UF2. Release firmware enters the
            // bootloader over software only via the sealed
            // HostMsg::EnterBootloader (see ble.rs).
            #[cfg(feature = "bootloader-anytime")]
            request::ENTER_BOOTLOADER if super::configured() => {
                // Reset from a task after the status stage has gone out.
                super::BOOTLOADER_REQUEST.signal(());
                OutResponse::Accepted
            }
            request::IDENTIFY => {
                led::identify(IDENTIFY_MS);
                OutResponse::Accepted
            }
            #[cfg(feature = "test-mode")]
            request::TEST_TYPE if req.value <= 1 => {
                crate::test_mode::request(req.value);
                OutResponse::Accepted
            }
            _ => OutResponse::Rejected,
        })
    }

    fn control_in<'a>(&'a mut self, req: Request, buf: &'a mut [u8]) -> Option<InResponse<'a>> {
        if !self.is_ours(&req) {
            return None;
        }
        Some(match req.request {
            request::GET_INFO => match postcard::to_slice(&device_info(), buf) {
                Ok(s) => InResponse::Accepted(s),
                Err(_) => InResponse::Rejected,
            },
            // Release builds too: it says no more than the light does. The
            // app asks a receiver plugged into its own computer, to see a
            // phone connect while it shows the pairing QR code.
            request::GET_LINK if !buf.is_empty() => {
                buf[0] = link_state() as u8;
                InResponse::Accepted(&buf[..1])
            }
            // Dev builds: the raw enumeration fingerprint, for tuning the
            // OS classifier (it reveals nothing the target PC doesn't know).
            #[cfg(feature = "test-mode")]
            request::GET_OS_FINGERPRINT => match postcard::to_slice(&super::os::fingerprint(), buf) {
                Ok(s) => InResponse::Accepted(s),
                Err(_) => InResponse::Rejected,
            },
            // Dev builds: one reading of the HFCLK and LFCLK counters, for
            // measuring the board's clocks (see clockcheck.rs).
            #[cfg(feature = "test-mode")]
            request::GET_CLOCK_SAMPLE => match postcard::to_slice(&crate::clockcheck::sample(), buf) {
                Ok(s) => InResponse::Accepted(s),
                Err(_) => InResponse::Rejected,
            },
            _ => InResponse::Rejected,
        })
    }
}
