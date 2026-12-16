#!/usr/bin/env python3
"""Receive a flash backup from your XDUMPER device and compare SHA-256 digests.

The client uses a local owner-supplied device file. See docs/BACKUP.md for the
credential format, transfer modes and how to interpret the verification result.
"""

import argparse
import asyncio
import hashlib
import hmac
import json
import os
import signal
import struct
import sys
import time
import zlib

from bleak import BleakClient, BleakScanner

CHAR_UUID = "6f1a0001-8d3c-4b5e-9a7f-58444d500001"
STREAM_UUID = "6f1a0002-8d3c-4b5e-9a7f-58444d500001"
CTRL_UUID = "6f1a0003-8d3c-4b5e-9a7f-58444d500001"
CMD_STOP, CMD_DONE = 0xFFFFFFFE, 0xFFFFFFFD
RECORD_LEN = 4 + 236 + 4
INFO_OFFSET = 0xFFFFFFFF
AUTH_OFFSET = 0xFFFFFFE0
STAGE0 = {
    0: "otadata switched to original application",
    1: "otadata already on original application",
    2: "otadata unusable: the dumper destroyed its own image, the bootloader falls back to Xiaomi",
    -1: "partition table not stock",
    -2: "own slot unknown",
    -3: "other slot invalid",
    -4: "otadata write failed",
    -5: "otadata unreadable",
    -6: "otadata sequence near wrap",
    -7: "no write path passed the scratch test (nothing written)",
    -8: "repeat boot of this attempt: writes skipped, dump only",
    -100: "stage 0 did not run",
}
WRITER = {0: "none", 1: "ROM", 2: "ROM after unlock", 3: "own SPI1 driver"}
STEPS = {
    0: "none",
    1: "stage 0",
    2: "esp-hal init",
    3: "flash driver",
    4: "copy",
    5: "hash",
    6: "BLE init",
    7: "serving",
}
HASH_SKIPPED = 0xFFFFFFFF
COPY = {
    0: "Original image copied over the dumper's slot, verified",
    1: "copy skipped (see stage 0 for boot status)",
    -1: "erase failed",
    -2: "write failed",
    -3: "read-back mismatch",
    -4: "SHA-256 of copy mismatch",
}


def parse(value):
    value = bytes(value)
    if len(value) < 8:
        return None
    if (
        zlib.crc32(value[:-4]) & 0xFFFFFFFF
        != struct.unpack_from("<I", value, len(value) - 4)[0]
    ):
        return None
    return struct.unpack_from("<I", value, 0)[0], value[4:-4]


def parse_info(data):
    if data[:8] != b"XDUMPINF":
        raise ValueError("bad INFO magic")
    version = struct.unpack_from("<I", data, 8)[0]
    if version not in (3, 5):
        raise ValueError(f"INFO version {version}, this client reads versions 3 and 5")
    expected = 236 if version == 5 else 112
    if len(data) != expected:
        raise ValueError(f"INFO version {version} requires {expected} bytes")
    w = struct.unpack_from("<18I", data, 8)

    def s32(x):
        return x - (1 << 32) if x & 0x80000000 else x

    return {
        "version": w[0],
        "scope": "spi-flash-and-efuse" if version == 5 else "spi-flash",
        "efuse_snapshot": data[112:236] if version == 5 else None,
        "flash_size": w[1],
        "chunk": w[2],
        "stage0_ran": bool(w[3]),
        "stage0_status": s32(w[4]),
        "stage0_detail": s32(w[5]),
        "dumper_slot": hex(w[6]),
        "xiaomi_slot": hex(w[7]),
        "otadata_seq": [hex(w[8]), hex(w[9])],
        "new_seq": w[10],
        "xiaomi_image_len": w[11],
        "copy_status": s32(w[12]),
        "copy_len": w[13],
        "read_errors": w[14],
        "writer": WRITER.get(w[15], w[15]),
        "boot": w[16],
        "previous_boot_died_in": STEPS.get(w[17], w[17]),
        "sha256": data[80:112].hex(),
    }


async def scan(args):
    for d in await BleakScanner.discover(timeout=args.timeout):
        if d.name and d.name.startswith("XDUMP"):
            print(d.address, d.name)


