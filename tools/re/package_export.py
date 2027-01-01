#!/usr/bin/env python3
"""Export AI package data (PACK records and each NPC's package list) as a plain text file the Rust
server's deterministic sim loads (it runs NPCs' packages, only what Skyrim itself does).

Generated on the player's/server's machine from their own game files; never committed.
  package_export.py <Data dir> --out packages.txt [--plugins Skyrim.esm,Update.esm,...]
  package_export.py <Data dir> --check            print Orgnar's and Delphine's packages from the real data

Line format (form ids are load-order ids, 8 hex digits; later plugins override earlier records):
  O <index> <plugin>                  the load order the form ids were resolved with
  N <npc> <pack> <pack> ...           an NPC's packages (NPC_ PKID, in order; the first that is valid wins)
  ND <npc> <pack>                     the NPC's default package list (NPC_ DPLT, a form list)
  P <pack> <edid> type=<n> flags=<hex> template=<form|0> sched=<month>,<dow>,<date>,<hour>,<minute>,<duration min>
      loc=<type>,<value hex>,<radius> target=<type>,<value hex>,<count>
      PKDT type byte and general flags (u32); PKCU template package; PSDT (-1 = any; date 0 = any);
      PLDT (type 0 near reference, 1 in cell, 2 near package start, 3 near editor location, 4 object id,
      5 object type, 6 near linked ref, 7 at package location, 8 alias; value is hex: a form id for types 0, 1, 4);
      PTDA (type 0 specific ref, 1 object id, 2 object type, 3 linked ref, 4 ref alias, 6 self; value is a
      form id for types 0, 1).
      A missing subrecord is `-`.  A second location (PLD2) adds ` loc2=...`, more PTDA add ` target2=...`.
      ` iflags=<hex>`: PKDT's interrupt flags (u16 at +8: 0x1 hellos to the player, 0x2 random conversations, ...,
      0x200 world interactions), last on the line (optional: a reader skips what it doesn't know).
      ` speed=<n>`: the package's preferred speed (PKDT byte 6: 0 walk, 1 jog, 2 run, 3 fast walk), only when its flag
      0x2000 ("use the package's speed") is set; after iflags. The engine reads it at +0x2B of the package
      (0x140437BD0 -> 0x140645290: 1 -> movement flag 0x1000, 2 -> 0x80 run, 3 -> 0x2000, else 0x40 walk).
  C <pack> <CTDA hex>                 one condition of the package: the 32 CTDA bytes with every form id remapped to
                                      the load order (the global of a "use global" value, parameters 1 and 2 when they
                                      are form ids, and the reference of run-on "Reference"), so the server's condition
                                      engine reads load-order ids like every other line.  A parameter is taken as a form
                                      id when its high byte is one of the plugin's master indices or its own
                                      (quest_catalog.Plugin.runtime_param); parameter 1 of an alias condition is an
                                      alias index and is kept
  I <pack> <id> <Type> <value>        one data input, in file order.  <id> is the input id (the UNAM at the same
                                      position, 2 hex digits; `--` when the record lists none).  <Type> is the input's
                                      ANAM name (Location, SingleRef, TargetSelector, ObjectList, Bool, Int, Float, Topic...).
                                      <value>: b0|b1 (Bool), i<n> (Int), f<x> (Float), loc=<type>,<value hex>,<radius>
                                      (Location, PLDT), tgt=<type>,<value hex>,<count> (SingleRef/TargetSelector, PTDA),
                                      n<count> (ObjectList), x<hex> (anything else), `-` (none)
  D <pack> <id> <name>                (template) the editor name of an input id (UNAM + BNAM)
  T <pack> <idx> <parent> <kind> <a> <b> [p=<id,id,...>]
                                      (template) one node of the procedure tree in pre-order; <parent> is the parent's idx
                                      (-1 for the root).  kind Sequence|Simultaneous|Stacked|Random: <a> child count,
                                      <b> PRCB flags (Sequence bit 0 = repeat; Simultaneous bit 1 = wait for all);
                                      kind Procedure: <a> the procedure name (PNAM), <b> FNAM flags (bit 0 = success
                                      completes the package), p= the PKC2 input ids (hex, ff = unused) in the
                                      procedure's own parameter order
  TF <pack> <idx> <PFO2|PFOR> <hex>  (r849) the node's package-flag overrides, as the record has them
  TC <pack> <idx> <CTDA hex>          one condition of tree node <idx> (CITC), remapped like `C`
  (a `C` or `TC` line ends with ` s1=<text>` / ` s2=<text>` when the condition has a string parameter, CIS1 / CIS2,
  e.g. GetVMQuestVariable's variable name; space, % and non-printable bytes as %XX.  `C` lines are the package's own
  conditions only: the CTDAs before the first ANAM, not the procedure tree's)
How the engine reads these (docs/re/AI.md): a package with a template fills the template's inputs by id; the tree's p= ids
look the inputs up by id, not by position.  A package that is itself a template carries the tree.
Gaps: topic data (PDTO) and the entry points (POBA/POEA/POCA) are not exported; the idle lists are not exported.
"""
import argparse, struct, sys, zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from quest_catalog import Plugin, subrecords  # noqa: E402

