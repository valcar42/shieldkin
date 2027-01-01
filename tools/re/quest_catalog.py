#!/usr/bin/env python3
"""Extract Skyrim's quests into the Shield-Kin quest catalogue (docs/design/shared-story.md):
every quest's stages (with journal text), objectives and aliases, so the quest server knows what a
quest *is* and can validate transitions, scopes and rewards.

The output contains Bethesda's text, so it is generated on the player's/server's machine from their
own game files and is never committed or redistributed.

  quest_catalog.py <Data dir> [--plugins Skyrim.esm,Update.esm,...] [--json out.json] [--server out.txt]
                   [--bindings out.txt]   (also carries the Story Manager tree: SMEN/SMBN/SMQN)
"""
import argparse, json, struct, zlib
from pathlib import Path

QUEST_TYPES = {0: "none", 1: "main", 2: "mages", 3: "thieves", 4: "darkbrotherhood", 5: "companions", 6: "misc",
               7: "daedric", 8: "side", 9: "civilwar", 10: "dawnguard", 11: "dragonborn"}
# QUST alias FNAM bits (xEdit's TES5 definitions / UESP "Mod File Format/QUST"; CommonLibSSE BGSBaseAlias::FLAGS: kOptional 1<<1).
# (mq-run round 186: 0x80 and 0x800 were named "allow_reuse"/"allow_dead" here, wrongly; only "quest_object" is read, by errands.py)
ALIAS_FLAGS = {0x1: "reserves", 0x2: "optional", 0x4: "quest_object", 0x8: "allow_reuse", 0x10: "allow_dead",
               0x20: "in_loaded_area", 0x40: "essential", 0x80: "allow_disabled", 0x100: "stores_text", 0x200: "allow_reserved",
               0x400: "protected", 0x800: "no_fill_type", 0x1000: "allow_destroyed", 0x2000: "closest", 0x4000: "uses_stored_text",
               0x8000: "initially_disabled", 0x10000: "allow_cleared", 0x20000: "clear_names_when_removed"}


def read_strings(path, length_prefixed):
    out = {}
    if not path.exists():
        return out
    b = path.read_bytes()
    count, _ = struct.unpack_from("<II", b, 0)
    base = 8 + count * 8
    for i in range(count):
        sid, off = struct.unpack_from("<II", b, 8 + i * 8)
        p = base + off
        if length_prefixed:
            n = struct.unpack_from("<I", b, p)[0]
            raw = b[p + 4:p + 4 + n]
        else:
            raw = b[p:b.index(b"\0", p)]
        out[sid] = raw.rstrip(b"\0").decode("cp1252", "replace")
    return out


class Plugin:
    def __init__(self, path, load_index, load_order):
        self.path, self.name = path, path.name
        self.buf = path.read_bytes()
        hsize = struct.unpack_from("<I", self.buf, 4)[0]
        self.localized = bool(struct.unpack_from("<I", self.buf, 8)[0] & 0x80)
        self.masters, p, end = [], 24, 24 + hsize
        while p < end:
            st, sl = self.buf[p:p + 4], struct.unpack_from("<H", self.buf, p + 4)[0]
            if st == b"MAST":
                self.masters.append(self.buf[p + 6:p + 6 + sl].rstrip(b"\0").decode("latin1"))
            p += 6 + sl
        self.records_off = end
        self.load_index = load_index
        self.load_order = load_order
        stem, sdir = path.stem, path.parent / "Strings"
        self.strings = {}
        if self.localized:
            for ext, lp in (("STRINGS", False), ("DLSTRINGS", True), ("ILSTRINGS", True)):
                self.strings.update(read_strings(sdir / f"{stem}_ENGLISH.{ext}", lp))

    def runtime_id(self, fid):
        """File-local form id -> runtime id (the high byte indexes this plugin's master list)."""
        idx = fid >> 24
        owner = self.masters[idx] if idx < len(self.masters) else self.name
        return (self.load_order.index(owner) << 24) | (fid & 0xFFFFFF) if owner in self.load_order else fid

    def runtime_param(self, v):
        """A condition parameter: a form id is mapped like runtime_id; a plain number (whose high byte
        isn't one of this plugin's master indices, e.g. -1) is left alone."""
        return self.runtime_id(v) if (v >> 24) <= len(self.masters) else v

    def lstring(self, data):
        if self.localized:
            return self.strings.get(struct.unpack_from("<I", data, 0)[0], "")
        return data.rstrip(b"\0").decode("cp1252", "replace")