class Dump:
    """What has arrived so far, from either transfer mode."""

    def __init__(self):
        self.info = self.image = self.missing = self.efuse = None
        self.bad = self.records = self.total = 0
        self.t0 = time.monotonic()

    def take(self, raw):
        """One record. Returns its offset, or None if it was bad."""
        self.records += 1
        got = parse(raw)
        if got is None:
            self.bad += 1
            if self.info is None or self.bad <= 5 or self.bad % 100 == 0:
                print(
                    f"\nrecord {self.records}: bad ({len(raw)} B, head {bytes(raw[:8]).hex()}), {self.bad} so far"
                )
            return None
        off, data = got
        if off == INFO_OFFSET:
            if self.info is None:
                self.info = parse_info(data)
                self.efuse = self.info.pop("efuse_snapshot")
                size = self.info["flash_size"]
                self.image = bytearray(b"\xff" * size)
                self.missing = set(range(0, size, self.info["chunk"]))
                self.total = len(self.missing)
                self.t0 = time.monotonic()
                i = self.info
                print(
                    f"unit:    {i['scope']} {i['flash_size'] // 1024} KiB, dumper slot {i['dumper_slot']}, "
                    f"Return slot {i['xiaomi_slot']} ({i['xiaomi_image_len']} B), boot {i['boot']}, "
                    f"writer: {i['writer']}"
                )
                print(
                    "stage 0:",
                    STAGE0.get(i["stage0_status"], f"status {i['stage0_status']}"),
                )
                print(
                    "copy:   ", COPY.get(i["copy_status"], f"status {i['copy_status']}")
                )
                print("sha256: ", i["sha256"], "(the unit's)")
            return off
        if off == AUTH_OFFSET:
            return off
        if self.missing is not None and off in self.missing:
            self.image[off : off + len(data)] = data
            self.missing.discard(off)
            done = self.total - len(self.missing)
            if done % 100 == 0 or not self.missing:
                rate = (
                    done
                    * self.info["chunk"]
                    / max(time.monotonic() - self.t0, 1e-3)
                    / 1024
                )
                # \x1b[K clears what a longer earlier line left behind.
                print(
                    f"\r{done * 100 // self.total:3d}%  {rate:5.1f} KiB/s  crc_errors={self.bad}  "
                    f"missing={len(self.missing)}\x1b[K",
                    end="",
                    flush=True,
                )
        return off

    def runs(self):
        """Missing chunks as (offset, count) runs."""
        chunk, out = self.info["chunk"], []
        for off in sorted(self.missing):
            if out and out[-1][0] + out[-1][1] * chunk == off:
                out[-1][1] += 1
            else:
                out.append([off, 1])
        return out


async def read_mode(client, d, args):
    """One ATT read per record (slow: one round trip each)."""
    passes = 0
    while (d.missing is None or d.missing) and passes <= args.max_passes:
        try:
            raw = await asyncio.wait_for(
                client.read_gatt_char(CHAR_UUID), args.read_timeout
            )
        except asyncio.TimeoutError:
            sys.exit(
                f"\nread {d.records} timed out after {args.read_timeout} s: the unit stopped answering"
            )
        if d.take(raw) == INFO_OFFSET:
            passes += 1
        if d.info is None and d.bad >= 20:
            sys.exit("20 bad records before the INFO record: giving up")
    if not d.missing:
        # Acknowledge the last chunk: the unit ends the session only after this read.
        try:
            await asyncio.wait_for(client.read_gatt_char(CHAR_UUID), args.read_timeout)
        except asyncio.TimeoutError:
            pass


async def notify_mode(client, d, args):
    """The unit pushes records as notifications; we ask again only for what got lost."""
    q = asyncio.Queue()
    await client.start_notify(STREAM_UUID, lambda _c, data: q.put_nowait(bytes(data)))

    async def drain(want_done):
        """Takes records until want_done() or the stream goes quiet."""
        while not want_done():
            try:
                raw = await asyncio.wait_for(q.get(), args.idle)
            except asyncio.TimeoutError:
                return
            d.take(raw)

    await client.write_gatt_char(
        CTRL_UUID, struct.pack("<I", INFO_OFFSET), response=True
    )
    await drain(lambda: d.missing is not None and not d.missing)
    if d.info is None:
        sys.exit("\nno INFO record arrived: the unit did not stream")
    for _ in range(args.max_passes):
        if not d.missing:
            break
        runs = d.runs()
        print(f"\nasking again for {len(d.missing)} chunks in {len(runs)} runs")
        for off, count in runs:
            need = set(range(off, off + count * d.info["chunk"], d.info["chunk"]))
            await client.write_gatt_char(
                CTRL_UUID, struct.pack("<II", off, count), response=True
            )
            await drain(lambda: not (need & d.missing))
    await client.write_gatt_char(CTRL_UUID, struct.pack("<I", CMD_STOP), response=True)
    await client.stop_notify(STREAM_UUID)