DEFAULT_PLUGINS = "Skyrim.esm,Update.esm,Dawnguard.esm,HearthFires.esm,Dragonborn.esm,SkyrimVR.esm"


def export(order, data_dir):
    npcs, packs = {}, {}
    for i, name in enumerate(order):
        path = Path(data_dir) / name
        if not path.exists():
            continue
        pl = Plugin(path, i, order)
        rid, b = pl.runtime_id, pl.buf
        u32 = lambda d, o=0: struct.unpack_from("<I", d, o)[0]

        def walk(off, end):
            while off < end:
                typ, size = b[off:off + 4], u32(b, off + 4)
                if typ == b"GRUP":
                    walk(off + 24, off + size)
                    off += size
                    continue
                flags, fid = u32(b, off + 8), u32(b, off + 12)
                data = b[off + 24:off + 24 + size]
                off += 24 + size
                if typ not in (b"NPC_", b"PACK"):
                    continue
                if flags & 0x40000:
                    data = zlib.decompress(data[4:])
                form = rid(fid)
                if typ == b"NPC_":
                    npcs[form] = ([rid(u32(d)) for st, d in subrecords(data) if st == b"PKID" and len(d) >= 4],
                                  next((rid(u32(d)) for st, d in subrecords(data) if st == b"DPLT" and len(d) >= 4), 0))
                else:
                    packs[form] = pack_record(data, rid, pl)

        walk(pl.records_off, len(b))
    return {"order": [n for n in order if (Path(data_dir) / n).exists()], "npcs": npcs, "packs": packs}


BRANCHES = (b"Sequence", b"Simultaneous", b"Stacked", b"Random")
IGNORED_IN_NODE = (b"CIS1", b"CIS2")


def input_value(typ, st, d, rid):
    """One data input's value, as the text written on an `I` line."""
    if st == b"PLDT" and len(d) >= 12:
        t, v, r = struct.unpack_from("<iIi", d, 0)
        return f"loc={t},{rid(v) if t in (0, 1, 4) else v:X},{r}"
    if st == b"PTDA" and len(d) >= 12:
        t, v, n = struct.unpack_from("<iIi", d, 0)
        return f"tgt={t},{rid(v) if t in (0, 1) else v:X},{n}"
    if st == b"CNAM":
        if typ == "Bool" and d:
            return f"b{d[0]}"
        if typ == "Int" and len(d) >= 4:
            return f"i{struct.unpack_from('<i', d, 0)[0]}"
        if typ == "Float" and len(d) >= 4:
            return f"f{struct.unpack_from('<f', d, 0)[0]:g}"
        if typ == "ObjectList" and len(d) >= 4:
            return f"n{struct.unpack_from('<I', d, 0)[0]}"
        return "x" + d.hex()
    return "-"


