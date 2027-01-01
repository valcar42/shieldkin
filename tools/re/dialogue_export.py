#!/usr/bin/env python3
"""Export dialogue data (QUST dialogue conditions, DLBR branches, DIAL topics, INFO infos with their conditions and
fragments) as a plain text file the Rust server's deterministic sim and Papyrus runtime load: which line an NPC says,
the player's topic menu, and the fragments a line runs (docs/re/AI.md section 14).

Generated on the player's/server's machine from their own game files; never committed.
  dialogue_export.py <Data dir> --out dialogue.txt [--plugins Skyrim.esm,Update.esm,...]
  dialogue_export.py <Data dir> --check [--topics EDID,EDID,...]     print the named topics from the real data

Line format (form ids are load-order ids, 8 hex digits; later plugins override earlier records):
  O <index> <plugin>
  Q <quest> <edid> flags=<hex> priority=<n>         QUST DNAM: flags (u16) and priority (u8)
  QC <quest> <CTDA hex>                             a dialogue condition of the quest (the CTDAs before NEXT: TESQuest
                                                    +0x108, which the engine reads through vfunc +0x1E8)
  B <branch> <edid> quest=<q> cat=<n> flags=<hex> start=<topic>
                                                    DLBR: TNAM category (0 player, 1 command), DNAM flags (0x1 top-level,
                                                    0x2 blocking, 0x4 exclusive), SNAM starting topic
  D <topic> <edid> quest=<q> branch=<b> cat=<n> subtype=<n> snam=<4cc> flags=<hex> priority=<f>
                                                    DIAL: QNAM, BNAM, DATA (u8 flags: 0x1 do all before repeating), PNAM;
                                                    the subtype and category as the engine sets them from SNAM (SUBTYPES)
  I <info> <topic> flags=<hex> reset=<n> shared=<info> choices=<topic,...|-> deleted=<0|1> responses=<n>
                                                    INFO, in the topic's runtime order (the engine's insertion by PNAM,
                                                    SE 25006, replayed over the load order): ENAM flags (u16) and reset
                                                    hours (u16, hours = n / 65535 * 24), DNAM shared info, TCLT choices,
                                                    the number of responses (TRDT) the engine reads for it (the end of
                                                    the shared-info chain's)
  IC <info> <CTDA hex>                              one condition of the info (remapped like package_export's `C`,
                                                    with ` s1=` / ` s2=` string parameters)
  IF <info> <script> begin=<fn|-> end=<fn|->        the info's fragments (VMAD fragment data: flags bit 0 begin, bit 1 end)
  IX <info> <begin|end> setstage <quest> <stage>    (with --scripts) the fragment is exactly `GetOwningQuest().SetStage(N)` (the
                                                    akSpeaker cast before it aside): its whole effect, for a reader without a
                                                    Papyrus VM (the model gym). Any other fragment gets no IX line.
  S <info> <script>                                 a script attached to the info (VMAD), as world.txt writes it
  P <info> <script> <prop> <value>                  its property value (world.txt / bindings syntax)
"""
import argparse, struct, sys, zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from quest_catalog import VR, Plugin, bind_value, subrecords, vmad_scripts  # noqa: E402
from package_export import DEFAULT_PLUGINS, cis_token, remap_ctda  # noqa: E402

