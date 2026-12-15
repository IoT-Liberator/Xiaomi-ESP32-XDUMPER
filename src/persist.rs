//! Boot counter and step marker kept in RTC slow memory across resets, so that a failure cannot
//! turn into a boot loop.
//!
//! RTC slow memory keeps its content across a software system reset (used on every failure path,
//! `fail_reset` in main.rs) and is lost at power-on (and at the watchdog's RTC reset). The state
//! is tied to our slot only: anything that changes between boots of one attempt (otadata, if a
//! write half succeeded) must not restart the count. A power cycle starts afresh.
//!
//! Policy (stage 0): boot 1 of an attempt does everything; boots 2 and 3 write nothing to flash
//! and only serve the dump, skipping the hash if that is where the last boot died; boot 4 gives
//! up and halts. Resets that keep RTC slow memory: `rom::soft_reset` and the watchdog armed with
//! `rom::wdt_arm_keep`.

const AT: usize = 0x5000_1FC0; // last 64 bytes of RTC slow memory, kept out of the linker's map
const MAGIC: u32 = 0x5844_5053;

/// Runtime steps, in order (`last_step` / `panic_step`).
pub const STEP_STAGE0: u32 = 1;
pub const STEP_HAL: u32 = 2;
pub const STEP_FLASH: u32 = 3;
pub const STEP_COPY: u32 = 4;
pub const STEP_HASH: u32 = 5;
pub const STEP_BLE: u32 = 6;
pub const STEP_SERVE: u32 = 7;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct State {
    magic: u32,
    key: u32,
    pub boots: u32,
    pub last_step: u32,
    pub panic_step: u32,
    check: u32,
}

fn check(s: &State) -> u32 {
    s.magic
        ^ s.key.rotate_left(3)
        ^ s.boots.rotate_left(11)
        ^ s.last_step.rotate_left(17)
        ^ s.panic_step.rotate_left(23)
        ^ 0xA55A_5AA5
}

fn read() -> State {
    unsafe { (AT as *const State).read_volatile() }
}

fn write(mut s: State) {
    s.check = check(&s);
    unsafe { (AT as *mut State).write_volatile(s) }
}

pub fn key(this: u32) -> u32 {
    this ^ 0x5844_5550
}

/// The state for this attempt (fresh if none, or if it belongs to another attempt), with this
/// boot counted. If the previous boot did not end through [`clear`], the step it was in is
/// recorded as `panic_step` (a panic, a fatal error or a hang caught by the watchdog).
pub fn begin(key: u32) -> State {
    let mut s = read();
    if s.magic != MAGIC || s.key != key || s.check != check(&s) {
        s = State {
            magic: MAGIC,
            key,
            boots: 0,
            last_step: 0,
            panic_step: 0,
            check: 0,
        };
    }
    if s.last_step != 0 {
        s.panic_step = s.last_step;
    }
    s.boots += 1;
    s.last_step = STEP_STAGE0;
    write(s);
    s
}

/// The state as stage 0 left it in this boot (None if stage 0 did not set it up).
pub fn current() -> Option<State> {
    let s = read();
    (s.magic == MAGIC && s.check == check(&s)).then_some(s)
}

/// Marks the step about to run.
pub fn step(n: u32) {
    if let Some(mut s) = current() {
        s.last_step = n;
        write(s);
    }
}

/// Forgets the attempt: the next boot of this image (a later OTA without a power cycle) starts at
/// boot 1. Called whenever control goes to Xiaomi.
pub fn clear() {
    unsafe { (AT as *mut u32).write_volatile(0) }
}
