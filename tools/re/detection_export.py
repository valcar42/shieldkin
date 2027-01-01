#!/usr/bin/env python3
"""What the server's detection reads from the data beyond world.txt (server-rs/sk-sim/src/ai/autocalc.rs and
detection.rs; docs/re/AI.md 11.7, 11.8): auto-calculated NPC stats, interior cell lighting and imagespaces.

  detection_export.py <Data dir> --out <detection.txt> [--plugins Skyrim.esm,...]

Writes (form ids in load order; the last plugin to define a record wins):
  NS <npc> acbs=<24 bytes hex> class=<form> race=<form> template=<form|00000000> dnam=<hex|-> lvln=<0|1>
     (DNAM: 18 skill values, 18 skill offsets, health, magicka, stamina u16; lvln=1 when the template is a leveled
     character, resolved per reference at spawn)
  CL <class> skills=<18 weights, AV 6..23> hms=<health>,<magicka>,<stamina>
  RS <race> boosts=<av>:<bonus>,... (7 pairs, AV 255 unused) start=<health>,<magicka>,<stamina>
  CX <cell> flags=<DATA hex> xcll=<92 bytes hex|-> ltmp=<form|00000000> xcim=<form|00000000>   (interior cells)
  LT <lighting template> data=<DATA hex>                (LGTM: the same layout as XCLL's first fields)
  IM <imagespace> hnam=<9 floats>                       (IMGS HNAM: eye adapt speed, bloom blur radius, bloom threshold,
                                                         bloom scale, receive bloom threshold, white, sunlight scale,
                                                         sky scale, eye adapt strength)
The output comes from the operator's own game files: it is never committed.
"""
import argparse, struct, sys, zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from quest_catalog import Plugin, subrecords  # noqa: E402

DEFAULT_PLUGINS = "Skyrim.esm,Update.esm,Dawnguard.esm,HearthFires.esm,Dragonborn.esm,SkyrimVR.esm"
WANT = {b"NPC_", b"CLAS", b"RACE", b"CELL", b"LGTM", b"IMGS", b"LVLN"}


def walk(pl, off, end, out):
    b = pl.buf
    while off < end:
        typ, size = b[off:off + 4], struct.unpack_from("<I", b, off + 4)[0]
        if typ == b"GRUP":
            walk(pl, off + 24, off + size, out)
            off += size
            continue
        flags, fid = struct.unpack_from("<II", b, off + 8)
        if typ in WANT:
            data = b[off + 24:off + 24 + size]
            if flags & 0x40000:
                data = zlib.decompress(data[4:])
            out[(typ, pl.runtime_id(fid))] = (pl, data)
        off += 24 + size


def lines(records):
    out = []
    for (typ, form), (pl, data) in sorted(records.items(), key=lambda kv: (kv[0][0], kv[0][1])):
        subs = {}
        for st, d in subrecords(data):
            subs.setdefault(st, d)
        f = f"{form:08X}"
        rid = lambda st: f"{pl.runtime_id(struct.unpack_from('<I', subs[st])[0]):08X}" if st in subs and len(subs[st]) >= 4 else "00000000"
        if typ == b"LVLN":
            continue
        if typ == b"NPC_" and b"ACBS" in subs:
            dnam = subs[b"DNAM"][:42].hex() if b"DNAM" in subs else "-"
            t = rid(b"TPLT")
            lv = int((b"LVLN", int(t, 16)) in records)
            out.append(f"NS {f} acbs={subs[b'ACBS'][:24].hex()} class={rid(b'CNAM')} race={rid(b'RNAM')} template={t} dnam={dnam} lvln={lv}")
        elif typ == b"CLAS" and b"DATA" in subs and len(subs[b"DATA"]) >= 35:
            d = subs[b"DATA"]
            # unknown u32, teaches i8, max training u8, 18 skill weights, bleedout f32, voice points u32, h, m, s weights, flags
            weights = list(d[6:24])
            hms = list(d[32:35])
            out.append(f"CL {f} skills={','.join(map(str, weights))} hms={','.join(map(str, hms))}")
        elif typ == b"RACE" and b"DATA" in subs and len(subs[b"DATA"]) >= 48:
            d = subs[b"DATA"]
            boosts = ",".join(f"{d[2 * i]}:{struct.unpack_from('<b', d, 2 * i + 1)[0]}" for i in range(7))
            h, m, s = struct.unpack_from("<fff", d, 36)
            out.append(f"RS {f} boosts={boosts} start={h:g},{m:g},{s:g}")
        elif typ == b"CELL" and b"DATA" in subs and subs[b"DATA"] and subs[b"DATA"][0] & 1:
            x = subs.get(b"XCLL")
            out.append(f"CX {f} flags={subs[b'DATA'].hex()} xcll={x.hex() if x else '-'} ltmp={rid(b'LTMP')} xcim={rid(b'XCIM')}")
        elif typ == b"LGTM" and b"DATA" in subs:
            out.append(f"LT {f} data={subs[b'DATA'].hex()}")
        elif typ == b"IMGS" and b"HNAM" in subs and len(subs[b"HNAM"]) >= 36:
            out.append(f"IM {f} hnam={','.join(f'{v:g}' for v in struct.unpack_from('<9f', subs[b'HNAM']))}")
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("data")
    ap.add_argument("--out", required=True)
    ap.add_argument("--plugins", default=DEFAULT_PLUGINS)
    a = ap.parse_args()
    order = [n for n in a.plugins.split(",") if (Path(a.data) / n).exists()]
    records = {}
    for i, name in enumerate(order):
        pl = Plugin(Path(a.data) / name, i, order)
        walk(pl, pl.records_off, len(pl.buf), records)
    out = lines(records)
    Path(a.out).write_text("\n".join(out) + "\n")
    print(f"{len(out)} lines -> {a.out}")


if __name__ == "__main__":
    main()