NONE = 0xFFFFFFFF
# The engine's subtype table (SkyrimVR.exe 0x141E93B18, 103 entries of 40 bytes: category (i32), SNAM code, ...). The DIAL
# loader (TESTopic::ReadFromFileStream, SE 24996) sets the topic's subtype to the first entry whose code is the record's SNAM
# and its category to that entry's (so SNAM, not DATA's subtype, decides). (category, code) by subtype:
SUBTYPES = [(0, "CUST"), (0, "PFGT"), (0, "RUMO"), (1, "FVDL"), (1, "INTI"), (1, "FLAT"), (1, "BRIB"), (1, "ASKG"),
            (1, "GIFF"), (1, "ASKF"), (1, "FAVO"), (1, "SHRE"), (1, "FOLL"), (1, "FRJT"), (2, "SCEN"), (4, "SHOW"),
            (4, "AGRE"), (4, "REFU"), (4, "FEXT"), (4, "MREF"), (4, "FMLX"), (4, "FMXL"), (4, "FMAT"), (4, "FMRT"),
            (4, "FMNT"), (4, "FMDR"), (3, "ATCK"), (3, "POAT"), (3, "BASH"), (3, "HIT_"), (3, "FLEE"), (3, "BLED"),
            (3, "AVTH"), (3, "DETH"), (3, "GRST"), (3, "BLOC"), (3, "TAUT"), (3, "ALKL"), (3, "STEA"), (3, "YIEL"),
            (3, "ACYI"), (3, "PICC"), (3, "ASSA"), (3, "MURD"), (3, "ASNC"), (3, "MUNC"), (3, "PICN"), (3, "STFN"),
            (3, "TRAN"), (3, "TRES"), (3, "WTCR"), (3, "VPSS"), (3, "VPSL"), (3, "VPES"), (3, "VPEL"), (5, "ALIL"),
            (5, "LOIL"), (5, "NOTA"), (5, "ALTC"), (5, "NOTC"), (5, "ALTN"), (5, "COTN"), (5, "COLO"), (5, "LOTN"),
            (5, "LOTC"), (5, "DFDA"), (6, "SERU"), (6, "REPA"), (6, "TRAV"), (6, "TRAI"), (6, "BAEX"), (6, "REEX"),
            (6, "RECH"), (6, "RCEX"), (6, "TREX"), (7, "OBCO"), (7, "NOTI"), (7, "TITG"), (7, "GBYE"), (7, "HELO"),
            (7, "SWMW"), (7, "FIWE"), (7, "ZKEY"), (7, "JUMP"), (7, "KNOO"), (7, "DEOB"), (7, "STOF"), (7, "LOOB"),
            (7, "PICT"), (7, "PURS"), (7, "IDAT"), (7, "PCPS"), (7, "PCSS"), (7, "PCSH"), (7, "IDLE"), (7, "BREA"),
            (7, "ENBZ"), (7, "EXBZ"), (7, "ACAC"), (7, "PIRN"), (7, "OUTB"), (7, "GRNT"), (7, "LWBS")]
SUBTYPE_OF = {}
for _i, (_c, _code) in enumerate(SUBTYPES):
    SUBTYPE_OF.setdefault(_code, _i)
# QUST subrecords that end the dialogue-condition block (the loader then files CTDAs elsewhere: NEXT -> event conditions,
# INDX/QSDT -> a stage's log entry, QOBJ -> an objective, ALST/ALLS -> an alias).
QUEST_COND_END = (b"NEXT", b"INDX", b"QOBJ", b"ALST", b"ALLS")


def info_fragments(d, pl):
    """INFO VMAD: (scripts, (fragment script, begin fn, end fn) | None)."""
    r = VR(d)
    version, fmt = r.i16(), r.i16()
    scripts = vmad_scripts(r, pl, version, fmt)
    if r.p >= len(d):
        return scripts, None
    r.i8()
    flags = r.u8()
    r.wstr()  # the fragment file (TIF__xxxxxxxx)
    begin = end = None
    frag = []
    for bit in (1, 2):
        if flags & bit:
            r.i8()
            frag.append((r.wstr(), r.wstr()))
        else:
            frag.append(None)
    if frag[0]:
        begin = frag[0]
    if frag[1]:
        end = frag[1]
    script = (begin or end)[0] if (begin or end) else None
    return scripts, (script, begin[1] if begin else None, end[1] if end else None)


