#!/usr/bin/env python3
"""Animation clip lengths from the game's HKX files (Havok 2010.2 packfiles, 64-bit, as Skyrim SE/VR ship them):
replication.md "Animation timing". Reads each file's __data__ section, finds the hkaAnimation objects through the
virtual fixups (each object's class name), and takes `duration` (hkaAnimation +0x14: after hkReferencedObject's 16
bytes and the animation type). Data, not rules: the clip is the behaviour graph's, the length is what it plays for.

    anim_export.py <out anims.txt> <Skyrim - Animations.bsa> [glob ...]      (default glob *getup*)

Lines:  A <path, lower case, forward slashes> duration=<seconds> class=<the animation's class>
"""
import fnmatch
import importlib.util
import struct
import sys
from pathlib import Path


def bsa_module():
    spec = importlib.util.spec_from_file_location("bsa", Path(__file__).with_name("bsa.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def sections(b):
    if b[:8] != bytes.fromhex("57e0e05710c0c010"):
        raise ValueError("not a Havok packfile")
    n = struct.unpack_from("<i", b, 0x14)[0]
    out = {}
    for i in range(n):
        o = 0x40 + i * 0x30
        name = b[o:o + 20].split(b"\0")[0].decode()
        start, local, glob, virt, exports, imports, end = struct.unpack_from("<7I", b, o + 20)
        out[name] = dict(start=start, local=local, glob=glob, virt=virt, exports=exports, imports=imports, end=end)
    return out


def durations(b):
    s = sections(b)
    cn, d = s["__classnames__"], s["__data__"]
    found = []
    p = d["start"] + d["virt"]
    end = d["start"] + d["exports"]
    while p + 12 <= end:
        obj, sec, name_off = struct.unpack_from("<III", b, p)
        p += 12
        if obj == 0xFFFFFFFF:
            continue
        name = b[cn["start"] + name_off:].split(b"\0")[0].decode()
        if name in ("hkaSplineCompressedAnimation", "hkaInterleavedUncompressedAnimation", "hkaDeltaCompressedAnimation", "hkaWaveletCompressedAnimation"):
            found.append((name, struct.unpack_from("<f", b, d["start"] + obj + 0x14)[0]))
    return found


def main():
    out, arc_path = sys.argv[1], sys.argv[2]
    globs = sys.argv[3:] or ["*getup*"]
    arc = bsa_module().BSA(arc_path)
    keys = sorted({k for g in globs for k in arc.glob(g) if k.lower().endswith(".hkx")})
    lines, bad = [], 0
    for k in keys:
        try:
            d = durations(arc.read(k))
        except Exception:
            bad += 1
            continue
        for cls, dur in d[:1]:
            lines.append(f"A {k.lower().replace(chr(92), '/')} duration={dur:g} class={cls}")
    Path(out).write_text("# anims.txt: tools/re/anim_export.py " + " ".join(globs) + "\n" + "\n".join(lines) + "\n")
    print(f"{len(lines)} clips, {bad} unreadable -> {out}")


if __name__ == "__main__":
    main()
