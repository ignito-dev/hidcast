/* Nordic nRF52840 Dongle (PCA10059) and compatible clones with Nordic's
 * Open USB bootloader (MBR at 0x0; no SoftDevice is used, and any factory
 * SoftDevice is overwritten).
 *
 *   0x00000000 MBR
 *   0x00001000 application            <- FLASH below
 *   0x00040000 HIDCast key page
 *   0x000E0000 Nordic bootloader, settings at 0xFE000
 *
 * Must match hidcast_proto::board::PCA10059 (checked by build.rs), which
 * explains the key page placement.
 *
 * RAM starts at +0x10: 0x20000000..0x20000008 is reserved for the MBR's
 * IRQ-forward address, and 0x20000008..0x20000010 holds the update window
 * mark (src/board.rs).
 */
MEMORY
{
  FLASH : ORIGIN = 0x00001000, LENGTH = 0x0003F000
  /* 0x20000008: the update window's mark (src/board.rs), kept out of RAM. */
  RAM   : ORIGIN = 0x20000010, LENGTH = 0x0003FFF0
}
