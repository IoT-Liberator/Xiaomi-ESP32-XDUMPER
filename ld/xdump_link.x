/* Top-level linker script (replaces esp-hal's linkall.x). Same fragments, RAM-only layout:
   text and rwtext both in iram_seg, rodata and data both in dram_seg, rodata first so that the
   app descriptor is the first thing in the first DRAM segment (image offset 0x20). */
INCLUDE "esp_hal_config.x"
INCLUDE "xdump_memory.x"

REGION_ALIAS("ROTEXT", iram_seg);
REGION_ALIAS("RWTEXT", iram_seg);
REGION_ALIAS("RODATA", dram_seg);
REGION_ALIAS("RWDATA", dram_seg);
REGION_ALIAS("RTC_FAST_RWTEXT", rtc_fast_iram_seg);
REGION_ALIAS("RTC_FAST_RWDATA", rtc_fast_dram_seg);

INCLUDE exception.x
INCLUDE "fixups/rtc_fast_rwdata_dummy.x"

INCLUDE "rodata.x"
SECTIONS {
  INCLUDE "xdump_rwtext.x"
  INCLUDE "rwdata.x"
}
INCLUDE "text.x"
INCLUDE "rtc_fast.x"
INCLUDE "rtc_slow.x"
INCLUDE "stack.x"
INCLUDE "dram2.x"
INCLUDE "metadata.x"
INCLUDE "eh_frame.x"

INCLUDE "xdump_hal_defaults.x"

/* Stage 1 + stage 0 run first (src/stage0.rs), then xtensa-lx-rt's Reset. */
ENTRY(xdump_stage0)
EXTERN(Reset)