def remap_ctda(d, pl):
    """A CTDA's bytes with its form ids in load order (layout: op/flags u8, 3 pad, value f32|global u32, function u16,
    2 pad, param1 u32, param2 u32, run-on u32, reference u32, param3 i32)."""
    if pl is None or len(d) < 32:
        return d.hex()
    b = bytearray(d)
    opflags = b[0]
    if opflags & 0x04:  # value is a GLOB
        struct.pack_into("<I", b, 4, pl.runtime_id(struct.unpack_from("<I", b, 4)[0]))
    p1, p2, run_on, ref = struct.unpack_from("<IIII", b, 12)
    if not opflags & 0x02:
        p1 = pl.runtime_param(p1)
    p2 = pl.runtime_param(p2)
    if run_on == 2 and ref:
        ref = pl.runtime_id(ref)
    struct.pack_into("<IIII", b, 12, p1, p2, run_on, ref)
    return bytes(b).hex()


def decode_graph(subs, rid, pl=None):
    """(inputs, defs, tree) of a PACK from its subrecords: the data inputs and their ids, the editor names of the ids, and the
    procedure tree (nodes in pre-order: {idx, parent, kind, a, b, params, conds})."""
    inputs, ids, defs, tree = [], [], [], []
    tree_at = None

    def node(i, parent):
        kind = subs[i][1].rstrip(b"\0")
        i += 1
        conds = []
        if i < len(subs) and subs[i][0] == b"CITC":
            n = struct.unpack_from("<I", subs[i][1], 0)[0]
            i += 1
            while i < len(subs) and (subs[i][0] in (b"CIS1", b"CIS2") or (len(conds) < n and subs[i][0] == b"CTDA")):
                if subs[i][0] == b"CTDA":
                    conds.append(remap_ctda(subs[i][1], pl))
                elif conds:
                    conds[-1] += cis_token(subs[i][0], subs[i][1])
                i += 1
        me = {"idx": len(tree), "parent": parent, "kind": kind.decode("latin1"), "a": 0, "b": 0, "params": [], "conds": conds}
        tree.append(me)
        if kind in BRANCHES:
            count = flags = 0
            if i < len(subs) and subs[i][0] == b"PRCB" and len(subs[i][1]) >= 8:
                count, flags = struct.unpack_from("<II", subs[i][1], 0)
                i += 1
            me["a"], me["b"] = count, flags
            for _ in range(count):
                if i >= len(subs) or subs[i][0] != b"ANAM":
                    break
                i = node(i, me["idx"])
        else:
            # (r849) PFO2 / PFOR: a node's own package-flag overrides (a travelling guard's speed). They stood between two nodes and ended
            # the parse there: the rest of the tree was lost (DefaultMasterPackageTemplate 0003EAB8 kept 4 of its 13 nodes, and with it
            # the Patrol, Guard and Sandbox of every NPC with no package of its own).
            while i < len(subs) and subs[i][0] in (b"PNAM", b"FNAM", b"PKC2", b"CIS1", b"CIS2", b"PFO2", b"PFOR"):
                st, d = subs[i]
                if st == b"PNAM":
                    me["a"] = d.rstrip(b"\0").decode("latin1")
                elif st == b"FNAM" and len(d) >= 4:
                    me["b"] = struct.unpack_from("<I", d, 0)[0]
                elif st == b"PKC2" and d:
                    me["params"].append(d[0])
                elif st in (b"PFO2", b"PFOR") and d:
                    me.setdefault("flags", []).append((st.decode(), d.hex()))
                i += 1
        return i

    i = 0
    while i < len(subs):
        st, d = subs[i]
        name = d.rstrip(b"\0")
        if st == b"ANAM" and (name == b"Procedure" or name in BRANCHES):
            if tree_at is None:
                tree_at = i
                i = node(i, -1)
                continue
        elif st == b"ANAM" and tree_at is None:
            typ = name.decode("latin1")
            val = "-"
            if i + 1 < len(subs) and subs[i + 1][0] in (b"CNAM", b"PLDT", b"PTDA"):
                val = input_value(typ, subs[i + 1][0], subs[i + 1][1], rid)
                i += 1
            inputs.append((typ, val))
        elif st == b"UNAM" and d:
            if i + 1 < len(subs) and subs[i + 1][0] == b"BNAM":
                defs.append((d[0], subs[i + 1][1].rstrip(b"\0").decode("latin1")))
            elif tree_at is None:
                ids.append(d[0])
        i += 1
    return [(ids[k] if k < len(ids) else None, t, v) for k, (t, v) in enumerate(inputs)], defs, tree


