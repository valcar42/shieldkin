#!/usr/bin/env python3
"""The condition function table (CTDA function index -> name), read from the game's own script function table: one source
for every reader (sk-sim ai/conditions.rs `function_name`, sk-papyrus, tools/re/coop_hazards.py).

SkyrimVR.exe 1.4.15: the script function table at 0x141E75A00, 0x50-byte entries: +0x00 name (char*), +0x10 opcode
(0x1000 + the condition function index), +0x20 flags (byte 0 requires a reference) and parameter count (bits 16..31),
+0x28 the parameter records (16 bytes each), +0x40 the condition function (0 when the function can't be a condition). The table ends where the opcode stops counting.

  condition_functions.py [--exe <SkyrimVR.exe>] [--out server-rs/sk-sim/src/ai/condition_functions.txt]
  condition_functions.py --check      compare a fresh read with SHA256 below and, in the repo, with the committed file

The output (committed: names and addresses only, no game data): `<index> <name> <condition function address or -> <requires
a reference 0|1> <parameter count> <parameter types, comma-separated, or ->` per line (the parameter records at +0x28: name,
type u32, optional u32).

(r1184) The text file is not in the server archive: a host's prepare_data.py reads the host's own SkyrimVR.exe (`checked`) and gives the result
to its steps (SK_CONDITION_TABLE, read by `names`). The server has the 1.4.15 table compiled in, so an exe with any other table is refused:
SHA256 is the committed file's, and tools/install/test_prepare_data.py holds the two together. Steam's exe is encrypted in its code only;
the table is in its plain data, so it reads the same as an unpacked copy.
"""
import argparse, functools, hashlib, os, re, struct, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
TABLE = 0x141E75A00
IMAGE = 0x140000000
VERSION = "1.4.15"
SHA256 = "5c813f33fb8fd55958295684bc573527ab122f4b67ac2df6741ffd18f58b5541"  # of the committed file, line ends "\n"
COUNT = 735


def read(exe):
    b = Path(exe).read_bytes()
    pe = struct.unpack_from("<I", b, 0x3C)[0]
    n = struct.unpack_from("<H", b, pe + 6)[0]
    opt = struct.unpack_from("<H", b, pe + 20)[0]
    secs = []
    for i in range(n):
        o = pe + 24 + opt + 40 * i
        _, va, rsz, raw = struct.unpack_from("<IIII", b, o + 8)
        secs.append((va, rsz, raw))

    def off(v):
        r = v - IMAGE
        for va, rsz, raw in secs:
            if va <= r < va + rsz:
                return raw + r - va
        return None

    def cstr(v):
        o = off(v)
        if o is None:
            return None
        return b[o:b.index(b"\0", o)].decode("latin1")

    out = []
    k = 0
    while True:
        e = off(TABLE + k * 0x50)
        q = struct.unpack_from("<10Q", b, e)
        name = cstr(q[0])
        if not name or (q[2] & 0xFFFFFFFF) != 0x1000 + k:
            break
        npar = (q[4] >> 16) & 0xFFFF
        types = []
        if q[5] and npar:
            p = off(q[5])
            for j in range(npar):
                types.append(str(struct.unpack_from("<I", b, p + 16 * j + 8)[0]))
        out.append(f"{k} {name} {('0x%X' % q[8]) if q[8] else '-'} {q[4] & 0xFF} {npar} {','.join(types) or '-'}")
        k += 1
    return out


class WrongExe(Exception):
    """The file is not the SkyrimVR.exe this build was made for; the text says which file, what was expected and what was found."""


def exe_version(b):
    """The FileVersion text of a Windows program, or None. (Not the number record before it: SkyrimVR.exe 1.4.15's says 1.0.0.0.)"""
    m = re.search(rb"F\0i\0l\0e\0V\0e\0r\0s\0i\0o\0n\0(?:\0\0){1,3}((?:[0-9.]\0){1,24})", b)
    return m and m.group(1).decode("utf-16le")


def text(lines):
    return ("\n".join(lines) + "\n").encode("latin1")


def checked(exe):
    """The table of a player's own exe as the committed file's bytes, or WrongExe: never a table that is not the one the server has."""
    def wrong(found):
        return WrongExe(f"{exe} is not the SkyrimVR.exe this build was made for.\n  Expected: Skyrim VR {VERSION}, as Steam installs it.\n  Found: {found}.\n"
                        "  Give the Skyrim VR folder (not Skyrim Special Edition's). If it is the right folder, let Steam repair it: right-click Skyrim VR, "
                        "Properties, Installed Files, Verify integrity.")
    try:
        with open(exe, "rb") as f:
            b = f.read()
    except OSError as e:
        raise WrongExe(f"{exe} cannot be read: {e.strerror}. Expected: SkyrimVR.exe of Skyrim VR {VERSION}.")
    if b[:2] != b"MZ":
        raise wrong("a file that is not a Windows program")
    v = exe_version(b)
    is_v = f"a program of version {v}" if v else "a program with no version number"
    try:
        lines = read(exe)
    except (struct.error, TypeError, ValueError):   # (no such address in the file, or it ends early)
        raise wrong(f"{is_v}, with no script function table where {VERSION} has it")
    if len(lines) != COUNT:
        raise wrong(f"{is_v}, with {len(lines)} script functions where {VERSION} has {COUNT}")
    if not all(l.isascii() and l.isprintable() for l in lines):
        raise wrong(f"{is_v}, whose script function names are not readable text")
    if hashlib.sha256(text(lines)).hexdigest() != SHA256:
        raise wrong(f"{is_v}, whose script function table differs from {VERSION}'s")
    return text(lines)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", default=str(Path.home() / "git/skyrimvr/.re-targets/skyrimvr-1.4.15-steamless/SkyrimVR.exe"))
    ap.add_argument("--out", default=str(ROOT / "server-rs/sk-sim/src/ai/condition_functions.txt"))
    ap.add_argument("--check", action="store_true")
    a = ap.parse_args()
    if a.check:
        try:
            got = checked(a.exe)
        except WrongExe as e:
            sys.exit(f"condition_functions: {e}")
        if not Path(a.out).is_file():   # (the server archive: there is no committed file)
            print(f"same: {COUNT} functions, sha256 {SHA256} (no committed file here to compare with)")
            return
        old, lines = Path(a.out).read_text().splitlines(), got.decode("latin1").splitlines()
        print("same" if old == lines else f"differs: {len(old)} committed, {len(lines)} read")
        sys.exit(0 if old == lines else 1)
    lines = read(a.exe)
    Path(a.out).write_bytes(text(lines))
    print(f"{len(lines)} functions -> {a.out}")


@functools.lru_cache(maxsize=None)
def names():
    """index -> name (for the tools): from the table prepare_data.py read from the host's exe (SK_CONDITION_TABLE), else the committed file."""
    p = os.environ.get("SK_CONDITION_TABLE") or ROOT / "server-rs/sk-sim/src/ai/condition_functions.txt"
    return {int(l.split()[0]): l.split()[1] for l in Path(p).read_text().splitlines() if l.strip()}


if __name__ == "__main__":
    main()
