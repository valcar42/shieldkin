#!/usr/bin/env python3
"""Idles for the sim's Eat and UseIdleMarker procedures (docs/re/IDLES.md): the IDLE tree as idle selection walks it,
each idle's conditions, the IDLM idle markers, and Eat's default-food list.

    idle_export.py <out idles.txt> <anims.txt or -> [--events events.txt] <plugin.esm>...   (plugins in load order: a later
                                               record wins; events.txt: tools/re/behavior_export.py, the event-to-clip join)

Lines (form ids are load-order ids, hex):
  I <idle> <edid> parent=<idle|0> prev=<idle|0> flags=<hex> loop=<min>,<max> group=<n> delay=<n> graph=<behaviour hkx>
    event=<anim event|-> clip=<seconds|-> clipfile=<clip path|-> via=<graph|actor|name|->
                                               (clip: the length of the clip the event's state starts with, found in the
                                               idle's own behaviour graph (via=graph), another graph of the same actor
                                               (via=actor), or a clip file named like the event (via=name); IDLES.md)
  C <idle> <n> op=<hex> value=<float|form> func=<n> p1=<hex> p2=<hex> run=<n> ref=<hex> p3=<n>   (the idle's n-th CTDA)
  M <idlm> <edid> flags=<hex> timer=<seconds> idles=<idle>,<idle>,...    (IDLF: 0x02 run in sequence, 0x04 do once,
                                               0x08 ignored by sandbox, 0x10 ... as IDLES.md lists them)
  D <key> <form>                               (DOBJ: every default object; EPDF is Eat's default food list)
  F <flst> <edid> <entry form> <record type>   (each entry of a form list the D lines name, in order)
"""
import struct
import sys
import zlib
from pathlib import Path


def plugin(path, idx, order):
    buf = open(path, "rb").read()
    hsz = struct.unpack_from("<I", buf, 4)[0]
    hdr, masters, p = buf[24:24 + hsz], [], 0
    while p + 6 <= len(hdr):
        st, sz = hdr[p:p + 4], struct.unpack_from("<H", hdr, p + 4)[0]
        if st == b"MAST":
            masters.append(hdr[p + 6:p + 6 + sz - 1].decode("latin-1").lower())
        p += 6 + sz

    def lo(fid):
        m = fid >> 24
        name = masters[m] if m < len(masters) else order[idx]
        return (order.index(name) << 24) | (fid & 0xFFFFFF) if name in order else fid

    out = []

    def walk(off, end):
        while off < end:
            typ = buf[off:off + 4]
            size = struct.unpack_from("<I", buf, off + 4)[0]
            if typ == b"GRUP":
                walk(off + 24, off + size)
                off += size
                continue
            flags, fid = struct.unpack_from("<II", buf, off + 8)
            data = buf[off + 24:off + 24 + size]
            if typ in (b"IDLE", b"IDLM", b"DOBJ", b"FLST"):
                if flags & 0x40000:
                    data = zlib.decompress(data[4:])
                subs, q = [], 0
                while q + 6 <= len(data):
                    st, sz = data[q:q + 4], struct.unpack_from("<H", data, q + 4)[0]
                    subs.append((st, data[q + 6:q + 6 + sz]))
                    q += 6 + sz
                out.append((typ.decode(), lo(fid), subs))
            # every record's type, for the food list's entries
            types[lo(fid)] = typ.decode()
            off += 24 + size

    types = {}
    walk(24 + hsz, len(buf))
    return out, types, lo


def cstr(b):
    return b.split(b"\0")[0].decode("latin-1")


