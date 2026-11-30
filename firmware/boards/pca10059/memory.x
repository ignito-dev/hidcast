/* Nordic nRF52840 Dongle (PCA10059) with its stock Open USB bootloader
 * (MBR at 0x0, no SoftDevice is needed by us).
 *
 *   0x00000000 MBR
 *   0x00001000 application            <- FLASH below
 *   0x000DE000 HIDCast key page
 *   0x000E0000 Nordic bootloader, settings at 0xFE000
 *
 * Must match hidcast_proto::board::PCA10059 (checked by build.rs).
 * Not yet tested on hardware.
 */
MEMORY
{
  FLASH : ORIGIN = 0x00001000, LENGTH = 0x000DD000
  /* 0x20000008: the update window's mark (src/board.rs), kept out of RAM. */
  RAM   : ORIGIN = 0x20000010, LENGTH = 0x0003FFF0
}
