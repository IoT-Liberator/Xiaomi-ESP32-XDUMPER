//! Mask-ROM routines and the RTC watchdog, usable before the Rust runtime exists (no statics).
//! Addresses are the ESP32 ROM's (rev0..rev3), the same ones the serial dumper used on the bench.

pub type RomPrintf = unsafe extern "C" fn(*const u8, ...) -> i32;
pub const ETS_PRINTF: usize = 0x4000_7d54;

/// ROM printf on UART0 (the bootloader's 115200 baud setup). C format string, NUL-terminated.
#[macro_export]
macro_rules! say {
    // A format string already built with concat! (used by xlog!), NUL included.
    (@raw $fmt:expr $(, $arg:expr)* $(,)?) => {{
        let printf: $crate::rom::RomPrintf =
            unsafe { core::mem::transmute::<usize, $crate::rom::RomPrintf>($crate::rom::ETS_PRINTF) };
        unsafe { printf($fmt.as_ptr() $(, $arg)*) };
    }};
    ($fmt:literal $(, $arg:expr)* $(,)?) => {{
        let printf: $crate::rom::RomPrintf =
            unsafe { core::mem::transmute::<usize, $crate::rom::RomPrintf>($crate::rom::ETS_PRINTF) };
        unsafe { printf(concat!($fmt, "\0").as_ptr() $(, $arg)*) };
    }};
}

/// ESP-IDF style log line on UART0: `I (ms) xdump: text`, colored like ESP-IDF (green I, yellow W,
/// red E). `ms` is the RTC timer since power-on, as in ESP-IDF's early log. ROM printf only.
#[macro_export]
macro_rules! xlog {
    (I, $fmt:literal $(, $arg:expr)* $(,)?) => { $crate::xlog!(@ "\x1b[0;32mI", $fmt $(, $arg)*) };
    (W, $fmt:literal $(, $arg:expr)* $(,)?) => { $crate::xlog!(@ "\x1b[0;33mW", $fmt $(, $arg)*) };
    (E, $fmt:literal $(, $arg:expr)* $(,)?) => { $crate::xlog!(@ "\x1b[0;31mE", $fmt $(, $arg)*) };
    (@ $pre:literal, $fmt:literal $(, $arg:expr)*) => {{
        let t = $crate::rom::millis();
        $crate::say!(@raw concat!($pre, " (%u) xdump: ", $fmt, "\x1b[0m\r\n\0"), t $(, $arg)*);
    }};
}

/// Start of a log line whose text is printed in pieces with `say!`; end it with `xlog_end!()`.
#[macro_export]
macro_rules! xlog_start {
    (E, $fmt:literal $(, $arg:expr)* $(,)?) => {{
        let t = $crate::rom::millis();
        $crate::say!(@raw concat!("\x1b[0;31mE (%u) xdump: ", $fmt, "\0"), t $(, $arg)*);
    }};
}

#[macro_export]
macro_rules! xlog_end {
    () => {
        $crate::say!("\x1b[0m\r\n")
    };
}

/// Milliseconds since power-on from the RTC timer (48-bit, RTC slow clock), at the nominal 150 kHz
/// of the RC clock (a few % off). Not the calibration in RTC_CNTL_STORE1: esp-hal rewrites it
/// mid-boot and the time then jumped back on the bench. In `.xdump_boot` (loaded by the bootloader, calls nothing) so stage 0
/// and the probe can log too; one copy for every log line.
#[unsafe(link_section = ".xdump_boot")]
#[inline(never)]
pub fn millis() -> u32 {
    const TIME_UPDATE: *mut u32 = (RTC_BASE + 0x0C) as *mut u32;
    const TIME0: *const u32 = (RTC_BASE + 0x10) as *const u32;
    const TIME1: *const u32 = (RTC_BASE + 0x14) as *const u32;
    unsafe {
        TIME_UPDATE.write_volatile(1 << 31);
        let mut n = 0u32;
        while TIME_UPDATE.read_volatile() & 1 << 30 == 0 && n < 10_000 {
            n += 1;
        }
        let lo = TIME0.read_volatile();
        let hi = TIME1.read_volatile() & 0xFFFF;
        let cal: u32 = 3_495_253; // 6.667 µs per tick, Q13.19
        // ticks >> 3 keeps 32 bits for ~63 h at 150 kHz; ms = ticks * cal / 2^19 / 1000.
        let t = lo >> 3 | hi << 29;
        let m = cal / 125; // cal * 8 / 1000
        ((t as u64 * m as u64) >> 19) as u32
    }
}

