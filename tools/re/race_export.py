#!/usr/bin/env python3
"""The races the sim's ragdolls need (docs/re/RAGDOLL.md; sk-sim races.rs): per race its skeleton (the male skeleton model,
RACE ANAM after MNAM), base mass (DATA, the Mass actor value's base) and flags (DATA: kImmobile bit 9, kNoKnockdowns bit 22),
and per NPC base its race (NPC_ RNAM, through TPLT while ACBS's template flags take traits from the template; a leveled
list template takes its first entry).

    race_export.py <out races.txt> <plugin.esm>...      (in load order: a later plugin's record overrides an earlier one)

Lines:  R <race hex> <edid> mass=<f> flags=<hex> skel=<path, lower case, forward slashes>
        N <npc base hex> <race hex>
Form ids are load-order ids (the plugin's index in the given order, as the game numbers them)."""
import struct
import sys
import zlib


def records(path, idx, want):
    buf = open(path, "rb").read()
    # master list of this plugin, to map its form ids to load order
    hdr_size = struct.unpack_from("<I", buf, 4)[0]
    hdr = buf[24:24 + hdr_size]
    masters, p = [], 0
    while p + 6 <= len(hdr):
        st, sz = hdr[p:p + 4], struct.unpack_from("<H", hdr, p + 4)[0]
        if st == b"MAST":
            masters.append(hdr[p + 6:p + 6 + sz - 1].decode("latin-1").lower())
        p += 6 + sz
    yield ("MASTERS", masters, None)

    def walk(off, end):
        while off < end:
            typ = buf[off:off + 4]
            size = struct.unpack_from("<I", buf, off + 4)[0]
            if typ == b"GRUP":
                yield from walk(off + 24, off + size)
                off += size
                continue
            flags, fid = struct.unpack_from("<II", buf, off + 8)
            if typ in want:
                data = buf[off + 24:off + 24 + size]
                if flags & 0x40000:
                    data = zlib.decompress(data[4:])
                subs, q = [], 0
                while q + 6 <= len(data):
                    st, sz = data[q:q + 4], struct.unpack_from("<H", data, q + 4)[0]
                    subs.append((st, data[q + 6:q + 6 + sz]))
                    q += 6 + sz
                yield (typ.decode(), fid, subs)
            off += 24 + size
    yield from walk(24 + hdr_size, len(buf))


def main():
    out, plugins = sys.argv[1], sys.argv[2:]
    order = [p.replace("\\", "/").split("/")[-1].lower() for p in plugins]
    races, npcs, lvln = {}, {}, {}
    for idx, path in enumerate(plugins):
        masters = []

        def lo(fid):
            m = fid >> 24
            name = masters[m] if m < len(masters) else order[idx]
            return (order.index(name) << 24) | (fid & 0xFFFFFF) if name in order else fid

        for typ, fid, subs in records(path, idx, {b"RACE", b"NPC_", b"LVLN"}):
            if typ == "MASTERS":
                masters = fid
                continue
            fid = lo(fid)
            if typ == "RACE":
                r = {"edid": "", "mass": 1.0, "flags": 0, "skel": ""}
                male = False
                for st, b in subs:
                    if st == b"EDID":
                        r["edid"] = b[:-1].decode("latin-1")
                    elif st == b"DATA" and len(b) >= 56:
                        r["flags"] = struct.unpack_from("<I", b, 32)[0]
                        r["mass"] = struct.unpack_from("<f", b, 52)[0]
                    elif st == b"MNAM" and len(b) == 0:
                        male = True
                    elif st == b"FNAM" and len(b) == 0:
                        male = False
                    elif st == b"ANAM" and male and not r["skel"]:
                        r["skel"] = b[:-1].decode("latin-1").replace("\\", "/").lower()
                races[fid] = r
            elif typ == "NPC_":
                n = {"race": 0, "tplt": 0, "tflags": 0}
                for st, b in subs:
                    if st == b"RNAM":
                        n["race"] = lo(struct.unpack_from("<I", b)[0])
                    elif st == b"TPLT":
                        n["tplt"] = lo(struct.unpack_from("<I", b)[0])
                    elif st == b"ACBS" and len(b) >= 20:
                        n["tflags"] = struct.unpack_from("<H", b, 18)[0]
                npcs[fid] = n
            elif typ == "LVLN":
                first = 0
                for st, b in subs:
                    if st == b"LVLO" and not first:
                        first = lo(struct.unpack_from("<I", b, 4)[0])
                lvln[fid] = first

    def race_of(fid, depth=0):
        if depth > 16:
            return 0
        if fid in lvln:
            return race_of(lvln[fid], depth + 1)
        n = npcs.get(fid)
        if not n:
            return 0
        if n["tplt"] and n["tflags"] & 1:  # traits from the template
            return race_of(n["tplt"], depth + 1) or n["race"]
        return n["race"]

    with open(out, "w") as f:
        f.write("# races.txt: tools/re/race_export.py over " + " ".join(order) + "\n")
        for fid in sorted(races):
            r = races[fid]
            f.write(f"R {fid:08X} {r['edid'] or '-'} mass={r['mass']:g} flags={r['flags']:08X} skel={r['skel'] or '-'}\n")
        for fid in sorted(npcs):
            r = race_of(fid)
            if r:
                f.write(f"N {fid:08X} {r:08X}\n")
    print(f"{len(races)} races, {sum(1 for x in npcs if race_of(x))} NPC bases with a race -> {out}")


if __name__ == "__main__":
    main()
