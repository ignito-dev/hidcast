//! Per-OS capture backends.

use crate::{CaptureBackend, Result};

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;
#[cfg(target_os = "windows")]
mod windows_touchpad;

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod unsupported {
    use crate::{CaptureBackend, CaptureError, EventSink, Result};
    use std::sync::Arc;

    pub struct Unsupported;
    impl CaptureBackend for Unsupported {
        fn name(&self) -> &'static str {
            "unsupported"
        }
        fn start(&mut self, _: Arc<dyn EventSink>) -> Result<()> {
            Err(CaptureError::Unsupported(std::env::consts::OS.into()))
        }
        fn set_grab(&mut self, _: bool) -> Result<()> {
            Ok(())
        }
        fn stop(&mut self) {}
    }
}

pub fn default_backend() -> Box<dyn CaptureBackend> {
    #[cfg(target_os = "macos")]
    return Box::new(macos::MacBackend::new());
    #[cfg(target_os = "windows")]
    return Box::new(windows::WinBackend::new());
    #[cfg(target_os = "linux")]
    return Box::new(linux::EvdevBackend::new());
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    return Box::new(unsupported::Unsupported);
}

pub fn check_permissions() -> Result<()> {
    #[cfg(target_os = "macos")]
    return macos::check_permissions().into_result();
    #[cfg(target_os = "linux")]
    return linux::check_permissions();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    return Ok(());
}

pub fn secure_input_active() -> bool {
    #[cfg(target_os = "macos")]
    return macos::secure_input_active();
    #[cfg(not(target_os = "macos"))]
    return false;
}
