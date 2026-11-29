/* nice!nano (and clones) with the Adafruit nRF52 UF2 bootloader and the
 * S140 6.1.1 SoftDevice left in place at 0x1000..0x26000 (never enabled).
 *
 *   0x00000000 MBR
 *   0x00001000 S140 6.1.1 (unused, left in place)
 *   0x00026000 application            <- FLASH below
 *   0x000EC000 HIDCast key page (4 KiB, written by the host flasher)
 *   0x000ED000 free (Adafruit "user data")
 *   0x000F4000 UF2 bootloader + settings
 *
 * Same layout as Zephyr's dts/vendor/nordic/nrf52840_partition_uf2_sdv6.dtsi
 * (code partition 0x26000 len 0xC6000) used by ZMK's nice!nano board.
 * Must match hidcast_proto::board::NICENANO (checked by build.rs).
 *
 * RAM starts at +8: the MBR keeps its IRQ-forward address in the first word
 * of RAM. The SoftDevice is never enabled so none of its RAM is reserved.
 */
MEMORY
{
  FLASH : ORIGIN = 0x00026000, LENGTH = 0x000C6000
  RAM   : ORIGIN = 0x20000008, LENGTH = 0x0003FFF8
}