async def challenge_did(client):
    """The DID in the unit's challenge, or None if it sent none."""
    got = parse(await client.read_gatt_char(CHAR_UUID))
    if (
        got is None
        or got[0] != AUTH_OFFSET
        or got[1][:8] != b"XDUMPCHL"
        or len(got[1]) != 32
    ):
        return None
    return struct.unpack(">Q", got[1][24:32])[0]


async def authenticate(client, key, did):
    """Answers the unit's challenge with the token."""
    for attempt in range(3):
        got = parse(await client.read_gatt_char(CHAR_UUID))
        if got is None or got[0] != AUTH_OFFSET:
            sys.exit(
                "the unit sent no challenge: an image without access control? use the client that came with it"
            )
        data = got[1]
        if data[:8] != b"XDUMPCHL" or len(data) != 32:
            sys.exit("malformed challenge record")
        nonce, unit_did = data[8:24], struct.unpack(">Q", data[24:32])[0]
        if unit_did != did:
            sys.exit(f"the unit says DID {unit_did}, the token is for DID {did}")
        mac = hmac.new(key, nonce + struct.pack(">Q", did), hashlib.sha256).digest()
        await client.write_gatt_char(CTRL_UUID, mac, response=True)
        # Accepted: the next read is no longer the challenge.
        got = parse(await client.read_gatt_char(CHAR_UUID))
        if got is not None and got[0] != AUTH_OFFSET:
            return got
        print("challenge answer refused, retrying")
    sys.exit(
        "the unit refused the secret: a stale token (fetch it again) or the wrong file?"
    )


