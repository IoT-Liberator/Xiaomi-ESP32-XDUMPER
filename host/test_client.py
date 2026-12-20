"""Offline checks for the XDUMPER BLE INFO record shared by both OTA routes."""
import importlib.util
from pathlib import Path
import struct
import sys
import types
import unittest
import zlib

fake_bleak = types.ModuleType("bleak")
fake_bleak.BleakClient = object
fake_bleak.BleakScanner = object
sys.modules.setdefault("bleak", fake_bleak)
spec = importlib.util.spec_from_file_location("xdump_ble", Path(__file__).with_name("xdump_ble.py"))
client = importlib.util.module_from_spec(spec)
spec.loader.exec_module(client)


def info(version, efuse=b""):
    words = [version, 4 * 1024 * 1024, 236] + [0] * 15
    return b"XDUMPINF" + struct.pack("<18I", *words) + bytes(range(32)) + efuse


class InfoTests(unittest.TestCase):
    def test_full_flash_and_efuse(self):
        efuse = bytes(range(124))
        payload = info(5, efuse)
        self.assertEqual(len(payload), 236)
        meta = client.parse_info(payload)
        self.assertEqual(meta["scope"], "spi-flash-and-efuse")
        self.assertEqual(meta["efuse_snapshot"], efuse)
        record = struct.pack("<I", client.INFO_OFFSET) + payload
        record += struct.pack("<I", zlib.crc32(record))
        received = client.Dump()
        self.assertEqual(received.take(record), client.INFO_OFFSET)
        self.assertEqual(received.efuse, efuse)
        self.assertEqual(len(received.image), 4 * 1024 * 1024)
        self.assertNotIn("efuse_snapshot", received.info)

    def test_original_full_flash_stays_readable(self):
        self.assertEqual(client.parse_info(info(3))["scope"], "spi-flash")
        with self.assertRaisesRegex(ValueError, "requires 236 bytes"):
            client.parse_info(info(5))
        with self.assertRaisesRegex(ValueError, "requires 112 bytes"):
            client.parse_info(info(3, bytes(124)))


if __name__ == "__main__":
    unittest.main()
