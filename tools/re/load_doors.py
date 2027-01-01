#!/usr/bin/env python3
"""Every placed reference with a teleport (XTEL: a load door) and where it leads, plus its lock, for the bot
simulator's checkpoint generator (tools/train/checkpoints.py): which door takes you into which cell.

  load_doors.py <Data dir> --out load-doors.json [--plugins Skyrim.esm,...]

-> {"doors": {ref: {"cell", "base", "pos", "rot", "dest": ref, "dest_pos": [x, y, z], "dest_rot": [...], "lock": level|null,
   "key": form|null, "flags"}}} (hex form ids, load-order resolved like world.txt). Ids and numbers only.
"""
import argparse
import json
import struct
import sys
import zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from quest_catalog import Plugin, subrecords  # noqa: E402


def u32(d, o=0):
    return struct.unpack_from("<I", d, o)[0]


def scan(pl, out):
    rid = lambda v: f"{pl.runtime_id(v):08X}"
    b = pl.buf
    stack = [(pl.records_off, len(b), None)]
    while stack:
        off, end, cell = stack.pop()
        while off < end:
            typ, size = b[off:off + 4], u32(b, off + 4)
            if typ == b"GRUP":
                label, gtype = u32(b, off + 8), struct.unpack_from("<i", b, off + 12)[0]
                c = rid(label) if gtype in (6, 8, 9, 10) else cell
                stack.append((off + size, end, cell))  # (the rest of this level)
                off, end, cell = off + 24, off + size, c
                continue
            flags, fid = u32(b, off + 8), u32(b, off + 12)
            if typ == b"REFR":
                data = b[off + 24:off + 24 + size]
                if flags & 0x40000:
                    data = zlib.decompress(data[4:])
                r = None
                for st, d in subrecords(data):
                    if st == b"XTEL" and len(d) >= 4:
                        r = r or {}
                        r["dest"] = rid(u32(d))
                        if len(d) >= 28:
                            v = struct.unpack_from("<6f", d, 4)
                            r["dest_pos"], r["dest_rot"] = [round(x, 1) for x in v[:3]], [round(x, 4) for x in v[3:]]
                if r is not None:
                    r["cell"], r["flags"] = cell, flags
                    for st, d in subrecords(data):
                        if st == b"NAME":
                            r["base"] = rid(u32(d))
                        elif st == b"DATA" and len(d) >= 24:
                            v = struct.unpack_from("<6f", d, 0)
                            r["pos"], r["rot"] = [round(x, 1) for x in v[:3]], [round(x, 4) for x in v[3:]]
                        elif st == b"XLOC" and len(d) >= 9:
                            r["lock"] = d[0]
                            r["key"] = rid(u32(d, 4)) if u32(d, 4) else None
                    out[rid(fid)] = r
            off += 24 + size


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("data")
    ap.add_argument("--out", required=True)
    ap.add_argument("--plugins", default="Skyrim.esm,Update.esm,Dawnguard.esm,HearthFires.esm,Dragonborn.esm,SkyrimVR.esm")
    a = ap.parse_args()
    order = [n for n in a.plugins.split(",") if (Path(a.data) / n).exists()]
    out = {}
    for i, name in enumerate(order):
        scan(Plugin(Path(a.data) / name, i, order), out)
    if a.out.endswith(".txt"):
        # (the server's text form, load_doors.txt: `LD <door> <cell> <x> <y> <z> <dest door> <dest x> <dest y> <dest z>`, where the door
        # stands and where it puts you: the scenes' walks across load doors, sk-papyrus model.rs `walk_length`)
        lines = [f"LD {f} {r['cell']} {' '.join(f'{v:g}' for v in r['pos'])} {r['dest']} {' '.join(f'{v:g}' for v in r['dest_pos'])}"
                 for f, r in sorted(out.items()) if r.get("pos") and r.get("dest_pos") and r.get("cell")]
        Path(a.out).write_text("\n".join(lines) + "\n")
    else:
        Path(a.out).write_text(json.dumps({"doors": out}))
    print(f"{len(out)} load doors -> {a.out}")


if __name__ == "__main__":
    main()