def subrecords(data):
    p, big = 0, None
    while p + 6 <= len(data):
        st, sl = data[p:p + 4], struct.unpack_from("<H", data, p + 4)[0]
        if st == b"XXXX":
            big = struct.unpack_from("<I", data, p + 6)[0]
            p += 6 + sl
            continue
        if big is not None:
            sl, big = big, None
        yield st, data[p + 6:p + 6 + sl]
        p += 6 + sl


class VR:
    """Little-endian reader for VMAD (script attachments in the plugin)."""
    def __init__(self, b): self.b, self.p = b, 0
    def u8(self): v = self.b[self.p]; self.p += 1; return v
    def i8(self): v = struct.unpack_from("<b", self.b, self.p)[0]; self.p += 1; return v
    def u16(self): v = struct.unpack_from("<H", self.b, self.p)[0]; self.p += 2; return v
    def i16(self): v = struct.unpack_from("<h", self.b, self.p)[0]; self.p += 2; return v
    def u32(self): v = struct.unpack_from("<I", self.b, self.p)[0]; self.p += 4; return v
    def i32(self): v = struct.unpack_from("<i", self.b, self.p)[0]; self.p += 4; return v
    def f32(self): v = struct.unpack_from("<f", self.b, self.p)[0]; self.p += 4; return v
    def wstr(self): n = self.u16(); v = self.b[self.p:self.p + n].decode("cp1252"); self.p += n; return v


def vmad_object(r, pl, fmt):
    if fmt == 1:
        fid, alias, _ = r.u32(), r.i16(), r.u16()
    else:
        _, alias, fid = r.u16(), r.i16(), r.u32()
    return {"form": f"{pl.runtime_id(fid):08X}" if fid else None, "alias": alias}


def vmad_scripts(r, pl, version, fmt):
    scripts = []
    for _ in range(r.u16()):
        sc = {"name": r.wstr(), "props": {}}
        if version >= 4:
            r.u8()
        for _ in range(r.u16()):
            name, t = r.wstr(), r.u8()
            if version >= 4:
                r.u8()
            if t == 1: v = vmad_object(r, pl, fmt)
            elif t == 2: v = r.wstr()
            elif t == 3: v = r.i32()
            elif t == 4: v = r.f32()
            elif t == 5: v = bool(r.u8())
            elif t == 11: v = [vmad_object(r, pl, fmt) for _ in range(r.u32())]
            elif t == 12: v = [r.wstr() for _ in range(r.u32())]
            elif t == 13: v = [r.i32() for _ in range(r.u32())]
            elif t == 14: v = [r.f32() for _ in range(r.u32())]
            elif t == 15: v = [bool(r.u8()) for _ in range(r.u32())]
            else: raise ValueError(f"VMAD property type {t}")
            sc["props"][name] = {"type": t, "value": v}
        scripts.append(sc)
    return scripts


def parse_quest_vmad(pl, d):
    """Quest VMAD: attached scripts with property values, stage fragments, alias scripts."""
    r = VR(d)
    version, fmt = r.i16(), r.i16()
    out = {"scripts": vmad_scripts(r, pl, version, fmt), "fragments": [], "alias_scripts": []}
    if r.p >= len(d):
        return out
    r.i8()
    count = r.u16()
    out["fragment_file"] = r.wstr()
    for _ in range(count):
        stage, _, log, _ = r.u16(), r.i16(), r.i32(), r.i8()
        out["fragments"].append({"stage": stage, "log": log, "script": r.wstr(), "function": r.wstr()})
    for _ in range(r.u16()):
        obj = vmad_object(r, pl, fmt)
        av, af = r.i16(), r.i16()
        out["alias_scripts"].append({"alias": obj["alias"], "scripts": vmad_scripts(r, pl, av, af)})
    return out


