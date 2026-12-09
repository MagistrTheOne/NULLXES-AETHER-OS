"""Create a dedicated empty GPT/FAT32 AETHER data disk. Never overwrite."""
import argparse
import struct
import uuid
import zlib
from pathlib import Path

def make(path: Path, mib: int) -> None:
    if not 128 <= mib <= 2048:
        raise ValueError("size must be 128..2048 MiB")
    sectors = mib * 2048
    first, last = 2048, sectors - 34
    total = last - first + 1
    fat = (total + 127) // 128
    while fat * 128 < total - 32 - 2 * fat + 2:
        fat += 1
    clusters = total - 32 - 2 * fat
    if clusters < 65525:
        raise ValueError("FAT32 cluster count")
    entries = bytearray(128 * 128)
    entries[:16] = uuid.UUID("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7").bytes_le
    entries[16:32] = uuid.uuid4().bytes_le
    struct.pack_into("<QQQ", entries, 32, first, last, 0)
    name = "NULLXES DATA".encode("utf-16le")
    entries[56:56+len(name)] = name
    crc = zlib.crc32(entries)
    guid = uuid.uuid4().bytes_le
    def header(current, other, table):
        h = bytearray(512)
        h[:8] = b"EFI PART"
        struct.pack_into("<IIIIQQQQ", h, 8, 0x10000, 92, 0, 0, current, other, 34, last)
        h[56:72] = guid
        struct.pack_into("<QIII", h, 72, table, 128, 128, crc)
        struct.pack_into("<I", h, 16, zlib.crc32(h[:92]))
        return h
    mbr = bytearray(512)
    mbr[450] = 0xee
    struct.pack_into("<II", mbr, 454, 1, min(sectors-1, 0xffffffff))
    mbr[510:] = b"\x55\xaa"
    boot = bytearray(512)
    boot[:3] = b"\xeb\x58\x90"
    boot[3:11] = b"NULLXES "
    struct.pack_into("<HBHBHHBHHHII", boot, 11, 512, 1, 32, 2, 0, 0, 0xf8, 0, 63, 255, first, total)
    struct.pack_into("<IHHIHH", boot, 36, fat, 0, 0, 2, 1, 6)
    boot[64] = 0x80
    boot[66] = 0x29
    struct.pack_into("<I", boot, 67, 0x4e584553)
    boot[71:82] = b"AETHERDATA "
    boot[82:90] = b"FAT32   "
    boot[510:] = b"\x55\xaa"
    fsinfo = bytearray(512)
    struct.pack_into("<I", fsinfo, 0, 0x41615252)
    struct.pack_into("<III", fsinfo, 484, 0x61417272, 0xffffffff, 0xffffffff)
    struct.pack_into("<I", fsinfo, 508, 0xaa550000)
    fat0 = bytearray(512)
    struct.pack_into("<II", fat0, 0, 0x0ffffff8, 0x0fffffff)
    for c in range(2, 10):
        struct.pack_into("<I", fat0, c*4, c+1 if c<9 else 0x0fffffff)
    root = bytearray(512)
    root[:11] = b"AETHERDATA "
    root[11] = 8
    with path.open("xb") as f:
        f.truncate(sectors*512)
        def put(lba, data):
            f.seek(lba*512)
            f.write(data)
        put(0, mbr)
        put(1, header(1, sectors-1, 2))
        put(2, entries)
        put(sectors-33, entries)
        put(sectors-1, header(sectors-1, 1, sectors-33))
        put(first, boot)
        put(first+1, fsinfo)
        put(first+6, boot)
        put(first+7, fsinfo)
        put(first+32, fat0)
        put(first+32+fat, fat0)
        put(first+32+2*fat, root)
    print(f"Created {path}: {mib} MiB, GPT + dedicated AETHERDATA FAT32")

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--mib", type=int, default=128)
    args = parser.parse_args()
    make(args.output, args.mib)
