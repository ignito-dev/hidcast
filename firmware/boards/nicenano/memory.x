/* nice!nano (and clones) with the Adafruit nRF52 UF2 bootloader and the
 * S140 6.1.1 SoftDevice left in place at 0x1000..0x26000 (never enabled).
 *
 *   0x00000000 MBR
 *   0x00001000 S140 6.1.1 (unused, left in place)
 *   0x00026000 application            <- FLASH below
 *   0x000AC000 HIDCast key page (4 KiB, written by the host flasher)
 *   0x000AD000 reserved by the bootloader (UF2 writes refused above
 *              USER_FLASH_END = 0xAD000 in Adafruit bootloader 0.6.0)
 *   0x000F4000 UF2 bootloader + settings
 *
 * App start matches Zephyr's nrf52840_partition_uf2_sdv6.dtsi (ZMK nice!nano).
 * App end is limited by the bootloader's UF2 write window (verified in source
 * and on hardware: blocks at 0xEC000 were rejected).
 * Must match hidcast_proto::board::NICENANO (checked by build.rs).
 *
 * RAM starts at +8: the MBR keeps its IRQ-forward address in the first word
 * of RAM. The SoftDevice is never enabled so none of its RAM is reserved.
 */
MEMORY
{
  FLASH : ORIGIN = 0x00026000, LENGTH = 0x00086000
  /* 0x20000008: the update window's mark (src/board.rs), kept out of RAM. */
  RAM   : ORIGIN = 0x20000010, LENGTH = 0x0003FFF0
}