def parse_ctda(pl, d):
    """One condition (CTDA, 32 bytes): compare op + flags, value (float or global), function index,
    two parameters, what it runs on (subject/target/reference/alias/...), reference, third parameter."""
    opflags = d[0]
    func, = struct.unpack_from("<H", d, 8)
    use_global = bool(opflags & 0x04)
    value = (f"{pl.runtime_id(struct.unpack_from('<I', d, 4)[0]):08X}" if use_global else struct.unpack_from("<f", d, 4)[0])
    p1, p2, run_on, ref, p3 = struct.unpack_from("<IIIIi", d, 12)
    aliases = bool(opflags & 0x02)  # then p1 is an alias index, not a form
    return {"op": opflags >> 5, "or": bool(opflags & 0x01), "aliases": aliases, "global": use_global,
            "swap": bool(opflags & 0x10), "value": value, "func": func,
            "p1": p1 if aliases else pl.runtime_param(p1), "p2": pl.runtime_param(p2), "run_on": run_on,
            "ref": f"{pl.runtime_id(ref):08X}" if ref and run_on == 2 else None, "p3": p3}


def ctda_fields(c):
    """A condition as the bindings write it: func op or aliases value p1 p2 run_on ref p3
    (p3: the alias for run-on quest alias, the event member, e.g. 'R1', for run-on event data)."""
    v = f"G:{c['value']}" if c["global"] else f"{c['value']:g}"
    return (f"{c['func']} {c['op']} {int(c['or'])} {int(c['aliases'])} {v} {c['p1']:08X} {c['p2']:08X} "
            f"{c['run_on']} {c['ref'] or '0'} {c.get('p3', -1)}")


STORY_KINDS = {b"SMEN": "E", b"SMBN": "B", b"SMQN": "Q"}


def parse_story_node(pl, typ, fid, data):
    """A Story Manager node: event (SMEN: which event type), branch (SMBN) or quest node (SMQN: quests
    to try). Nodes form a tree by parent (PNAM); siblings are ordered by their previous sibling (SNAM)."""
    rid = lambda d: f"{pl.runtime_id(struct.unpack_from('<I', d, 0)[0]):08X}"
    n = {"form_id": f"{pl.runtime_id(fid):08X}", "kind": STORY_KINDS[typ], "editor_id": "", "parent": "00000000",
         "previous": "00000000", "flags": 0, "max_concurrent": 0, "num_quests": 0, "event": None, "ctda": [], "quests": []}
    for st, d in subrecords(data):
        if st == b"EDID":
            n["editor_id"] = d.rstrip(b"\0").decode("latin1")
        elif st == b"PNAM" and len(d) >= 4:
            n["parent"] = rid(d)
        elif st == b"SNAM" and len(d) >= 4:
            n["previous"] = rid(d)
        elif st == b"CTDA" and len(d) >= 32:
            n["ctda"].append(parse_ctda(pl, d))
        elif st == b"DNAM" and len(d) >= 4:  # node flags (0x1 random, 0x2 warn); quest nodes: quest flags << 16
            n["flags"] = struct.unpack_from("<I", d, 0)[0]
        elif st == b"XNAM" and len(d) >= 4:
            n["max_concurrent"] = struct.unpack_from("<I", d, 0)[0]
        elif st == b"MNAM" and len(d) >= 4:
            n["num_quests"] = struct.unpack_from("<I", d, 0)[0]
        elif st == b"ENAM" and len(d) >= 4:
            n["event"] = d[:4].decode("latin1").rstrip("\0")
        elif st == b"NNAM" and len(d) >= 4:
            n["quests"].append({"quest": rid(d), "flags": 0})
        elif st == b"FNAM" and n["quests"] and len(d) >= 4:
            n["quests"][-1]["flags"] = struct.unpack_from("<I", d, 0)[0]
    return n