def cis_token(st, d):
    """A condition's string parameter (CIS1 = parameter 1, CIS2 = parameter 2, e.g. GetVMQuestVariable's "::Var_var"),
    as ` s1=<text>` / ` s2=<text>` with space, % and non-printable bytes as %XX."""
    s = d.rstrip(b"\0")
    enc = "".join(chr(c) if 0x21 <= c < 0x7F and c != 0x25 else f"%{c:02X}" for c in s)
    return f" {'s1' if st == b'CIS1' else 's2'}={enc}"


def pack_record(data, rid, pl=None):
    p = {"edid": "-", "type": None, "flags": None, "iflags": None, "template": 0, "sched": None, "locs": [], "targets": [], "conds": []}
    p["inputs"], p["defs"], p["tree"] = decode_graph(list(subrecords(data)), rid, pl)
    in_tree = False  # the package's own conditions come before the first ANAM (data inputs, then the procedure tree)
    for st, d in subrecords(data):
        if st == b"ANAM":
            in_tree = True
        if st == b"EDID":
            p["edid"] = d.rstrip(b"\0").decode("latin1") or "-"
        elif st == b"PKDT" and len(d) >= 5:
            p["flags"], p["type"] = struct.unpack_from("<I", d, 0)[0], d[4]
            if len(d) >= 7:
                p["speed"] = d[6]  # the preferred speed byte (used when flags & 0x2000)
            if len(d) >= 10:
                p["iflags"] = struct.unpack_from("<H", d, 8)[0]  # the interrupt flags (0x200 world interactions: GetAllowWorldInteractions)
        elif st == b"PKCU" and len(d) >= 8:
            p["template"] = rid(struct.unpack_from("<I", d, 4)[0])
        elif st == b"PSDT" and len(d) >= 12:
            mo, dow, date, hour, minute = struct.unpack_from("<bbBbb", d, 0)
            p["sched"] = (mo, dow, date, hour, minute, struct.unpack_from("<i", d, 8)[0])
        elif st in (b"PLDT", b"PLD2") and len(d) >= 12:
            t, v, r = struct.unpack_from("<iIi", d, 0)
            if t in (0, 1, 4):  # the union is a form id
                v = rid(v)
            p["locs"].append((t, v, r))
        elif st == b"PTDA" and len(d) >= 12:
            t, v, n = struct.unpack_from("<iIi", d, 0)
            if t in (0, 1):
                v = rid(v)
            p["targets"].append((t, v, n))
        elif st == b"CTDA" and not in_tree:
            p["conds"].append(remap_ctda(d, pl))
        elif st in (b"CIS1", b"CIS2") and not in_tree and p["conds"]:
            p["conds"][-1] += cis_token(st, d)
    return p


def pack_line(form, p):
    def triple(x):
        return "-" if x is None else f"{x[0]},{x[1]:X},{x[2]}"
    sched = "-" if p["sched"] is None else ",".join(str(v) for v in p["sched"])
    line = (f"P {form:08X} {p['edid']} type={'-' if p['type'] is None else p['type']} "
            f"flags={'-' if p['flags'] is None else format(p['flags'], 'X')} template={p['template']:08X} sched={sched} "
            f"loc={triple(p['locs'][0] if p['locs'] else None)} target={triple(p['targets'][0] if p['targets'] else None)}")
    if len(p["locs"]) > 1:
        line += f" loc2={triple(p['locs'][1])}"
    for k, t in enumerate(p["targets"][1:], 2):
        line += f" target{k}={triple(t)}"
    if p.get("iflags") is not None:
        line += f" iflags={p['iflags']:X}"
    if p.get("speed") is not None and (p.get("flags") or 0) & 0x2000:
        line += f" speed={p['speed']}"
    return line