const RTC_BASE: usize = 0x3FF4_8000;
const WDTCONFIG0: *mut u32 = (RTC_BASE + 0x8C) as *mut u32;
const WDTCONFIG1: *mut u32 = (RTC_BASE + 0x90) as *mut u32; // stage 0 timeout, RTC slow clock ticks
const WDTFEED: *mut u32 = (RTC_BASE + 0xA0) as *mut u32;
const WDTWPROTECT: *mut u32 = (RTC_BASE + 0xA4) as *mut u32;
const WDT_KEY: u32 = 0x50D8_3AA1;
const WDT_EN: u32 = 1 << 31;
const WDT_STG0_RESET_SYS: u32 = 3 << 28; // stage 0 action: reset main system (RTC kept)
const WDT_STG0_RESET_RTC: u32 = 4 << 28; // stage 0 action: reset main system and RTC
const WDT_RESET_LENGTHS: u32 = (7 << 14) | (7 << 11);

/// ~20 s at the ~150 kHz RC slow clock.
pub const WDT_DEADMAN: u32 = 3_000_000;
/// ~1 s.
pub const WDT_SHORT: u32 = 150_000;

/// Arms the RTC watchdog: if not fed within `ticks`, it resets the whole chip including the RTC
/// domain (so no stale watchdog survives into the Xiaomi boot, unlike a software reset). Used
/// whenever the next boot may be Xiaomi's.
#[inline(always)]
pub fn wdt_arm(ticks: u32) {
    wdt_arm_action(ticks, WDT_STG0_RESET_RTC);
}

/// Arms the RTC watchdog with a system reset only: RTC slow memory (`persist`) keeps its content,
/// so the next boot of this image sees the hang. Only while the next boot is this image's.
#[inline(always)]
pub fn wdt_arm_keep(ticks: u32) {
    wdt_arm_action(ticks, WDT_STG0_RESET_SYS);
}

#[inline(always)]
fn wdt_arm_action(ticks: u32, action: u32) {
    unsafe {
        WDTWPROTECT.write_volatile(WDT_KEY);
        WDTCONFIG0.write_volatile(0);
        WDTCONFIG1.write_volatile(ticks);
        WDTCONFIG0.write_volatile(WDT_EN | action | WDT_RESET_LENGTHS);
        WDTFEED.write_volatile(1 << 31);
        WDTWPROTECT.write_volatile(0);
    }
}

#[inline(always)]
pub fn wdt_feed() {
    unsafe {
        WDTWPROTECT.write_volatile(WDT_KEY);
        WDTFEED.write_volatile(1 << 31);
        WDTWPROTECT.write_volatile(0);
    }
}

/// Prints a Rust string through ROM printf (byte by byte: it is not NUL-terminated).
pub fn put(s: &str) {
    for &b in s.as_bytes() {
        say!("%c", b as u32);
    }
}

/// Waits (bounded) until UART0 has sent everything in its TX FIFO, so a reset right after a print
/// does not cut it off (STATUS.TXFIFO_CNT, bits 16..23).
#[inline(always)]
pub fn uart_flush() {
    const UART0_STATUS: *const u32 = 0x3FF4_001C as *const u32;
    let mut n = 0u32;
    while unsafe { UART0_STATUS.read_volatile() } >> 16 & 0xFF != 0 && n < 2_000_000 {
        n += 1;
    }
    // The shift register still holds the last byte (~90 µs at 115200).
    let mut n = 0u32;
    while n < 50_000 {
        core::hint::spin_loop();
        n += 1;
    }
}

/// Stops the RTC watchdog.
#[inline(always)]
pub fn wdt_disarm() {
    unsafe {
        WDTWPROTECT.write_volatile(WDT_KEY);
        WDTCONFIG0.write_volatile(0);
        WDTWPROTECT.write_volatile(0);
    }
}

/// Stops for good: watchdog off, interrupts masked (the radio goes quiet). Only a power cycle or
/// a reset button brings the chip back.
pub fn halt() -> ! {
    uart_flush();
    wdt_disarm();
    unsafe { core::arch::asm!("rsil {0}, 15", out(reg) _) };
    loop {
        core::hint::spin_loop();
    }
}

/// Software system reset (RTC_CNTL_SW_SYS_RST): unlike the watchdog's RTC reset, RTC slow memory
/// keeps its content, so `persist` sees the failure on the next boot.
pub fn soft_reset() -> ! {
    uart_flush();
    wdt_disarm();
    unsafe {
        (RTC_BASE as *mut u32).write_volatile((RTC_BASE as *const u32).read_volatile() | 1 << 31)
    };
    loop {
        core::hint::spin_loop();
    }
}

/// Full chip reset through the RTC watchdog. Once otadata selects Xiaomi, this boots Xiaomi.
pub fn reboot() -> ! {
    uart_flush();
    wdt_arm(WDT_SHORT);
    loop {
        core::hint::spin_loop();
    }
}