def parse_quest(pl, fid, data):
    q = {"form_id": f"{pl.runtime_id(fid):08X}", "plugin": pl.name, "editor_id": "", "name": "", "type": "none", "flags": 0,
         "stages": [], "objectives": [], "aliases": []}
    stage = obj = alias = None
    after_next = False  # quest-level conditions after NEXT are the Story Manager's (before it: dialogue)
    for st, d in subrecords(data):
        if st == b"EDID":
            q["editor_id"] = d.rstrip(b"\0").decode("latin1")
        elif st == b"VMAD":
            try:
                q["vmad"] = parse_quest_vmad(pl, d)
            except Exception as e:  # keep going; report how many failed
                q["vmad_error"] = str(e)
        elif st == b"FULL" and alias is None:
            q["name"] = pl.lstring(d)
        elif st == b"DNAM" and len(d) >= 12 and not q["stages"]:
            q["flags"] = struct.unpack_from("<H", d, 0)[0]
            q["type"] = QUEST_TYPES.get(d[8] if len(d) > 8 else 0, str(d[8]))
        elif st == b"ENAM" and stage is None and alias is None and len(d) >= 4:  # the story event that starts it
            q["event"] = d[:4].decode("latin1").rstrip("\0")
        elif st == b"NEXT" and stage is None and alias is None:
            after_next = True
        elif st == b"CTDA" and after_next and stage is None and obj is None and alias is None and len(d) >= 32:
            q.setdefault("story_ctda", []).append(parse_ctda(pl, d))
        elif st == b"INDX":
            stage = {"index": struct.unpack_from("<H", d, 0)[0], "flags": d[2] if len(d) > 2 else 0, "log": []}
            q["stages"].append(stage)
        elif st == b"CNAM" and stage is not None and obj is None and alias is None:
            text = pl.lstring(d)
            if text:
                stage["log"].append(text)
        elif st == b"QOBJ":
            obj = {"index": struct.unpack_from("<H", d, 0)[0], "text": "", "targets": []}
            q["objectives"].append(obj)
        elif st == b"NNAM" and obj is not None and alias is None:
            obj["text"] = pl.lstring(d)
        elif st == b"QSTA" and obj is not None:
            obj["targets"].append(struct.unpack_from("<i", d, 0)[0])
        elif st in (b"ALST", b"ALLS"):
            alias = {"id": struct.unpack_from("<I", d, 0)[0], "kind": "ref" if st == b"ALST" else "location", "name": "", "flags": []}
            q["aliases"].append(alias)
            obj = None
        elif st == b"ALID" and alias is not None:
            alias["name"] = d.rstrip(b"\0").decode("latin1")
        elif st == b"FNAM" and alias is not None and len(d) >= 4:
            v = struct.unpack_from("<I", d, 0)[0]
            alias["flags"] = [n for bit, n in ALIAS_FLAGS.items() if v & bit]
            alias["fnam"] = v
        elif st == b"ALFR" and alias is not None:
            alias["forced_ref"] = f"{pl.runtime_id(struct.unpack_from('<I', d, 0)[0]):08X}"
            alias["fill"] = "forced"
        elif st == b"ALUA" and alias is not None:  # unique actor: the one placed reference of this NPC
            alias["unique_actor"] = f"{pl.runtime_id(struct.unpack_from('<I', d, 0)[0]):08X}"
            alias["fill"] = "unique_actor"
        elif st == b"ALCO" and alias is not None:  # created reference
            alias["create"] = f"{pl.runtime_id(struct.unpack_from('<I', d, 0)[0]):08X}"
            alias["fill"] = "create"
        elif st == b"ALCA" and alias is not None and len(d) >= 4:  # create at alias
            alias["create_at_alias"] = struct.unpack_from("<h", d, 0)[0]
            # ALCA's second half: 0x8000 = "In" (created in that alias's inventory, e.g. MQ103's Dragonstone in its boss), else "At"
            alias["create_in"] = bool(struct.unpack_from("<H", d, 2)[0] & 0x8000)
        elif st == b"ALEQ" and alias is not None:  # external alias: another quest's alias
            alias["external_quest"] = f"{pl.runtime_id(struct.unpack_from('<I', d, 0)[0]):08X}"
            alias["fill"] = "external"
        elif st == b"ALEA" and alias is not None:
            alias["external_alias"] = struct.unpack_from("<i", d, 0)[0]
        elif st == b"ALFL" and alias is not None:  # location alias: a specific location
            alias["forced_location"] = f"{pl.runtime_id(struct.unpack_from('<I', d, 0)[0]):08X}"
            alias["fill"] = "forced_location"
        elif st == b"ALFA" and alias is not None:  # loc alias: from a ref alias's location; ref alias: in a location alias
            alias["from_alias"] = struct.unpack_from("<I", d, 0)[0]
            alias.setdefault("fill", "from_alias")
        elif st == b"KNAM" and alias is not None:
            alias["keyword"] = f"{pl.runtime_id(struct.unpack_from('<I', d, 0)[0]):08X}"
        elif st == b"ALRT" and alias is not None:  # the location's reference of this type (LCRT)
            alias["ref_type"] = f"{pl.runtime_id(struct.unpack_from('<I', d, 0)[0]):08X}"
            alias["fill"] = "location_ref_type"
        elif st == b"ALFE" and alias is not None:  # from the story event that started the quest
            alias["event"] = d[:4].decode("latin1")
            alias["fill"] = "event"
        elif st == b"ALFD" and alias is not None:
            alias["event_data"] = d[:4].decode("latin1", "replace")
        elif st == b"ALNA" and alias is not None:  # near another alias
            alias["near_alias"] = struct.unpack_from("<i", d, 0)[0]
            alias.setdefault("fill", "near_alias")
        elif st == b"ALFC" and alias is not None:  # alias factions: the reference is in these while it fills the alias (mq-run round 124)
            alias.setdefault("factions", []).extend(f"{pl.runtime_id(v):08X}" for v in struct.unpack_from(f"<{len(d) // 4}I", d, 0))
        elif st == b"ALPC" and alias is not None:  # the alias's packages, in order (the actor's alias package stack: SE 36404)
            alias.setdefault("packages", []).extend(f"{pl.runtime_id(v):08X}" for v in struct.unpack_from(f"<{len(d) // 4}I", d, 0))
        elif st == b"CTDA" and alias is not None and len(d) >= 32:
            alias.setdefault("ctda", []).append(parse_ctda(pl, d))
            alias["conditions"] = alias.get("conditions", 0) + 1
        elif st == b"ALED":
            alias = None
    return q


