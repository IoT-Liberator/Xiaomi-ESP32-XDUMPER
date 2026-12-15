/* Replaces the bootloader crate's rwtext.x: stage 0/1 first in iram_seg (loaded by the
   bootloader), esp-hal's RAM code in iram_low_seg (staged), radio blob RAM code in iram_seg. */
INCLUDE "trap.x"

.xdump_boot : ALIGN(4)
{
  KEEP(*(.xdump_boot.literal .xdump_boot .xdump_boot.literal.* .xdump_boot.*))
  . = ALIGN(4);
} > iram_seg

.rwtext.checked : ALIGN(4)
{
  *(.rwtext.checked.*)
  *:esp_rom_spiflash.*(.literal .text .literal.* .text.*)
  . = ALIGN(4);
} > iram_low_seg

.rwtext : ALIGN(4)
{
  . = ALIGN (4);
  *(.rwtext.literal .rwtext .rwtext.literal.* .rwtext.*)
  INCLUDE "esp_hal_rwtext.x"
  /* Our stage 0 and SHA-256: run only after stage 1 copied this block into place,
     and moved here to leave room in iram_seg (it overflowed with the notify path, 2026-12-08). */
  *(.literal.*10ble_dumper6stage011stage0_main* .text.*10ble_dumper6stage011stage0_main*)
  /* The PHY blob's RAM code fits here too, which leaves room in iram_seg. */
  *libphy.a:(.phyiram .phyiram.* .iram1 .iram1.*)
  . = ALIGN(4);
} > iram_low_seg

.rwtext.wifi :
{
  . = ALIGN(4);
  INCLUDE "esp_hal_rwtext_radio.x"
  . = ALIGN(4);
  _rwtext_end = .;
  _rwtext_len = ABSOLUTE(. - ORIGIN(RWTEXT));
} > iram_seg
