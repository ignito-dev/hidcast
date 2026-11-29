//! Reads the key page written by the host flasher (memory-mapped flash).
//! The firmware never writes it.

use embassy_sync::once_lock::OnceLock;
use hidcast_proto::keypage::{ENCODED_LEN, KeyPage, KeyPageError};

use crate::board::PROFILE;

static KEYS: OnceLock<Result<KeyPage, KeyPageError>> = OnceLock::new();

fn read_flash() -> Result<KeyPage, KeyPageError> {
    let base = PROFILE.key_page as *const u8;
    let mut buf = [0u8; ENCODED_LEN];
    for (i, b) in buf.iter_mut().enumerate() {
        // SAFETY: the key page is inside the 1 MiB internal flash, which is
        // always readable; build.rs guarantees it's outside our image.
        *b = unsafe { core::ptr::read_volatile(base.add(i)) };
    }
    KeyPage::decode(&buf)
}

/// Key page contents (read once at boot).
pub fn get() -> &'static Result<KeyPage, KeyPageError> {
    KEYS.get_or_init(read_flash)
}

pub fn dev_id() -> Option<u64> {
    get().as_ref().ok().map(|k| k.dev_id)
}

pub fn is_provisioned() -> bool {
    get().is_ok()
}
