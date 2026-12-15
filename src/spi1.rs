//! Our own SPI1 flash driver at register level: wait-idle, RDSR, WREN, sector erase, page program.
//!
//! Follows ESP-IDF's RAM replacements of the ESP32 ROM routines (`spi_flash_rom_patch.c`): on
//! ESP32, ESP-IDF never uses the ROM's wait-idle or unlock, and the ROM's erase/write call the
//! ROM's wait-idle. Differences: every loop is bounded (a stuck flash returns TIMEOUT instead of
//! hanging), and the status register is only read, never written.
//!
//! Reads stay with the ROM's SPIRead (proven on the hardware). Everything is in `.xdump_boot`,
//! so it can run before stage 1, and calls nothing (tools/mkimage.py checks it).

const SPI1: usize = 0x3FF4_2000;
const SPI0: usize = 0x3FF4_3000;
const CMD: usize = 0x00;
const ADDR: usize = 0x04;
const RD_STATUS: usize = 0x10;
const USER: usize = 0x1C;
const USER1: usize = 0x20;
const W0: usize = 0x80;
const USR_DUMMY: u32 = 1 << 29;
const EXT2: usize = 0xF8; // bits 2:0: controller state machine, 0 = idle

const CMD_WREN: u32 = 1 << 30;
const CMD_RDSR: u32 = 1 << 27;
const CMD_PP: u32 = 1 << 25;
const CMD_SE: u32 = 1 << 24;

const SR_BUSY: u32 = 1 << 0;
const SR_WEL: u32 = 1 << 1;

pub const OK: i32 = 0;
pub const ERR: i32 = 1;
pub const TIMEOUT: i32 = 2;

/// Controller polls (a command takes microseconds).
const CMD_SPINS: u32 = 200_000;
/// Status polls while the flash is busy: a sector erase is up to ~400 ms, one poll is a few µs.
const BUSY_SPINS: u32 = 3_000_000;

#[inline(always)]
fn rd(a: usize) -> u32 {
    unsafe { (a as *const u32).read_volatile() }
}

#[inline(always)]
fn wr(a: usize, v: u32) {
    unsafe { (a as *mut u32).write_volatile(v) }
}

/// Starts a flash command on SPI1 and waits until the controller has sent it.
#[unsafe(link_section = ".xdump_boot")]
#[inline(never)]
fn command(bits: u32) -> bool {
    wr(SPI1 + CMD, bits);
    let mut n = 0;
    while rd(SPI1 + CMD) != 0 {
        n += 1;
        if n > CMD_SPINS {
            return false;
        }
    }
    true
}

/// `g_rom_spiflash_dummy_len_plus` (ROM data): byte 1 is the extra dummy cycles SPI1 needs at the
/// clock the bootloader set. When it is not 0, the controller's built-in RDSR (CMD bit 27) reads
/// garbage (seen on the bench: 0x81 for a status of 0x00), and the status must be read with a
/// user command that adds the dummy cycles, as ESP-IDF's `esp_rom_spiflash_read_status` does.
const ROM_DUMMY_LEN_PLUS: usize = 0x3FFA_E290;
type RomReadUserCmd = unsafe extern "C" fn(*mut u32, u8) -> i32;
const ROM_READ_USER_CMD: usize = 0x4006_21b0;

/// Status register 1 (RDSR, 05h).
#[unsafe(link_section = ".xdump_boot")]
#[inline(never)]
pub fn read_sr() -> Option<u32> {
    if rd(ROM_DUMMY_LEN_PLUS) >> 8 & 0xFF != 0 {
        let mut v = 0u32;
        let f = unsafe { core::mem::transmute::<usize, RomReadUserCmd>(ROM_READ_USER_CMD) };
        if unsafe { f(&mut v, 0x05) } != 0 {
            return None;
        }
        return Some(v & 0xFF);
    }
    wr(SPI1 + RD_STATUS, 0);
    if !command(CMD_RDSR) {
        return None;
    }
    Some(rd(SPI1 + RD_STATUS) & 0xFFFF)
}

/// Both SPI controllers idle, then the flash not busy.
#[unsafe(link_section = ".xdump_boot")]
#[inline(never)]
pub fn wait_idle() -> i32 {
    let mut n = 0;
    while rd(SPI1 + EXT2) & 7 != 0 || rd(SPI0 + EXT2) & 7 != 0 {
        n += 1;
        if n > CMD_SPINS {
            return TIMEOUT;
        }
    }
    let mut n = 0;
    loop {
        match read_sr() {
            None => return TIMEOUT,
            Some(s) if s & SR_BUSY == 0 => return OK,
            Some(_) => {}
        }
        n += 1;
        if n > BUSY_SPINS {
            return TIMEOUT;
        }
    }
}

#[unsafe(link_section = ".xdump_boot")]
#[inline(never)]
fn write_enable() -> i32 {
    let rc = wait_idle();
    if rc != OK {
        return rc;
    }
    if !command(CMD_WREN) {
        return TIMEOUT;
    }
    let mut n = 0;
    loop {
        match read_sr() {
            None => return TIMEOUT,
            Some(s) if s & SR_WEL != 0 => return OK,
            Some(_) => {}
        }
        n += 1;
        if n > CMD_SPINS {
            // WEL never set: the flash ignores writes (hardware write protection?).
            return ERR;
        }
    }
}

/// Built-in commands take their address length and dummy phase from USER/USER1, which reads
/// (the ROM's SPIRead in DIO mode with extra dummy cycles, the status user command) leave set:
/// a page program or sector erase sent with them shifts the address and data. ESP-IDF sets the
/// same two fields before every erase/write (no dummy, 24-bit address).
#[inline(always)]
fn prepare_write() {
    wr(SPI1 + USER, rd(SPI1 + USER) & !USR_DUMMY);
    wr(SPI1 + USER1, rd(SPI1 + USER1) & !(0x3F << 26) | 23 << 26);
}

/// Erases the 4 KiB sector at `addr`.
#[unsafe(link_section = ".xdump_boot")]
#[inline(never)]
pub fn erase_sector(addr: u32) -> i32 {
    if addr & 0xFFF != 0 {
        return ERR;
    }
    let rc = write_enable();
    if rc != OK {
        return rc;
    }
    prepare_write();
    wr(SPI1 + ADDR, addr & 0xFF_FFFF);
    if !command(CMD_SE) {
        return TIMEOUT;
    }
    wait_idle()
}

/// Programs `len` words from `src` at `addr` (word aligned), 32 bytes per page-program command,
/// never across a 256-byte page.
#[unsafe(link_section = ".xdump_boot")]
#[inline(never)]
pub fn program(addr: u32, src: *const u32, len: usize) -> i32 {
    if addr & 3 != 0 {
        return ERR;
    }
    let (mut a, mut i) = (addr, 0usize);
    while i < len {
        let room = ((256 - (a & 255)) / 4) as usize;
        let mut n = len - i;
        if n > 8 {
            n = 8;
        }
        if n > room {
            n = room;
        }
        let rc = write_enable();
        if rc != OK {
            return rc;
        }
        prepare_write();
        wr(SPI1 + ADDR, (a & 0xFF_FFFF) | (((n * 4) as u32) << 24));
        let mut k = 0;
        while k < n {
            wr(SPI1 + W0 + 4 * k, unsafe { src.add(i + k).read() });
            k += 1;
        }
        if !command(CMD_PP) {
            return TIMEOUT;
        }
        let rc = wait_idle();
        if rc != OK {
            return rc;
        }
        a += (n * 4) as u32;
        i += n;
    }
    OK
}
