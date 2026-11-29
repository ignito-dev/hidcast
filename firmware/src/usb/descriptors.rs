//! HID report descriptors (HID 1.11, HID Usage Tables 1.5).

/// Interface 0: boot-compatible keyboard. Input: modifiers, reserved,
/// 6 key usages (8 bytes, identical to the boot format). Output: 5 LED bits.
/// No report IDs (boot interfaces must not use them).
pub const KEYBOARD: &[u8] = &[
    0x05, 0x01, //       Usage Page (Generic Desktop)
    0x09, 0x06, //       Usage (Keyboard)
    0xA1, 0x01, //       Collection (Application)
    0x05, 0x07, //         Usage Page (Keyboard/Keypad)
    0x19, 0xE0, //         Usage Minimum (Left Control)
    0x29, 0xE7, //         Usage Maximum (Right GUI)
    0x15, 0x00, //         Logical Minimum (0)
    0x25, 0x01, //         Logical Maximum (1)
    0x75, 0x01, //         Report Size (1)
    0x95, 0x08, //         Report Count (8)
    0x81, 0x02, //         Input (Data, Var, Abs)          ; modifiers
    0x95, 0x01, //         Report Count (1)
    0x75, 0x08, //         Report Size (8)
    0x81, 0x01, //         Input (Const)                   ; reserved
    0x05, 0x08, //         Usage Page (LEDs)
    0x19, 0x01, //         Usage Minimum (Num Lock)
    0x29, 0x05, //         Usage Maximum (Kana)
    0x95, 0x05, //         Report Count (5)
    0x75, 0x01, //         Report Size (1)
    0x91, 0x02, //         Output (Data, Var, Abs)         ; LEDs
    0x95, 0x01, //         Report Count (1)
    0x75, 0x03, //         Report Size (3)
    0x91, 0x01, //         Output (Const)                  ; LED padding
    0x05, 0x07, //         Usage Page (Keyboard/Keypad)
    0x19, 0x00, //         Usage Minimum (0)
    0x2A, 0xFF, 0x00, //   Usage Maximum (255)
    0x15, 0x00, //         Logical Minimum (0)
    0x26, 0xFF, 0x00, //   Logical Maximum (255)
    0x95, 0x06, //         Report Count (6)
    0x75, 0x08, //         Report Size (8)
    0x81, 0x00, //         Input (Data, Array, Abs)        ; keys
    0xC0, //             End Collection
];

/// Interface 1, report protocol: 5 buttons, X/Y i16, wheel i8, AC Pan i8
/// (7 bytes). In boot protocol the host ignores this and expects the 3-byte
/// boot format instead (see `report::mouse_boot_bytes`).
pub const MOUSE: &[u8] = &[
    0x05, 0x01, //       Usage Page (Generic Desktop)
    0x09, 0x02, //       Usage (Mouse)
    0xA1, 0x01, //       Collection (Application)
    0x09, 0x01, //         Usage (Pointer)
    0xA1, 0x00, //         Collection (Physical)
    0x05, 0x09, //           Usage Page (Button)
    0x19, 0x01, //           Usage Minimum (1)
    0x29, 0x05, //           Usage Maximum (5)
    0x15, 0x00, //           Logical Minimum (0)
    0x25, 0x01, //           Logical Maximum (1)
    0x95, 0x05, //           Report Count (5)
    0x75, 0x01, //           Report Size (1)
    0x81, 0x02, //           Input (Data, Var, Abs)        ; buttons
    0x95, 0x01, //           Report Count (1)
    0x75, 0x03, //           Report Size (3)
    0x81, 0x01, //           Input (Const)                 ; padding
    0x05, 0x01, //           Usage Page (Generic Desktop)
    0x09, 0x30, //           Usage (X)
    0x09, 0x31, //           Usage (Y)
    0x16, 0x01, 0x80, //     Logical Minimum (-32767)
    0x26, 0xFF, 0x7F, //     Logical Maximum (32767)
    0x75, 0x10, //           Report Size (16)
    0x95, 0x02, //           Report Count (2)
    0x81, 0x06, //           Input (Data, Var, Rel)        ; X, Y
    0x09, 0x38, //           Usage (Wheel)
    0x15, 0x81, //           Logical Minimum (-127)
    0x25, 0x7F, //           Logical Maximum (127)
    0x75, 0x08, //           Report Size (8)
    0x95, 0x01, //           Report Count (1)
    0x81, 0x06, //           Input (Data, Var, Rel)        ; wheel
    0x05, 0x0C, //           Usage Page (Consumer)
    0x0A, 0x38, 0x02, //     Usage (AC Pan)
    0x15, 0x81, //           Logical Minimum (-127)
    0x25, 0x7F, //           Logical Maximum (127)
    0x75, 0x08, //           Report Size (8)
    0x95, 0x01, //           Report Count (1)
    0x81, 0x06, //           Input (Data, Var, Rel)        ; pan
    0xC0, //               End Collection
    0xC0, //             End Collection
];

/// Interface 2 (report protocol only): Consumer Control (report ID 1, one
/// 16-bit usage, 0 = none) and System Control (report ID 2, one 8-bit
/// Generic Desktop usage such as 0x81 Power Down, 0 = none).
pub const CONSUMER_SYSTEM: &[u8] = &[
    0x05, 0x0C, //       Usage Page (Consumer)
    0x09, 0x01, //       Usage (Consumer Control)
    0xA1, 0x01, //       Collection (Application)
    0x85, 0x01, //         Report ID (1)
    0x19, 0x01, //         Usage Minimum (1)
    0x2A, 0xFF, 0x03, //   Usage Maximum (0x3FF)
    0x15, 0x01, //         Logical Minimum (1)
    0x26, 0xFF, 0x03, //   Logical Maximum (0x3FF)
    0x75, 0x10, //         Report Size (16)
    0x95, 0x01, //         Report Count (1)
    0x81, 0x00, //         Input (Data, Array, Abs)
    0xC0, //             End Collection
    0x05, 0x01, //       Usage Page (Generic Desktop)
    0x09, 0x80, //       Usage (System Control)
    0xA1, 0x01, //       Collection (Application)
    0x85, 0x02, //         Report ID (2)
    0x19, 0x81, //         Usage Minimum (System Power Down)
    0x29, 0xB7, //         Usage Maximum (System Display LCD Autoscale)
    0x16, 0x81, 0x00, //   Logical Minimum (0x81)  ; value == usage, 0 = none
    0x26, 0xB7, 0x00, //   Logical Maximum (0xB7)
    0x75, 0x08, //         Report Size (8)
    0x95, 0x01, //         Report Count (1)
    0x81, 0x00, //         Input (Data, Array, Abs)
    0xC0, //             End Collection
];