async def dump(args):
    with open(args.secret) as f:
        kf = json.load(f)
    key, did = bytes.fromhex(kf["token"]), int(kf["did"])
    if len(key) != 16:
        sys.exit("secret file: the token must be 16 bytes (32 hex characters)")
    # By the advertised name: macOS reports a cached GAP name for a known address ("XDUMP", or an
    # older image's XDUMP-xxxx) in dev.name.
    seen = await BleakScanner.discover(timeout=args.timeout, return_adv=True)
    found = [
        dev
        for dev, adv in seen.values()
        if args.name in (adv.local_name, dev.name)
        or (adv.local_name or dev.name or "").startswith("XDUMP")
    ]
    if not found:
        sys.exit(f"no {args.name} unit in range")
    # Every unit advertises the same name: find ours by the DID in its challenge.
    target = None
    for dev in found:
        try:
            async with BleakClient(dev) as probe:
                unit_did = await challenge_did(probe)
        except Exception as error:
            print(f"{dev.address}: {type(error).__name__}, skipped")
            continue
        print(f"{dev.address}: DID {unit_did}")
        if unit_did == did:
            target = dev
            break
    if target is None:
        sys.exit(f"none of the {len(found)} {args.name} unit(s) in range is DID {did}")
    d = Dump()
    async with BleakClient(target) as client:
        mtu = client.mtu_size
        has_stream = client.services.get_characteristic(STREAM_UUID) is not None
        mode = args.mode
        if mode == "auto":
            mode = "notify" if has_stream and mtu >= RECORD_LEN + 3 else "read"
        fix_tty()
        print(f"connected, mtu={mtu}, mode={mode}")
        first = await authenticate(client, key, did)
        print(f"authenticated (DID {did})")
        if mode == "read":
            # authenticate() already read the first record (INFO): keep it.
            d.take(
                bytes(
                    struct.pack("<I", first[0])
                    + first[1]
                    + struct.pack(
                        "<I", zlib.crc32(struct.pack("<I", first[0]) + first[1])
                    )
                )
            )
        if mode == "read" and args.mode == "auto":
            print(
                "  (no notify characteristic seen"
                if not has_stream
                else f"  (MTU {mtu} too small for notify",
                "- an old image, or macOS cached an old service list: toggle Bluetooth off/on)",
            )
        if mode == "notify":
            await notify_mode(client, d, args)
        else:
            await read_mode(client, d, args)
        fix_tty()
        print()
        if d.info is None:
            sys.exit("no INFO record received")
        digest = hashlib.sha256(d.image).hexdigest()
        ok = digest == d.info["sha256"] and not d.missing and d.info["read_errors"] == 0
        if ok and mode == "notify":
            # Tells the unit it can end the session (reboot into Xiaomi, or halt).
            await client.write_gatt_char(
                CTRL_UUID, struct.pack("<I", CMD_DONE), response=True
            )
    elapsed = time.monotonic() - d.t0
    print(
        f"{d.records} records in {elapsed:.0f} s ({len(d.image) / max(elapsed, 1e-3) / 1024:.1f} KiB/s), "
        f"crc_errors={d.bad}"
    )
    if d.missing:
        print(
            f"{len(d.missing)} chunks still missing after {args.max_passes} retries, e.g. "
            f"{', '.join(hex(o) for o in sorted(d.missing)[:8])}"
        )
    def private_write(path, data):
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "wb") as output:
            os.fchmod(output.fileno(), 0o600)
            output.write(data)

    private_write(args.out, d.image)
    efuse_digest = None
    if d.efuse is not None:
        efuse_digest = hashlib.sha256(d.efuse).hexdigest()
        private_write(args.out + ".efuse.bin", d.efuse)
        print(f"{args.out}.efuse.bin: {len(d.efuse)} readable eFuse bytes sha256={efuse_digest}")
    report = dict(
        d.info,
        local_sha256=digest,
        efuse_sha256=efuse_digest,
        efuse_bytes=len(d.efuse) if d.efuse is not None else 0,
        efuse_rd_dis=(int.from_bytes(d.efuse[:4], "little") >> 16) & 0xF
        if d.efuse is not None else None,
        records=d.records,
        crc_errors=d.bad,
        mode=mode,
        seconds=round(elapsed),
        missing=sorted(d.missing),
    )
    private_write(args.out + ".info.json", (json.dumps(report, indent=1) + "\n").encode())
    if d.info["read_errors"] == HASH_SKIPPED:
        print(
            "the unit skipped its hash (its previous boot died hashing): nothing to compare against"
        )
    elif d.info["read_errors"]:
        print(
            f"the unit could not read {d.info['read_errors']} flash blocks: its SHA-256 proves nothing"
        )
    print(f"{args.out}: {len(d.image)} bytes sha256={digest}")
    print(
        "MATCHES the unit's own SHA-256"
        if ok
        else f"NOT VERIFIED: unit says {d.info['sha256']}"
    )
    sys.exit(0 if ok else 1)


def fix_tty():
    """CoreBluetooth (through bleak) leaves the terminal without output post-processing, so "\n"
    no longer returns the cursor and the output drifts right. Turn OPOST/ONLCR back on."""
    try:
        import termios

        fd = sys.stdout.fileno()
        attr = termios.tcgetattr(fd)
        attr[1] |= termios.OPOST | termios.ONLCR
        termios.tcsetattr(fd, termios.TCSANOW, attr)
    except Exception:
        pass


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("scan")
    s.add_argument("--timeout", type=float, default=8)
    d = sub.add_parser("dump")
    d.add_argument("--name", default="XDUMPER")
    d.add_argument("-o", "--out", required=True)
    d.add_argument(
        "--secret",
        required=True,
        help="private file with your device DID and miIO token",
    )
    d.add_argument("--timeout", type=float, default=15)
    d.add_argument("--max-passes", type=int, default=3)
    d.add_argument(
        "--read-timeout",
        type=float,
        default=10,
        help="read mode: seconds to wait for one read",
    )
    d.add_argument(
        "--mode",
        choices=["auto", "notify", "read"],
        default="auto",
        help="notify (fast, needs ATT MTU >= 247) or read (one round trip per record)",
    )
    d.add_argument(
        "--idle",
        type=float,
        default=3,
        help="notify mode: seconds of silence that end a stream",
    )
    args = ap.parse_args()
    # bleak on macOS can sit in CoreBluetooth where asyncio never sees KeyboardInterrupt: make
    # Ctrl+C end the process at once (macOS drops the BLE link with it).
    signal.signal(
        signal.SIGINT,
        lambda *_: (print("\ninterrupted", file=sys.stderr), os._exit(130)),
    )
    asyncio.run(scan(args) if args.cmd == "scan" else dump(args))


if __name__ == "__main__":
    main()
