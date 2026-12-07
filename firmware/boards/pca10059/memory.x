/* Nordic nRF52840 Dongle (PCA10059) and clones (tested: Holyiot-24031) with
 * Nordic's Open USB bootloader (MBR at 0x0; no SoftDevice is needed by us,
 * and one the board shipped with is overwritten).
 *
 *   0x00000000 MBR
 *   0x00001000 application            <- FLASH below
 *   0x00040000 HIDCast key page
 *   0x000E0000 Nordic bootloader, settings at 0xFE000
 *
 * Must match hidcast_proto::board::PCA10059 (checked by build.rs), which
 * says why the key page sits this low.
 */
MEMORY
{
  FLASH : ORIGIN = 0x00001000, LENGTH = 0x0003F000
  /* 0x20000008: the update window's mark (src/board.rs), kept out of RAM. */
  RAM   : ORIGIN = 0x20000010, LENGTH = 0x0003FFF0
}