def setstage_only(code):
    """The stage N if `code` (pex.py's instruction list) is exactly `[akSpeaker = akSpeakerRef as Actor;]
    GetOwningQuest().SetStage(N)` and nothing else (a trailing return aside); else None."""
    ops = [(op, args) for op, args in code if op != "return"]
    while ops and ops[0][0] in ("cast", "assign") and all(a is None or a[0] == "id" for a in ops[0][1]) \
            and any(a and a[1].lower() in ("akspeakerref", "akspeaker") for a in ops[0][1]):
        ops = ops[1:]
    if len(ops) != 2:
        return None
    (o1, a1), (o2, a2) = ops
    # pex.py: callmethod args = method, object, result, then the call's arguments
    if o1 != "callmethod" or o2 != "callmethod" or len(a1) != 3 or len(a2) != 4:
        return None
    if a1[0] is None or a1[0][1].lower() != "getowningquest" or a1[1] is None or a1[1][1].lower() != "self":
        return None
    if a2[0] is None or a2[0][1].lower() != "setstage" or a2[1] != a1[2] or a2[3] is None or a2[3][0] != "int":
        return None
    return a2[3][1]


def insert_info(order, info, prev):
    """TESTopic::sub_14038EEE0 (SE 25006) on the topic's info array: prev = the PNAM (NONE when absent).
    0: insert at the front (an info already present is not removed first, so it appears twice: the decompile);
    NONE: a new info goes after the last one, a present one stays; else: the position after prev, taken before the
    info's own slot is cleared (prev not in the topic: the front), then the cleared slot is compacted and the index
    clamped to the length (SE 25028)."""
    if prev == NONE:
        if info not in order:
            order.append(info)
        return
    if prev == 0:
        order.insert(0, info)
        return
    pos = order.index(prev) + 1 if prev in order else 0
    if info in order:
        order.remove(info)
    order.insert(min(pos, len(order)), info)


def fragment_effects(infos, scripts_dir):
    """IX effects: {info: [(event, quest, stage)]} for the fragments that are exactly GetOwningQuest().SetStage(N)."""
    import pex
    out = {}
    for info, inf in infos.items():
        if not inf.get("frag"):
            continue
        script, begin, end = inf["frag"]
        f = Path(scripts_dir) / f"{script.lower()}.pex"
        if not f.exists():
            continue
        p = pex.load(f)
        fns = {fname.lower(): fn for _, _, fname, fn in p.functions()}
        for ev, name in (("begin", begin), ("end", end)):
            fn = fns.get((name or "").lower())
            stage = setstage_only(fn["code"]) if fn else None
            if stage is not None:
                out.setdefault(info, []).append((ev, stage))
    return out