def walk(pl, off, end, out, story=None):
    b = pl.buf
    while off < end:
        typ, size = b[off:off + 4], struct.unpack_from("<I", b, off + 4)[0]
        if typ == b"GRUP":
            walk(pl, off + 24, off + size, out, story)
            off += size
            continue
        flags, fid = struct.unpack_from("<II", b, off + 8)
        if typ == b"QUST" or (typ in STORY_KINDS and story is not None):
            data = b[off + 24:off + 24 + size]
            if flags & 0x40000:
                data = zlib.decompress(data[4:])
            if typ == b"QUST":
                out.append(parse_quest(pl, fid, data))
            else:
                story.append(parse_story_node(pl, typ, fid, data))
        off += 24 + size


def bind_value(p):
    t, v = p["type"], p["value"]
    if t == 1:
        return f"obj {v['form'] or '0'} {v['alias']}"
    if t == 2:
        return "str " + v.replace("%", "%25").replace(" ", "%20").replace("\n", "%0A")
    if t == 3:
        return f"int {v}"
    if t == 4:
        return f"float {v}"
    if t == 5:
        return f"bool {int(v)}"
    if t == 11:
        return "objs " + " ".join(f"{o['form'] or '0'}:{o['alias']}" for o in v)
    return f"unsupported {t}"


