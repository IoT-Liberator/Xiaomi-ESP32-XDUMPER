#!/usr/bin/env python3
"""ELF -> ESP32 app image for the stock ESP-IDF v3.1.4 bootloader, RAM-only, with staged code.

The Xiaomi image has no flash-mapped segments. For ESP-IDF 6 the Matter image includes
two mapped records with build metadata. All executable code and constants still run in RAM.
Code the bootloader cannot load (anything outside
0x40080000..0x400A0000: the APP cache block 0x40078000.. and SRAM1 0x400A0000..) is put in free
DRAM instead ("staged"), and `XDUMP_RELOC` in .data is patched with [source, destination, length]
entries for stage 1 (src/stage0.rs) to copy it into place before anything else runs.

Header bytes as in the stock Xiaomi app (DIO, 40 MHz, 4 MB, wp 0xEE, SHA-256 appended). The first
segment is the DRAM segment that starts with esp_app_desc_t, so it sits at image offset 0x20.

Checks: every segment inside what the bootloader accepts; the relocation, replayed on a model of
RAM, reproduces the ELF exactly; with --objdump, stage 1 calls nothing and the entry calls only
stage 1 before it.

Usage: mkimage.py app.elf out.bin [--ota out-crc.bin] [--objdump path/to/xtensa-esp-elf-objdump]
"""

import argparse
import hashlib
import re
import struct
import subprocess
import zlib

STOCK_FLASH_BYTES = bytes([0x02, 0x20])
STOCK_EXT_HEADER = bytes([0xEE] + [0] * 14 + [1])
SLOT_SIZE = 0x160000
APPDESC_MAGIC = 0xABCD5432
RELOC_MAGIC = 0x584C4552
RELOC_MAX = 4

IRAM_LOADABLE = (0x40080000, 0x400A0000)
# DRAM the bootloader loads: above the ROM's data (g_rom_flashchip & co. at 0x3FFAE000..), below
# its stack pointer minus 32 KiB (sp is ~0x3FFE3Exx on the ROM PRO stack); kept with margin.
DRAM_LOADABLE = (0x3FFB0000, 0x3FFDA000)
# Free at load time: the BT controller's reserve (unused until BLE starts) and our own .bss/.stack.
BT_RESERVE = (0x3FFB0000, 0x3FFC0000)
EXEC_TARGETS = [
    (0x40078000, 0x40080000),
    (0x40080000, 0x400A0000),
    (0x400A0000, 0x400B8000),
    (0x400C0000, 0x400C2000),  # RTC fast RAM: Matter NVS reader, staged by stage 1
]


def fail(msg):
    raise SystemExit("mkimage: " + msg)