def export(order, data_dir):
    quests, branches, topics, infos, topic_infos = {}, {}, {}, {}, {}
    for i, name in enumerate(order):
        path = Path(data_dir) / name
        if not path.exists():
            continue
        pl = Plugin(path, i, order)
        rid, b = pl.runtime_id, pl.buf
        u32 = lambda d, o=0: struct.unpack_from("<I", d, o)[0]

        def walk(off, end, topic):
            while off < end:
                typ, size = b[off:off + 4], u32(b, off + 4)
                if typ == b"GRUP":
                    label, gtype = u32(b, off + 8), u32(b, off + 12)
                    walk(off + 24, off + size, rid(label) if gtype == 7 else topic)
                    off += size
                    continue
                flags, fid = u32(b, off + 8), u32(b, off + 12)
                data = b[off + 24:off + 24 + size]
                off += 24 + size
                if typ not in (b"QUST", b"DLBR", b"DIAL", b"INFO"):
                    continue
                if flags & 0x40000:
                    data = zlib.decompress(data[4:])
                form = rid(fid)
                subs = list(subrecords(data))
                edid = next((d.rstrip(b"\0").decode("latin1") for st, d in subs if st == b"EDID"), "-")
                if typ == b"QUST":
                    q = {"edid": edid, "flags": 0, "priority": 0, "conds": []}
                    in_dialogue = True
                    for st, d in subs:
                        if st in QUEST_COND_END:
                            in_dialogue = False
                        elif st == b"DNAM" and len(d) >= 3:
                            q["flags"], q["priority"] = struct.unpack_from("<H", d, 0)[0], d[2]
                        elif st == b"CTDA" and in_dialogue:
                            q["conds"].append(remap_ctda(d, pl))
                        elif st in (b"CIS1", b"CIS2") and in_dialogue and q["conds"]:
                            q["conds"][-1] += cis_token(st, d)
                    quests[form] = q
                elif typ == b"DLBR":
                    br = {"edid": edid, "quest": 0, "cat": 0, "flags": 0, "start": 0}
                    for st, d in subs:
                        if st == b"QNAM" and len(d) >= 4:
                            br["quest"] = rid(u32(d))
                        elif st == b"TNAM" and len(d) >= 4:
                            br["cat"] = u32(d)
                        elif st == b"DNAM" and len(d) >= 4:
                            br["flags"] = u32(d)
                        elif st == b"SNAM" and len(d) >= 4:
                            br["start"] = rid(u32(d))
                    branches[form] = br
                elif typ == b"DIAL":
                    t = {"edid": edid, "quest": 0, "branch": 0, "cat": 0, "subtype": 0, "snam": "-", "flags": 0, "priority": 0.0}
                    for st, d in subs:
                        if st == b"QNAM" and len(d) >= 4:
                            t["quest"] = rid(u32(d))
                        elif st == b"BNAM" and len(d) >= 4:
                            t["branch"] = rid(u32(d))
                        elif st == b"PNAM" and len(d) >= 4:
                            t["priority"] = struct.unpack_from("<f", d, 0)[0]
                        elif st == b"DATA" and len(d) >= 4:
                            t["flags"], t["cat"], t["subtype"] = d[0], d[1], struct.unpack_from("<H", d, 2)[0]
                        elif st == b"SNAM" and len(d) >= 4:
                            t["snam"] = d[:4].decode("latin1")
                            if t["snam"] in SUBTYPE_OF:
                                t["subtype"] = SUBTYPE_OF[t["snam"]]
                                t["cat"] = SUBTYPES[t["subtype"]][0]
                    topics[form] = t
                    topic_infos.setdefault(form, [])
                else:
                    inf = {"topic": topic, "flags": 0, "reset": 0, "shared": 0, "choices": [], "conds": [], "scripts": [],
                           "frag": None, "deleted": int(bool(flags & 0x20)), "responses": 0}
                    prev = NONE
                    for st, d in subs:
                        if st == b"ENAM" and len(d) >= 4:
                            inf["flags"], inf["reset"] = struct.unpack_from("<HH", d, 0)
                        elif st == b"PNAM" and len(d) >= 4:
                            prev = rid(u32(d)) if u32(d) else 0
                        elif st == b"DNAM" and len(d) >= 4:
                            inf["shared"] = rid(u32(d))
                        elif st == b"TRDT":
                            inf["responses"] += 1
                        elif st == b"TCLT" and len(d) >= 4:
                            inf["choices"].append(rid(u32(d)))
                        elif st == b"CTDA":
                            inf["conds"].append(remap_ctda(d, pl))
                        elif st in (b"CIS1", b"CIS2") and inf["conds"]:
                            inf["conds"][-1] += cis_token(st, d)
                        elif st == b"VMAD":
                            inf["scripts"], inf["frag"] = info_fragments(d, pl)
                    infos[form] = inf
                    if not inf["deleted"] and topic is not None:
                        insert_info(topic_infos.setdefault(topic, []), form, prev)

        walk(pl.records_off, len(b), None)
    for inf in infos.values():
        # GetResponseList (SE 25083) follows the shared-info chain (DNAM, info +0x28) to its end and reads that record's
        # responses (TRDT / NAM1)
        src, seen = inf, set()
        while src["shared"] and src["shared"] in infos and src["shared"] not in seen:
            seen.add(src["shared"])
            src = infos[src["shared"]]
        inf["lines"] = src["responses"]
    return {"order": [n for n in order if (Path(data_dir) / n).exists()], "quests": quests, "branches": branches,
            "topics": topics, "infos": infos, "topic_infos": topic_infos}


