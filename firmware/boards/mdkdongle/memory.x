/* makerdiary nRF52840 MDK USB Dongle with makerdiary's UF2 Bootloader 0.7.1
 * "nosd" (factory since July 2023; MBR at 0x0, no SoftDevice).
 *
 *   0x00000000 MBR
 *   0x00001000 application            <- FLASH below
 *   0x000AC000 HIDCast key page (4 KiB, written by the host flasher)
 *   0x000AD000 unused by HIDCast (the key page stays below every Adafruit
 *              bootloader's UF2 write limit: 0xAD000 in 0.6.0, 0xEA000 in 0.7.x)
 *   0x000F4000 UF2 bootloader, config 0xFD800, MBR params 0xFE000,
 *              settings 0xFF000
 *
 * Must match hidcast_proto::board::MDK_DONGLE (checked by build.rs).
 *
 * RAM starts at +8: the MBR keeps its IRQ-forward address in the first word
 * of RAM.
 */
MEMORY
{
  FLASH : ORIGIN = 0x00001000, LENGTH = 0x000AB000
  /* 0x20000008: the update window's mark (src/board.rs), kept out of RAM. */
  RAM   : ORIGIN = 0x20000010, LENGTH = 0x0003FFF0
}