def elf_parse(elf):
    if elf[:4] != b"\x7fELF" or elf[4] != 1 or elf[5] != 1:
        fail("not a 32-bit little-endian ELF")
    entry, phoff, shoff = struct.unpack_from("<III", elf, 24)
    phentsize, phnum, shentsize, shnum, shstrndx = struct.unpack_from("<HHHHH", elf, 42)
    segs = []
    for i in range(phnum):
        p_type, off, vaddr, paddr, filesz, *_ = struct.unpack_from(
            "<8I", elf, phoff + i * phentsize
        )
        if p_type == 1 and filesz:
            if paddr != vaddr:
                fail(
                    f"segment {vaddr:#x} has LMA {paddr:#x}; staging is done here, not by the linker"
                )
            segs.append((vaddr, bytes(elf[off : off + filesz])))
    syms = {}
    secs = [
        struct.unpack_from("<10I", elf, shoff + i * shentsize) for i in range(shnum)
    ]
    shstr = secs[shstrndx][4]
    for s in secs:
        sname = elf[shstr + s[0] : elf.index(b"\0", shstr + s[0])].decode()
        if sname == ".xdump_boot":
            syms["@section .xdump_boot"] = (s[3], s[5])
    funcs = []
    for s in secs:
        if s[1] == 2:  # SHT_SYMTAB
            strtab = secs[s[6]]
            for j in range(s[5] // 16):
                name, value, size, info, other, shndx = struct.unpack_from(
                    "<IIIBBH", elf, s[4] + 16 * j
                )
                n = elf[strtab[4] + name : elf.index(b"\0", strtab[4] + name)].decode()
                if n:
                    syms[n] = (value, size)
                if info & 0xF == 2 and size:  # STT_FUNC
                    funcs.append((n, value, size))
    syms["@funcs"] = funcs
    return entry, segs, syms


def inside(a, n, rng):
    return rng[0] <= a and a + n <= rng[1]


def split_iram(addr, data):
    """Pieces of an IRAM segment: (addr, bytes, direct?)."""
    out, a, end = [], addr, addr + len(data)
    cuts = sorted(
        {IRAM_LOADABLE[0], IRAM_LOADABLE[1]}
        | {t[0] for t in EXEC_TARGETS}
        | {t[1] for t in EXEC_TARGETS}
    )
    while a < end:
        nxt = min([c for c in cuts if c > a] + [end])
        if not any(inside(a, nxt - a, t) for t in EXEC_TARGETS):
            fail(f"code at {a:#x} outside the executable RAM this image may use")
        out.append((a, data[a - addr : nxt - addr], inside(a, nxt - a, IRAM_LOADABLE)))
        a = nxt
    return out


def build(entry, segs, syms):
    direct, staged = [], []
    for addr, data in segs:
        data = data + b"\0" * (-len(data) % 4)
        if addr >= 0x40000000:
            for a, d, ok in split_iram(addr, data):
                (direct if ok else staged).append((a, d))
        else:
            if not inside(addr, len(data), DRAM_LOADABLE):
                fail(
                    f"DRAM segment {addr:#x}+{len(data):#x} outside what the bootloader loads"
                )
            direct.append((addr, data))

    # Staging windows: BT reserve + from the end of the loaded DRAM up to the load limit.
    dram_end = max(a + len(d) for a, d in direct if a < 0x40000000)
    for a, d in direct:
        if a < 0x40000000 and a < BT_RESERVE[1] and a + len(d) > BT_RESERVE[0]:
            fail("loaded DRAM overlaps the staging window in the BT reserve")
    windows = [list(BT_RESERVE), [(dram_end + 15) & ~15, DRAM_LOADABLE[1]]]
    relocs = []
    for dst, data in staged:
        pos = 0
        while pos < len(data):
            w = next((w for w in windows if w[1] - w[0] >= 4), None)
            if w is None:
                fail("not enough free DRAM to stage the code")
            n = min(len(data) - pos, w[1] - w[0])
            relocs.append((w[0], dst + pos, data[pos : pos + n]))
            w[0] += n
            pos += n
    if len(relocs) > RELOC_MAX:
        fail(f"{len(relocs)} relocation entries, stage 1 takes {RELOC_MAX}")

    # Patch XDUMP_RELOC.
    raddr, rsize = syms["XDUMP_RELOC"]
    if rsize != 8 + 12 * RELOC_MAX:
        fail(f"XDUMP_RELOC size {rsize}")
    table = struct.pack("<II", RELOC_MAGIC, len(relocs))
    for src, dst, d in relocs:
        table += struct.pack("<III", src, dst, len(d))
    table += b"\0" * (rsize - len(table))
    for i, (a, d) in enumerate(direct):
        if a <= raddr and raddr + rsize <= a + len(d):
            o = raddr - a
            if d[o : o + rsize] != b"\0" * rsize:
                fail("XDUMP_RELOC is not blank in the ELF")
            direct[i] = (a, d[:o] + table + d[o + rsize :])
            break
    else:
        fail("XDUMP_RELOC is not in a loaded segment")

    image_segs = sorted(direct, key=lambda s: (s[0] >= 0x40000000, s[0]))
    image_segs += [(src, d) for src, _, d in relocs]
    first_addr, first = image_segs[0]
    if struct.unpack_from("<I", first, 0)[0] != APPDESC_MAGIC:
        fail("the first segment does not start with esp_app_desc_t")
    if not any(
        a <= entry < a + len(d) and inside(a, len(d), IRAM_LOADABLE) for a, d in direct
    ):
        fail(f"entry {entry:#x} is not in code the bootloader loads")

    if first[48:80].split(b"\0", 1)[0] == b"xdumper-matter":
        # ESP-IDF 6 set_cache_and_start_app configures both cache buses before
        # calling the entry point, even when the ELF was linked entirely in RAM.
        # Supply one descriptor field in each mapping. The MMU requires the
        # virtual and physical offsets inside a 64 KiB page to match.
        offset = 24 + sum(8 + len(data) for _, data in image_segs)
        for base, field in ((0x3F400000, first[48:80]), (0x400D0000, first[16:48])):
            image_segs.append((base + ((offset + 8) % 65536), field))
            offset += 8 + len(field)
    if len(image_segs) > 16:
        fail("more than 16 segments")
    out = bytearray(
        struct.pack("<BBBBI", 0xE9, len(image_segs), *STOCK_FLASH_BYTES, entry)
    )
    out += STOCK_EXT_HEADER
    ck = 0xEF
    for a, d in image_segs:
        out += struct.pack("<II", a, len(d)) + d
        for b in d:
            ck ^= b
    out += b"\0" * (15 - len(out) % 16)
    out.append(ck)
    out += hashlib.sha256(out).digest()
    if len(out) > SLOT_SIZE:
        fail("image larger than the OTA slot")
    return bytes(out), image_segs, relocs


def check(img, segs, syms):
    mem = {}
    off = 24
    for _ in range(img[1]):
        a, n = struct.unpack_from("<II", img, off)
        off += 8
        for i in range(0, n, 4):
            mem[a + i] = img[off + i : off + i + 4]
        off += n
    raddr = syms["XDUMP_RELOC"][0]

    def word(a):
        return struct.unpack("<I", mem[a])[0]

    if word(raddr) != RELOC_MAGIC:
        fail("replay: relocation magic missing")
    for i in range(word(raddr + 4)):
        src, dst, n = (word(raddr + 8 + 12 * i + 4 * k) for k in range(3))
        for j in range(0, n, 4):
            mem[dst + j] = mem[src + j]
    for a, d in segs:
        d = d + b"\0" * (-len(d) % 4)
        for j in range(0, len(d), 4):
            if a + j == raddr or raddr <= a + j < raddr + syms["XDUMP_RELOC"][1]:
                continue
            if mem.get(a + j) != d[j : j + 4]:
                fail(f"replay: {a + j:#x} differs from the ELF after stage 1")
    return True


def check_calls(objdump, elf_path, syms):
    def disasm(name):
        a, n = syms[name]
        txt = subprocess.run(
            [
                objdump,
                "-d",
                "--no-show-raw-insn",
                f"--start-address={a:#x}",
                f"--stop-address={a + n:#x}",
                elf_path,
            ],
            capture_output=True,
            text=True,
            check=True,
        ).stdout
        return [line for line in txt.splitlines() if re.match(r"\s*[0-9a-f]+:\s", line)]

    def direct_only(lines, what):
        # Before stage 1 has copied the staged code, every literal load and branch/jump target
        # must be in IRAM the bootloader itself loaded.
        for line in lines:
            m = re.search(r"\bl32r\s+a\d+, ([0-9a-f]+)", line)
            if m and not inside(int(m.group(1), 16), 4, IRAM_LOADABLE):
                fail(f"{what}: literal outside loaded IRAM: {line.strip()}")
            m = re.search(
                r"\s(j|b[a-z]*(\.n)?)\s+(?:[ab]\d+, )*(?:-?\d+, )?([0-9a-f]{8})\b", line
            )
            if m and not inside(int(m.group(3), 16), 1, IRAM_LOADABLE):
                fail(f"{what}: branch outside loaded IRAM: {line.strip()}")

    ROM_END = 0x40070000
    boot_a, boot_n = syms["@section .xdump_boot"]

    def in_boot(a):
        return a is not None and (
            a < ROM_END and a >= 0x40000000 or boot_a <= a < boot_a + boot_n
        )

    def call_target(line, regs):
        m = re.search(r"call\d+\s+([0-9a-f]+)", line)
        if m:
            return int(m.group(1), 16)
        m = re.search(r"callx\d+\s+(a\d+)", line)
        return regs.get(m.group(1)) if m else None

    def scan(lines, what):
        # Calls only into .xdump_boot or the mask ROM; literals and branches in loaded IRAM.
        # Tracks callx targets through l32r, mov and spills to the stack frame (s32i/l32i a1).
        regs, stack = {}, {}
        for line in lines:
            m = re.search(r"l32r\s+(a\d+), [0-9a-f]+ <[^>]*> \(([0-9a-f]+)", line)
            ms = re.search(r"\ss32i(?:\.n)?\s+(a\d+), a1, (\d+)", line)
            ml = re.search(r"\sl32i(?:\.n)?\s+(a\d+), a1, (\d+)", line)
            mm = re.search(r"\smov(?:\.n)?\s+(a\d+), (a\d+)", line)
            if m:
                regs[m.group(1)] = int(m.group(2), 16)
            elif ms:
                stack[ms.group(2)] = regs.get(ms.group(1))
            elif ml:
                regs[ml.group(1)] = stack.get(ml.group(2))
            elif mm:
                regs[mm.group(1)] = regs.get(mm.group(2))
            elif re.search(r"\bcall", line) and not in_boot(call_target(line, regs)):
                fail(f"{what}: call outside .xdump_boot/ROM: {line.strip()}")
        direct_only(lines, what)

    # Everything in .xdump_boot may run before stage 1 (the probe build calls it from the entry).
    boot_funcs = [
        (n, a, sz) for n, a, sz in syms["@funcs"] if boot_a <= a < boot_a + boot_n
    ]
    for n, a, sz in boot_funcs:
        if n == "xdump_stage0":
            continue
        syms.setdefault(n, (a, sz))
        scan(disasm(n), f".xdump_boot {n}")
    stage1 = next(n for n in syms if "stage06stage1" in n)
    s1_lines = disasm(stage1)
    calls = [line for line in s1_lines if re.search(r"\bcall", line)]
    if calls:
        fail(f"stage 1 calls something: {calls}")
    direct_only(s1_lines, "stage 1")
    s1 = syms[stage1][0]
    regs = {}  # register -> value loaded by the last l32r (objdump prints it in parentheses)
    entry_lines = disasm("xdump_stage0")
    if not any(re.search(r"\brsil\s+a\d+, 15", line) for line in entry_lines[:3]):
        fail("entry does not mask interrupts first")
    before = []
    for line in entry_lines:
        before.append(line)
        m = re.search(r"l32r\s+(a\d+), [0-9a-f]+ <[^>]*> \(([0-9a-f]+)", line)
        if m:
            regs[m.group(1)] = int(m.group(2), 16)
            continue
        if re.search(r"\bcall", line):
            target = call_target(line, regs)
            if target == s1:
                direct_only(before, "entry before stage 1")
                break
            if not in_boot(target):
                fail(
                    f"entry makes a call outside .xdump_boot/ROM before stage 1: {line.strip()}"
                )
    else:
        fail("entry never calls stage 1")
    return stage1


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("elf")
    ap.add_argument("out")
    ap.add_argument("--ota")
    ap.add_argument("--objdump")
    args = ap.parse_args()
    elf = open(args.elf, "rb").read()
    entry, segs, syms = elf_parse(elf)
    img, image_segs, relocs = build(entry, segs, syms)
    check(img, segs, syms)
    if args.objdump:
        check_calls(args.objdump, args.elf, syms)
        print("stage 1 / entry / .xdump_boot call check OK")
    print("replay of stage 1 matches the ELF")
    open(args.out, "wb").write(img)
    print(f"{args.out}: {len(img)} bytes, entry {entry:#x}")
    for a, d in image_segs:
        print(f"  segment {a:#010x} +{len(d):#x}")
    for src, dst, d in relocs:
        print(f"  stage 1: {src:#010x} -> {dst:#010x} +{len(d):#x}")
    print("sha256", hashlib.sha256(img).hexdigest())
    if args.ota:
        ota = img + struct.pack("<I", zlib.crc32(img, 0xFFFFFFFF) ^ 0xFFFFFFFF)
        open(args.ota, "wb").write(ota)
        print(f"{args.ota}: {len(ota)} bytes sha256 {hashlib.sha256(ota).hexdigest()}")


if __name__ == "__main__":
    main()