def lines(ex):
    out = [f"O {i} {n}" for i, n in enumerate(ex["order"])]
    for npc, (pk, dflt) in sorted(ex["npcs"].items()):
        if pk:
            out.append(f"N {npc:08X} " + " ".join(f"{x:08X}" for x in pk))
        if dflt:
            out.append(f"ND {npc:08X} {dflt:08X}")
    for form, p in sorted(ex["packs"].items()):
        out.append(pack_line(form, p))
        out += [f"C {form:08X} {c}" for c in p["conds"]]
        out += graph_lines(form, p)
    return out


def graph_lines(form, p):
    """The `I`, `D`, `T` and `TC` lines of a package (data inputs, input names, procedure tree)."""
    out = []
    for pid, typ, val in p.get("inputs", []):
        out.append(f"I {form:08X} {'--' if pid is None else format(pid, '02X')} {typ} {val}")
    for pid, name in p.get("defs", []):
        out.append(f"D {form:08X} {pid:02X} {name}")
    for n in p.get("tree", []):
        a = n["a"] if n["kind"] in [b.decode() for b in BRANCHES] else (n["a"] or "-")
        line = f"T {form:08X} {n['idx']} {n['parent']} {n['kind']} {a} {n['b']}"
        if n["kind"] == "Procedure":
            line += " p=" + ",".join(f"{x:02X}" for x in n["params"])
        out.append(line)
        out += [f"TC {form:08X} {n['idx']} {c}" for c in n["conds"]]
        out += [f"TF {form:08X} {n['idx']} {st} {h}" for st, h in n.get("flags", [])]
    return out


def write(ex, out):
    text = "\n".join(lines(ex)) + "\n"
    Path(out).write_text(text)
    nc = sum(len(p["conds"]) for p in ex["packs"].values())
    print(f"{sum(1 for v in ex['npcs'].values() if v[0])} NPCs with packages, {len(ex['packs'])} packages, {nc} conditions -> {out}")


CHECK = {0x13479: "Orgnar", 0x13478: "Delphine"}
# the packages --check prints in full (inputs, and the tree of their template): the inn's sandbox, sleep and eat packages
INN_PACKS = {0xB0D13, 0x2C746, 0x2C812, 0x996E2, 0x996E3}


def check(ex):
    shown = set()
    for npc, name in CHECK.items():
        pk, dflt = ex["npcs"].get(npc, ([], 0))
        print(f"{name} {npc:08X}: {len(pk)} packages, default {dflt:08X}")
        for f in pk:
            print("  " + (pack_line(f, ex["packs"][f]) if f in ex["packs"] else f"P {f:08X} MISSING"))
            for c in ex["packs"].get(f, {"conds": []})["conds"]:
                print(f"    C {c}")
            if f in INN_PACKS:
                for l in graph_lines(f, ex["packs"][f]):
                    print("    " + l)
                t = ex["packs"][f]["template"]
                if t in ex["packs"] and t not in shown:
                    shown.add(t)
                    print("  " + pack_line(t, ex["packs"][t]))
                    for l in graph_lines(t, ex["packs"][t]):
                        print("    " + l)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("data")
    ap.add_argument("--out")
    ap.add_argument("--check", action="store_true", help="print Orgnar's and Delphine's packages")
    ap.add_argument("--plugins", default=DEFAULT_PLUGINS)
    a = ap.parse_args()
    ex = export([n for n in a.plugins.split(",") if (Path(a.data) / n).exists()], a.data)
    if a.out:
        write(ex, a.out)
    if a.check or not a.out:
        check(ex)


if __name__ == "__main__":
    main()
