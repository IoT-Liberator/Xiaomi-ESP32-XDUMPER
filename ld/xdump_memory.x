/* XDUMP-BLE runs entirely from internal RAM: nothing is mapped from flash (no IROM/DROM), so the
   image's own OTA slot can be erased and rewritten while it runs.

   Code (all executable internal RAM this image may use):
   - iram_low_seg 0x40078000..0x40080000: SRAM0 block 1, the APP CPU's flash-cache block. Free
     while the APP CPU and its cache stay off (as in ESP-IDF single-core builds). The bootloader's
     own loader code runs from here, so it cannot load our image here: staged (see below).
   - vectors at 0x40080000, then iram_seg 0x40080400..0x400B8000: the rest of SRAM0 plus the
     instruction-bus view of SRAM1. On the ESP32 that view is word-reversed: IRAM
     0x400A0000..0x400B7FFF is DRAM 0x3FFFFFFF..0x3FFE8000, above the ROM data (0x3FFE0000+,
     0x3FFE3F20+) and the ROM PRO/APP stacks (0x3FFE1320..0x3FFE7E30), which stay untouched.
     The bootloader cannot load SRAM1 (its own data lives there while it runs).
   - RTC fast instruction RAM 0x400C0000..0x400C1FFF: the Matter-only NVS token reader.
   Code the bootloader cannot load (iram_low_seg, iram_seg above 0x400A0000 and RTC fast RAM) is staged in free
   DRAM by tools/mkimage.py and copied into place by stage 1 (src/stage0.rs), which itself sits in
   `.xdump_boot` at the start of iram_seg and calls nothing.

   Data: SRAM2 after the ROM's 8 KB and the 64 KB the BT controller reserves (0x3FFB0000). */

MEMORY
{
  iram_low_seg ( RX )    : ORIGIN = 0x40078000, len = 32k
  vectors_seg ( RX )     : ORIGIN = 0x40080000, len = 1k
  iram_seg ( RX )        : ORIGIN = 0x40080400, len = 0x400B8000 - 0x40080400
  dram_seg ( RW )        : ORIGIN = 0x3FFC0000, len = 0x3FFE0000 - 0x3FFC0000

  /* Unused by this image (must exist for dram2.x): empty. */
  dram2_seg              : ORIGIN = 0x3FFE4400, len = 0

  rtc_fast_iram_seg(RWX) : ORIGIN = 0x400C0000, len = 8k
  rtc_fast_dram_seg(RW)  : ORIGIN = 0x3FF80000, len = 8k
  /* The last 64 bytes are src/persist.rs's boot counter. */
  rtc_slow_seg(RW)       : ORIGIN = 0x50000000, len = 0x1FC0
}