def main():
    out_path, anims_path, rest = sys.argv[1], sys.argv[2], sys.argv[3:]
    events_path = None
    if rest[:1] == ["--events"]:
        events_path, rest = rest[1], rest[2:]
    plugins = rest
    order = [p.replace("\\", "/").split("/")[-1].lower() for p in plugins]
    clips, by_path = {}, {}
    if anims_path != "-" and Path(anims_path).exists():
        for line in Path(anims_path).read_text().splitlines():
            if line.startswith("A "):
                path, _, tail = line[2:].partition(" duration=")
                clips[path.rsplit("/", 1)[-1][:-4]] = (tail.split()[0], path)
                by_path[path] = tail.split()[0]
    # (behaviour file, event) -> the start clip; actor root -> event -> [(behaviour file, start clip)]
    ev_first, ev_actor, starts = {}, {}, {}
    if events_path and Path(events_path).exists():
        for line in Path(events_path).read_text().splitlines():
            w = line.split(" ")
            if len(w) == 3 and w[0] == "S":
                starts[w[1]] = w[2]
            if len(w) >= 5 and w[0] == "E" and w[3].startswith("first=") and w[3] != "first=-":
                first = w[3][6:]
                ev_first[(w[1], w[2].lower())] = first
                ev_actor.setdefault(w[1].split("/behaviors/")[0], {}).setdefault(w[2].lower(), []).append((w[1], first))

    def resolve(f):
        """A start clip, following behaviour references (ref:<file>) to the referenced graph's own start."""
        for _ in range(8):
            if not f or not f.startswith("ref:"):
                return f
            f = starts.get(f[4:])
        return None

    def clip_of(graph, event):
        """(seconds, clip path, via) for an idle's event, or ('-', '-', '-')."""
        if event == "-":
            return "-", "-", "-"
        g = "meshes/" + graph if graph != "-" and not graph.startswith("meshes/") else graph
        e = event.lower()
        f = resolve(ev_first.get((g, e)))
        if f and f in by_path:
            return by_path[f], f, "graph"
        for _, f in sorted(ev_actor.get(g.split("/behaviors/")[0], {}).get(e, [])):
            f = resolve(f)
            if f in by_path:
                return by_path[f], f, "actor"
        if e in clips:
            return clips[e][0], clips[e][1], "name"
        return "-", "-", "-"
    idles, conds, markers, dobj, flsts, types = {}, {}, {}, {}, {}, {}
    for i, p in enumerate(plugins):
        recs, t, lo = plugin(p, i, order)
        types.update(t)
        for typ, fid, subs in recs:
            if typ == "IDLE":
                d = dict(edid="-", parent=0, prev=0, flags=0, loop=(0, 0), group=0, delay=0, graph="-", event="-")
                cs = []
                for st, b in subs:
                    if st == b"EDID":
                        d["edid"] = cstr(b)
                    elif st == b"CTDA" and len(b) >= 32:
                        op, val, func, p1, p2, run, ref, p3 = struct.unpack_from("<B3x4sH2xIIIIi", b)
                        is_form = (op & 0x04) != 0  # the comparison value is a global's form
                        v = f"{lo(struct.unpack('<I', val)[0]):08X}" if is_form else f"{struct.unpack('<f', val)[0]:g}"
                        cs.append(f"op={op:02X} value={v} func={func} p1={p1:08X} p2={p2:08X} run={run} ref={ref:08X} p3={p3}")
                    elif st == b"DNAM":
                        d["graph"] = cstr(b).replace("\\", "/").lower()
                    elif st == b"ENAM":
                        d["event"] = cstr(b) or "-"
                    elif st == b"ANAM" and len(b) >= 8:
                        a, pr = struct.unpack_from("<II", b)
                        d["parent"], d["prev"] = (lo(a) if a else 0), (lo(pr) if pr else 0)
                    elif st == b"DATA" and len(b) >= 6:
                        lmin, lmax, fl, grp, delay = struct.unpack_from("<BBBBH", b)
                        d.update(loop=(lmin, lmax), flags=fl, group=grp, delay=delay)
                idles[fid], conds[fid] = d, cs
            elif typ == "IDLM":
                m = dict(edid="-", flags=0, timer=0.0, idles=[])
                for st, b in subs:
                    if st == b"EDID":
                        m["edid"] = cstr(b)
                    elif st == b"IDLF" and b:
                        m["flags"] = b[0]
                    elif st == b"IDLT" and len(b) >= 4:
                        m["timer"] = struct.unpack_from("<f", b)[0]
                    elif st == b"IDLA":
                        m["idles"] = [lo(x) for x in struct.unpack_from(f"<{len(b) // 4}I", b)]
                markers[fid] = m
            elif typ == "DOBJ":
                for st, b in subs:
                    if st == b"DNAM":
                        for k in range(0, len(b) - 7, 8):
                            key, form = b[k:k + 4].decode("latin-1"), struct.unpack_from("<I", b, k + 4)[0]
                            dobj[key] = lo(form) if form else 0
            elif typ == "FLST":
                e = dict(edid="-", entries=[])
                for st, b in subs:
                    if st == b"EDID":
                        e["edid"] = cstr(b)
                    elif st == b"LNAM" and len(b) >= 4:
                        e["entries"].append(lo(struct.unpack_from("<I", b)[0]))
                flsts[fid] = e
    def graph_of(fid):
        """An idle with no behaviour graph of its own plays in its nearest ancestor's (none at all: the character's)."""
        seen = set()
        while fid in idles and fid not in seen:
            seen.add(fid)
            if idles[fid]["graph"] != "-":
                return idles[fid]["graph"]
            fid = idles[fid]["parent"]
        return "actors/character/behaviors/0_master.hkx"

    lines = ["# idles.txt: tools/re/idle_export.py over " + " ".join(order)]
    for fid in sorted(idles):
        d = idles[fid]
        clip, clipfile, via = clip_of(graph_of(fid), d["event"])
        lines.append(f"I {fid:08X} {d['edid']} parent={d['parent']:08X} prev={d['prev']:08X} flags={d['flags']:02X} loop={d['loop'][0]},{d['loop'][1]} group={d['group']} delay={d['delay']} graph={d['graph']} event={d['event']} clip={clip} clipfile={clipfile} via={via}")
        for n, c in enumerate(conds[fid]):
            lines.append(f"C {fid:08X} {n} {c}")
    for fid in sorted(markers):
        m = markers[fid]
        lines.append(f"M {fid:08X} {m['edid']} flags={m['flags']:02X} timer={m['timer']:g} idles={','.join(f'{x:08X}' for x in m['idles'])}")
    for key in sorted(dobj):
        lines.append(f"D {key} {dobj[key]:08X}")
        f = flsts.get(dobj[key])
        if f:
            for e in f["entries"]:
                lines.append(f"F {dobj[key]:08X} {f['edid']} {e:08X} {types.get(e, '-')}")
    Path(out_path).write_text("\n".join(lines) + "\n")
    vias = [l.rsplit("via=", 1)[1] for l in lines if l.startswith("I ")]
    print(f"clips: {vias.count('graph')} by the idle's graph, {vias.count('actor')} by the actor's other graphs, {vias.count('name')} by name, {sum(1 for l in lines if l.startswith('I ') and ' event=- ' not in l and l.endswith('via=-'))} with an event and no clip")
    print(f"{len(idles)} idles, {sum(len(c) for c in conds.values())} conditions, {len(markers)} idle markers, {len(dobj)} default objects -> {out_path}")


if __name__ == "__main__":
    main()
