use std::path::PathBuf;

/// Errors from the flashing / detection / management library.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("not a valid firmware image: {0}")]
    BadImage(String),

    #[error(
        "image range 0x{start:08x}..0x{end:08x} is outside the application area \
         0x{app_start:08x}..0x{app_end:08x} of board profile `{board}`"
    )]
    OutOfBounds { start: u32, end: u32, app_start: u32, app_end: u32, board: &'static str },

    #[error("image is empty (no loadable data)")]
    EmptyImage,

    #[error("overlapping data at 0x{0:08x}")]
    Overlap(u32),

    #[error("invalid UF2 file: {0}")]
    BadUf2(String),

    #[error("board profile `{0}` does not use this bootloader")]
    WrongBootloader(&'static str),

    #[error("USB error: {0}")]
    Usb(String),

    #[error("USB transfer failed during {op}: {source}")]
    Transfer {
        op: &'static str,
        #[source]
        source: nusb::transfer::TransferError,
    },

    #[error("no HIDCast receiver found on USB (looking for {vid:04x}:{pid:04x})")]
    NoDevice { vid: u16, pid: u16 },

    #[error("{0} HIDCast receivers are connected; pick one with --serial")]
    MultipleDevices(usize),

    #[error("device has no vendor (class 0xFF) management interface")]
    NoVendorInterface,

    /// The receiver stalled the request: release firmware refuses
    /// `ENTER_BOOTLOADER` over USB (use the authenticated BLE path).
    #[error("the receiver refused {0} (release firmware only accepts it over an authenticated Bluetooth session)")]
    Refused(&'static str),

    #[error("could not decode DeviceInfo from device: {0}")]
    BadDeviceInfo(String),

    #[error("serial port error: {0}")]
    Serial(#[from] serialport::Error),

    #[error("Nordic DFU: {0}")]
    Dfu(String),

    /// The DFU bootloader answered a request with an error code: it is
    /// still there, and it said no. `ext` is the detail that comes with the
    /// "extended error" code.
    #[error("Nordic DFU: {op:?} failed: {}", crate::dfu::result_text(*.code, *.ext))]
    DfuRejected { op: crate::dfu::OpCode, code: u8, ext: Option<u8> },

    /// The serial link to the DFU bootloader broke (port closed, read or
    /// write error), as it does when the bootloader resets.
    #[error("Nordic DFU: {0}")]
    DfuLink(String),

    #[error("timed out after {secs}s waiting for {what}")]
    Timeout { what: &'static str, secs: u64 },
}

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Error::Io { path: path.into(), source }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