def write(ex, out):
    h = lambda v: f"{v:08X}"
    with open(out, "w") as f:
        for i, name in enumerate(ex["order"]):
            f.write(f"O {i} {name}\n")
        for form, q in ex["quests"].items():
            f.write(f"Q {h(form)} {q['edid']} flags={q['flags']:X} priority={q['priority']}\n")
            for c in q["conds"]:
                f.write(f"QC {h(form)} {c}\n")
        for form, br in ex["branches"].items():
            f.write(f"B {h(form)} {br['edid']} quest={h(br['quest'])} cat={br['cat']} flags={br['flags']:X} start={h(br['start'])}\n")
        for form, t in ex["topics"].items():
            snam = "".join(c if c.isalnum() else "_" for c in t["snam"])
            f.write(f"D {h(form)} {t['edid']} quest={h(t['quest'])} branch={h(t['branch'])} cat={t['cat']} subtype={t['subtype']} "
                    f"snam={snam} flags={t['flags']:X} priority={t['priority']:g}\n")
            seen = set()
            for info in ex["topic_infos"].get(form, []):
                write_info(f, h, info, form, ex["infos"][info], info in seen)
                seen.add(info)
    print(f"{len(ex['quests'])} quests, {len(ex['branches'])} branches, {len(ex['topics'])} topics, {len(ex['infos'])} infos -> {out}")


def write_info(f, h, info, topic, inf, again=False):
    """An info's lines; `again`: the info's second place in the topic (PNAM 0 on an override, see insert_info), whose
    conditions and fragments were written with the first."""
    ch = ",".join(map(h, inf["choices"])) or "-"
    f.write(f"I {h(info)} {h(topic)} flags={inf['flags']:X} reset={inf['reset']} shared={h(inf['shared'])} choices={ch} "
            f"deleted={inf['deleted']} responses={inf['lines']}\n")
    if again:
        return
    for c in inf["conds"]:
        f.write(f"IC {h(info)} {c}\n")
    if inf["frag"]:
        script, begin, end = inf["frag"]
        f.write(f"IF {h(info)} {script} begin={begin or '-'} end={end or '-'}\n")
        for ev, stage in inf.get("effects", []):
            f.write(f"IX {h(info)} {ev} setstage {h(inf['quest'])} {stage}\n")
    for sc in inf["scripts"]:
        f.write(f"S {h(info)} {sc['name']}\n")
        for name, p in sc["props"].items():
            f.write(f"P {h(info)} {sc['name']} {name} {bind_value(p)}\n")


def check(ex, names):
    by_edid = {t["edid"]: form for form, t in ex["topics"].items()}
    import io
    buf = io.StringIO()
    h = lambda v: f"{v:08X}"
    for name in names:
        form = by_edid.get(name)
        if form is None:
            print(f"{name}: no such topic")
            continue
        t = ex["topics"][form]
        q = ex["quests"].get(t["quest"], {"edid": "-", "flags": 0, "priority": 0, "conds": []})
        buf.write(f"Q {h(t['quest'])} {q['edid']} flags={q['flags']:X} priority={q['priority']}\n")
        for c in q["conds"]:
            buf.write(f"QC {h(t['quest'])} {c}\n")
        snam = "".join(c if c.isalnum() else "_" for c in t["snam"])
        buf.write(f"D {h(form)} {t['edid']} quest={h(t['quest'])} branch={h(t['branch'])} cat={t['cat']} subtype={t['subtype']} "
                  f"snam={snam} flags={t['flags']:X} priority={t['priority']:g}\n")
        seen = set()
        for info in ex["topic_infos"].get(form, []):
            write_info(buf, h, info, form, ex["infos"][info], info in seen)
            seen.add(info)
    print(buf.getvalue(), end="")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("data")
    ap.add_argument("--out")
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--topics", default="")
    ap.add_argument("--plugins", default=DEFAULT_PLUGINS)
    ap.add_argument("--scripts", help="the game's compiled scripts (.pex): adds IX lines for SetStage-only fragments")
    a = ap.parse_args()
    ex = export([n for n in a.plugins.split(",") if (Path(a.data) / n).exists()], a.data)
    if a.scripts:
        eff = fragment_effects(ex["infos"], a.scripts)
        for info, inf in ex["infos"].items():
            inf["effects"] = eff.get(info, [])
            inf["quest"] = ex["topics"].get(inf["topic"], {}).get("quest", 0)
    if a.out:
        write(ex, a.out)
    if a.check:
        check(ex, [n for n in a.topics.split(",") if n])


if __name__ == "__main__":
    main()
