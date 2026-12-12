//! Panic / HardFault: with `panic-bootloader` (dev default) reboot straight
//! into the board's bootloader so a crashing image can be reflashed without
//! pressing the reset button or shorting RST; otherwise plain reset back into
//! the app.

use core::panic::PanicInfo;

use cortex_m_rt::{ExceptionFrame, exception};

use crate::board;

fn die() -> ! {
    crate::board::mark_panic();
    #[cfg(feature = "panic-bootloader")]
    {
        board::reset_to_bootloader()
    }
    #[cfg(not(feature = "panic-bootloader"))]
    {
        board::reset()
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    die()
}

#[exception]
unsafe fn HardFault(_ef: &ExceptionFrame) -> ! {
    die()
}
