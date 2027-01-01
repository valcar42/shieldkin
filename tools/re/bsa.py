#!/usr/bin/env python3
"""Read Bethesda BSA archives (v104 Skyrim LE, v105 Skyrim SE/VR) from the publicly documented format.
Used to pull the game's compiled Papyrus scripts (.pex) for the server-side script port
(docs/design/world-model.md). Extracted files are the user's own game data: never committed.

  bsa.py list    <archive.bsa> [glob]
  bsa.py extract <archive.bsa> <outdir> [glob]
"""
import fnmatch, mmap, struct, sys, zlib
from pathlib import Path


def lz4_block(src, out_len):
    """Decode one LZ4 block (format spec: sequences of literals + back-references)."""
    out, i = bytearray(), 0
    while i < len(src):
        token = src[i]; i += 1
        lit = token >> 4
        if lit == 15:
            while True:
                b = src[i]; i += 1; lit += b
                if b != 255: break
        out += src[i:i + lit]; i += lit
        if i >= len(src) or len(out) >= out_len:
            break
        off = src[i] | (src[i + 1] << 8); i += 2
        ml = token & 15
        if ml == 15:
            while True:
                b = src[i]; i += 1; ml += b
                if b != 255: break
        ml += 4
        start = len(out) - off
        if off >= ml:
            out += out[start:start + ml]
        else:
            for k in range(ml):  # overlaps what it writes: byte by byte
                out.append(out[start + k])
    return bytes(out)


def lz4_frame(data, out_len):
    """Decode an LZ4 frame (magic 184D2204), as used by SSE/VR archives."""
    assert struct.unpack_from("<I", data, 0)[0] == 0x184D2204, "not an LZ4 frame"
    flg, bd = data[4], data[5]
    i = 6 + (8 if flg & 0x08 else 0) + (4 if flg & 0x01 else 0) + 1  # content size, dict id, header checksum
    out = bytearray()
    while i + 4 <= len(data):
        size = struct.unpack_from("<I", data, i)[0]; i += 4
        if size == 0:
            break
        raw, n = size & 0x80000000, size & 0x7FFFFFFF
        block = data[i:i + n]; i += n
        out += block if raw else lz4_block(block, out_len - len(out))
        if flg & 0x10:
            i += 4  # block checksum
    return bytes(out)


class BSA:
    def __init__(self, path):
        self.path = Path(path)
        with open(self.path, "rb") as f:  # mapped, not read: the mesh archives are gigabytes
            self.buf = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
        magic, self.version, off, self.flags, folders, files, _, _ = struct.unpack_from("<4sIIIIIII", self.buf, 0)
        assert magic == b"BSA\0" and self.version in (104, 105), f"unsupported BSA {magic} v{self.version}"
        rec = 24 if self.version == 105 else 16
        counts, p = [], off
        for _ in range(folders):
            counts.append(struct.unpack_from("<I", self.buf, p + 8)[0])
            p += rec
        entries = []
        for count in counts:
            name = ""
            if self.flags & 1:
                n = self.buf[p]; name = self.buf[p + 1:p + n].decode("cp1252"); p += 1 + n
            for _ in range(count):
                _, size, offset = struct.unpack_from("<QII", self.buf, p); p += 16
                entries.append([name, size, offset])
        names = []
        if self.flags & 2:
            for _ in entries:
                e = self.buf.find(b"\0", p); names.append(self.buf[p:e].decode("cp1252")); p = e + 1
        self.files = {}
        for (folder, size, offset), name in zip(entries, names or [""] * len(entries)):
            self.files[f"{folder}\\{name}".lower()] = (size, offset)

    def read(self, key):
        size, offset = self.files[key.lower()]
        compressed = bool(self.flags & 4) ^ bool(size & 0x40000000)
        n = size & 0x3FFFFFFF
        data = self.buf[offset:offset + n]
        if self.flags & 0x100:  # embedded file name
            data = data[1 + data[0]:]
        if not compressed:
            return data
        out_len = struct.unpack_from("<I", data, 0)[0]
        body = data[4:]
        return zlib.decompress(body) if self.version == 104 else lz4_frame(body, out_len)

    def glob(self, pattern="*"):
        # Archive names use backslashes ("scripts\\foo.pex"); accept either slash in the pattern.
        return [k for k in self.files if fnmatch.fnmatch(k, pattern.lower().replace("/", "\\"))]


def main():
    cmd, arc = sys.argv[1], BSA(sys.argv[2])
    if cmd == "list":
        for k in sorted(arc.glob(sys.argv[3] if len(sys.argv) > 3 else "*")):
            print(k)
    elif cmd == "extract":
        out = Path(sys.argv[3])
        keys = arc.glob(sys.argv[4] if len(sys.argv) > 4 else "*")
        for k in keys:
            dst = out / k.replace("\\", "/")
            dst.parent.mkdir(parents=True, exist_ok=True)
            dst.write_bytes(arc.read(k))
        print(f"extracted {len(keys)} files to {out}")


if __name__ == "__main__":
    main()