def alias_fill_type(al):
    """An alias's fill type from its record: the ALxx subrecord that names it, else find-matching by its conditions, else none."""
    if al.get("fill"):
        return al["fill"]
    return "conditions" if al.get("conditions") else "none"


def write_bindings(qs, path, story=()):
    """Line format: Q form edid | S script | P script prop value | F stage script function |
    A alias script | AP alias script prop value | L alias forced_ref | AK alias package... (its ALPC stack) | E alias event member (filled from
    the story event) | SE event (the story event that starts the quest) | SC <condition> (its Story
    Manager conditions) ... (quest-scoped, after its Q). Then the Story Manager tree:
    SM node kind(E|B|Q) parent previous flags event|- max_concurrent num_quests | SMC node <condition> |
    SMQ node quest flags (a quest node's quests, in order).
    AL alias flags(FNAM hex) filltype: every alias (round 186; filltype one of forced unique_actor external create forced_location
    from_alias location_ref_type event near_alias conditions none)."""
    with open(path, "w") as f:
        for q in qs:
            v = q.get("vmad")
            if not v:
                continue
            f.write(f"Q {q['form_id']} {q['editor_id'] or '-'}\n")
            if q.get("event"):
                f.write(f"SE {q['event']}\n")
            for c in q.get("story_ctda", []):
                f.write(f"SC {ctda_fields(c)}\n")
            for sc in v["scripts"]:
                f.write(f"S {sc['name']}\n")
                for name, p in sc["props"].items():
                    f.write(f"P {sc['name']} {name} {bind_value(p)}\n")
            for fr in v["fragments"]:
                f.write(f"F {fr['stage']} {fr['script']} {fr['function']}\n")
            for al in v["alias_scripts"]:
                for sc in al["scripts"]:
                    f.write(f"A {al['alias']} {sc['name']}\n")
                    for name, p in sc["props"].items():
                        f.write(f"AP {al['alias']} {sc['name']} {name} {bind_value(p)}\n")
            for al in q["aliases"]:
                if al.get("forced_ref"):
                    f.write(f"L {al['id']} {al['forced_ref']}\n")
                elif al.get("unique_actor"):
                    f.write(f"U {al['id']} {al['unique_actor']}\n")
                elif al.get("external_quest"):
                    f.write(f"X {al['id']} {al['external_quest']} {al.get('external_alias', -1)}\n")
                elif al.get("create"):
                    f.write(f"N {al['id']} {al['create']} {al.get('create_at_alias', -1)}{' in' if al.get('create_in') else ''}\n")
                if al.get("forced_location"):
                    f.write(f"LL {al['id']} {al['forced_location']}\n")
                elif al["kind"] == "location" and "from_alias" in al:
                    f.write(f"LA {al['id']} {al['from_alias']} {al.get('keyword', '0')}\n")
                if al.get("ref_type"):
                    f.write(f"RR {al['id']} {al.get('from_alias', -1)} {al['ref_type']}\n")
                if al["kind"] == "location":
                    f.write(f"LK {al['id']}\n")  # marks a location alias (conditions search locations, not references)
                if al.get("event"):  # filled from the story event's data (e.g. R1: its first reference)
                    f.write(f"E {al['id']} {al['event']} {(al.get('event_data') or '-').rstrip(chr(0)) or '-'}\n")
                for c in al.get("ctda", []):  # fill conditions (find matching reference / from location)
                    f.write(f"C {al['id']} {ctda_fields(c)}\n")
                if al.get("packages"):  # the alias's package stack (ALPC), in order
                    f.write(f"AK {al['id']} {' '.join(al['packages'])}\n")
                # (mq-run round 186) every alias: its FNAM flags (hex) and its fill type as the record gives it. "none": no fill data at
                # all (no forced ref, unique actor, external, create, location, location-ref-type, event, near-alias or conditions):
                # only a script (ForceRefTo) fills it, and the engine leaves it empty at the quest's start.
                f.write(f"AL {al['id']} {al.get('fnam', 0):X} {alias_fill_type(al)}\n")
        for n in story:
            f.write(f"SM {n['form_id']} {n['kind']} {n['parent']} {n['previous']} {n['flags']} {n['event'] or '-'} "
                    f"{n['max_concurrent']} {n['num_quests']}\n")
            for c in n["ctda"]:
                f.write(f"SMC {n['form_id']} {ctda_fields(c)}\n")
            for sq in n["quests"]:
                f.write(f"SMQ {n['form_id']} {sq['quest']} {sq['flags']}\n")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("data")
    ap.add_argument("--plugins", default="Skyrim.esm,Update.esm,Dawnguard.esm,HearthFires.esm,Dragonborn.esm,SkyrimVR.esm")
    ap.add_argument("--json")
    ap.add_argument("--server")
    ap.add_argument("--bindings", help="script bindings for the server's Papyrus runtime (shieldkin-papyrus)")
    ap.add_argument("--alias-factions", help="AF <quest> <alias> <faction> lines (server-rs/data/alias-factions.txt)")
    ap.add_argument("--startup", help="each quest's (Q) stages flagged Start Up (U) and Shut Down (SD), for the server's model")
    a = ap.parse_args()
    # Only plugins that exist get a load-order slot: a missing master (SkyrimVR.esm on SE/AE) must not
    # shift every later plugin's form ids.
    order = [n for n in a.plugins.split(",") if (Path(a.data) / n).exists()]
    quests, story = {}, {}
    for i, name in enumerate(order):
        path = Path(a.data) / name
        if not path.exists():
            continue
        pl = Plugin(path, i, order)
        found, nodes = [], []
        walk(pl, pl.records_off, len(pl.buf), found, nodes)
        for q in found:
            quests[q["form_id"]] = q  # later plugins override earlier ones (normal load-order rules)
        for n in nodes:
            story[n["form_id"]] = n
    qs = sorted(quests.values(), key=lambda q: q["form_id"])
    journal = [q for q in qs if q["name"] and q["type"] != "none"]
    print(f"{len(qs)} quests ({len(journal)} journal quests); "
          f"{sum(len(q['stages']) for q in qs)} stages, {sum(len(q['objectives']) for q in qs)} objectives, "
          f"{sum(len(q['aliases']) for q in qs)} aliases; scripts on {sum(1 for q in qs if q.get('vmad'))} quests, "
          f"{sum(len(q.get('vmad', {}).get('fragments', [])) for q in qs)} stage fragments, {sum(1 for q in qs if q.get('vmad_error'))} VMAD errors; "
          f"{len(story)} Story Manager nodes")
    if a.json:
        Path(a.json).write_text(json.dumps(qs, indent=1, ensure_ascii=False))
    if a.alias_factions:
        with open(a.alias_factions, "w") as f:
            for q in qs:
                for al in q["aliases"]:
                    for fa in al.get("factions", []):
                        f.write(f"AF {q['form_id']} {al['id']} {fa}\n")
    if a.startup:  # INDX flags 0x02 Start Up (set when the quest starts), 0x04 Shut Down (set when it stops)
        with open(a.startup, "w") as f:
            for q in qs:
                up = [s["index"] for s in q["stages"] if s["flags"] & 0x02]
                down = [s["index"] for s in q["stages"] if s["flags"] & 0x04]
                if up or down:
                    f.write(f"Q {q['form_id']}\n" + "".join(f"U {u}\n" for u in up) + "".join(f"SD {d}\n" for d in down))
    if a.bindings:
        write_bindings(qs, a.bindings, sorted(story.values(), key=lambda n: n["form_id"]))
    if a.server:  # compact catalogue the quest server loads: id, type, flags, valid stages
        with open(a.server, "w") as f:
            for q in qs:
                f.write(f"Q {q['form_id']} {q['type']} {q['flags']} {','.join(str(s['index']) for s in q['stages'])} {q['editor_id']}\n")


if __name__ == "__main__":
    main()
