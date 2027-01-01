#!/usr/bin/env python3
"""Co-op story hazards: a static scan of the game data for the places where Skyrim's single-player story
logic breaks in a party (docs/coop-hazards/MQ.md). For each quest it builds what sets each stage (stage
fragments, scenes, triggers and other reference scripts, alias scripts, dialogue), what each stage's
fragments do to the world (enable/disable, doors, locks, teleports, combat, controls, quest variables),
and what scenes wait on (phase conditions, package actions), then runs one rule per hazard class.

The co-op runtime it assumes (client Quests.cpp/Story.cpp, server story.rs):
  - quest stage fragments (QF_) run on the server, which sends their engine calls to every game (world
    state, "the player") or to an actor's owner, and in the world host's own game;
  - scenes run in the world host's game only (Scene.Start goes to the host), so do scene fragments (SF_);
  - reference, trigger and alias scripts run in every game, against that game's own player; a stage any of
    them sets is reported to the server and then set everywhere;
  - dialogue fragments (TIF_) run in the game of the player who talked.

  coop_hazards.py <Data dir> --scripts <scripts dir> [--quests MQ101,MQ102A,...|--main] [--md out.md]
                  [--json out.json] [--cache dir]

Reads Bethesda's data; its outputs name only editor ids, form ids, script and function names and stage
numbers (no game text), so the report can be committed.
"""
import argparse, json, pickle, re, struct, sys, zlib
from collections import defaultdict
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from quest_catalog import VR, Plugin, parse_ctda, parse_quest, subrecords, vmad_scripts  # noqa: E402
import pex  # noqa: E402

PLAYER = "00000014"
BASE_TYPES = {b"DOOR", b"ACTI", b"CONT", b"NPC_", b"FURN", b"STAT", b"MSTT", b"TACT", b"LIGH", b"BOOK", b"MISC", b"FLOR",
              b"KEYM", b"WEAP", b"ARMO", b"IDLM", b"SOUN", b"TXST", b"ALCH", b"INGR", b"SCRL", b"AMMO", b"SLGM", b"HAZD",
              b"EXPL", b"SPEL", b"MGEF", b"TREE", b"GRAS", b"ADDN", b"ARTO"}
NAMED = {b"PACK", b"CELL", b"FACT", b"KYWD", b"GLOB", b"LCTN", b"SCEN", b"QUST", b"DIAL", b"IDLE", b"IMAD", b"MESG", b"WRLD",
         b"FLST", b"LCRT", b"ENCZ", b"SHOU", b"WOOP", b"VTYP", b"RACE", b"CLAS", b"OTFT", b"LVLN", b"LVLI", b"EQUP", b"SNDR"}
# condition functions (CTDA) by index: the game's own table (tools/re/condition_functions.py; the hand-written list this
# replaced had 18 of 47 indices wrong, 503 GetLocationCleared among them: 503 is GetAllowWorldInteractions)
sys.path.insert(0, str(Path(__file__).resolve().parent))
from condition_functions import names as cfunc_names  # noqa: E402  (read when a report first names one: scene_export.py, which a host runs, never does)
SCENE_ACTION = {0: "dialogue", 1: "package", 2: "timer"}


def u32(d, o=0):
    return struct.unpack_from("<I", d, o)[0]


def hx(v):
    return f"{v:08X}"


# --- the plugins: an index of what the rules read --------------------------------------------------------------------

def zdata(b, off, size, flags):
    data = b[off + 24:off + 24 + size]
    return zlib.decompress(data[4:]) if flags & 0x40000 else data


def parse_scene(pl, data):
    """SCEN: quest, flags, phases (each with its start and completion conditions), actors, actions."""
    rid = lambda v: hx(pl.runtime_id(v))
    s = {"edid": "", "quest": None, "flags": 0, "phases": [], "actors": [], "actions": [], "ctda": [], "vmad": None}
    phase = action = None
    in_phase_end = False
    for st, d in subrecords(data):
        if st == b"EDID":
            s["edid"] = d.rstrip(b"\0").decode("latin1")
        elif st == b"VMAD":
            s["vmad"] = d
        elif st == b"FNAM" and phase is None and action is None and not s["actors"]:
            s["flags"] = u32(d) if len(d) >= 4 else 0
        elif st == b"PNAM" and action is None and phase is None and s["quest"] is None and len(d) == 4:
            s["quest"] = rid(u32(d))
        elif st == b"HNAM" and action is None:
            if phase is None:
                phase = {"index": len(s["phases"]), "name": "", "start": [], "end": []}
                s["phases"].append(phase)
                in_phase_end = False
            else:
                phase = None
        elif st == b"NAM0" and phase is not None:
            phase["name"] = d.rstrip(b"\0").decode("latin1")
        elif st == b"NEXT" and phase is not None:
            in_phase_end = True
        elif st == b"CTDA" and phase is not None:
            phase["end" if in_phase_end else "start"].append(parse_ctda(pl, d))
        elif st == b"CTDA" and action is None:
            s["ctda"].append(parse_ctda(pl, d))
        elif st == b"CIS2" and phase is not None and (phase["end"] if in_phase_end else phase["start"]):
            (phase["end"] if in_phase_end else phase["start"])[-1]["var"] = d.rstrip(b"\0").decode("latin1")
        elif st == b"ALID" and action is None and phase is None:
            s["actors"].append({"alias": struct.unpack_from("<i", d)[0]})
        elif st == b"LNAM" and action is None and s["actors"]:
            s["actors"][-1]["flags"] = u32(d)
        elif st == b"DNAM" and action is None and s["actors"]:
            s["actors"][-1]["behaviour"] = u32(d)
        elif st == b"ANAM":
            if action is None:
                action = {"type": SCENE_ACTION.get(struct.unpack_from("<H", d)[0], "?"), "name": "", "alias": -1, "index": -1,
                          "flags": 0, "start": -1, "end": -1, "packages": [], "topic": None, "seconds": None}
                s["actions"].append(action)
            else:
                action = None
        elif action is not None:
            if st == b"NAM0":
                action["name"] = d.rstrip(b"\0").decode("latin1")
            elif st == b"ALID":
                action["alias"] = struct.unpack_from("<i", d)[0]
            elif st == b"INAM":
                action["index"] = u32(d)
            elif st == b"FNAM":
                action["flags"] = u32(d)
            elif st == b"SNAM" and action["start"] < 0:
                action["start"] = u32(d)
            elif st == b"SNAM":
                action["seconds"] = struct.unpack_from("<f", d)[0]
            elif st == b"ENAM":
                action["end"] = u32(d)
            elif st == b"PNAM":
                action["packages"].append(rid(u32(d)))
            elif st == b"DATA" and len(d) >= 4:
                action["topic"] = rid(u32(d))
    return s


def parse_ref(pl, typ, data):
    rid = lambda v: hx(pl.runtime_id(v))
    r = {"t": typ.decode(), "base": None}
    for st, d in subrecords(data):
        if st == b"NAME":
            r["base"] = rid(u32(d))
        elif st == b"EDID":
            r["edid"] = d.rstrip(b"\0").decode("latin1")
        elif st == b"XESP":
            r["xesp"] = (rid(u32(d)), d[4] & 1)  # enable parent, opposite
        elif st == b"XTEL":
            r["xtel"] = rid(u32(d))  # the linked load door
        elif st == b"XLKR":
            r.setdefault("links", []).append((rid(u32(d)), rid(u32(d, 4))) if len(d) >= 8 else (None, rid(u32(d))))
        elif st == b"XPRM":
            r["prim"] = struct.unpack_from("<3f", d)  # a primitive (trigger box) of these half-extents
        elif st == b"XAPR" and len(d) >= 4:
            r.setdefault("act_parents", []).append(rid(u32(d)))  # activating that ref activates this one
        elif st == b"XLOC":
            r["lock"] = (d[0], rid(u32(d, 4)) if len(d) >= 8 and u32(d, 4) else None)
        elif st == b"VMAD":
            r["scripts"] = vmad_ref(pl, d)
        elif st == b"DATA" and len(d) >= 12:
            r["pos"] = tuple(round(v) for v in struct.unpack_from("<3f", d))
    return r


def vmad_ref(pl, d):
    """A reference's or base object's VMAD: its scripts and their property values."""
    try:
        r = VR(d)
        version, fmt = r.i16(), r.i16()
        return vmad_scripts(r, pl, version, fmt)
    except Exception:
        return []


def parse_info_vmad(pl, d):
    """INFO VMAD: scripts, then the topic info's begin/end fragments (TIF_ script)."""
    r = VR(d)
    version, fmt = r.i16(), r.i16()
    out = {"scripts": vmad_scripts(r, pl, version, fmt), "fragments": []}
    if r.p >= len(d):
        return out
    r.i8()
    flags = r.u8()
    out["file"] = r.wstr()
    for bit, name in ((1, "begin"), (2, "end")):
        if flags & bit:
            r.i8()
            out["fragments"].append({"when": name, "script": r.wstr(), "function": r.wstr()})
    return out


def parse_scene_vmad(pl, d):
    """SCEN VMAD: scripts, then begin/end fragments and per-phase fragments (SF_ script)."""
    r = VR(d)
    version, fmt = r.i16(), r.i16()
    out = {"scripts": vmad_scripts(r, pl, version, fmt), "fragments": []}
    if r.p >= len(d):
        return out
    r.i8()
    flags = r.u8()
    out["file"] = r.wstr()
    for bit, name in ((1, "begin"), (2, "end")):
        if flags & bit:
            r.i8()
            out["fragments"].append({"when": name, "phase": -1, "script": r.wstr(), "function": r.wstr()})
    for _ in range(r.u16()):
        pflags, phase = r.u8(), r.u8()
        r.i16(); r.i8(); r.i8()
        out["fragments"].append({"when": "phase start" if pflags & 1 else "phase end", "phase": phase,
                                 "script": r.wstr(), "function": r.wstr()})
    return out


def parse_stage_entries(pl, data):
    """QUST: each stage's log entries in order, with their conditions (CTDA, CIS2 variable names)."""
    out, stage, entry, in_obj, in_alias = {}, None, None, False, False
    for st, d in subrecords(data):
        if st == b"INDX" and not in_alias:
            stage = struct.unpack_from("<H", d)[0]
            out.setdefault(stage, [])
            entry, in_obj = None, False
        elif st == b"QSDT" and stage is not None and not in_obj:
            entry = {"flags": d[0], "ctda": []}
            out[stage].append(entry)
        elif st == b"CTDA" and entry is not None and not in_obj:
            entry["ctda"].append(parse_ctda(pl, d))
        elif st == b"CIS2" and entry is not None and entry["ctda"] and not in_obj:
            entry["ctda"][-1]["var"] = d.rstrip(b"\0").decode("latin1")
        elif st in (b"QOBJ", b"ANAM", b"ALST", b"ALLS"):
            in_obj, entry = True, None
            if st in (b"ALST", b"ALLS"):
                in_alias = True
    return out


def build_index(data_dir, plugins):
    order = [n for n in plugins.split(",") if (Path(data_dir) / n).exists()]
    ix = {"order": order, "quests": {}, "stages": {}, "scenes": {}, "refs": {}, "bases": {}, "names": {}, "infos": {},
          "dials": {}, "esp_children": defaultdict(list), "cells": {}, "info_var_reads": {}}
    for i, name in enumerate(order):
        pl = Plugin(Path(data_dir) / name, i, order)
        b = pl.buf

        def walk(off, end, cell, dial):
            while off < end:
                typ, size = b[off:off + 4], u32(b, off + 4)
                if typ == b"GRUP":
                    gtype, label = struct.unpack_from("<i", b, off + 12)[0], u32(b, off + 8)
                    c, dl = cell, dial
                    if gtype in (6, 8, 9, 10):
                        c = hx(pl.runtime_id(label))
                    elif gtype == 7:
                        dl = hx(pl.runtime_id(label))
                    walk(off + 24, off + size, c, dl)
                    off += size
                    continue
                flags, fid = struct.unpack_from("<II", b, off + 8)
                f = hx(pl.runtime_id(fid))
                if typ in (b"REFR", b"ACHR"):
                    data = zdata(b, off, size, flags)
                    r = parse_ref(pl, typ, data)
                    r["cell"] = cell
                    if flags & 0x800:
                        r["initially_disabled"] = True
                    ix["refs"][f] = r
                elif typ == b"QUST":
                    data = zdata(b, off, size, flags)
                    q = parse_quest(pl, fid, data)
                    q["entries"] = parse_stage_entries(pl, data)
                    ix["quests"][f] = q
                    ix["names"][f] = ("QUST", q["editor_id"])
                elif typ == b"SCEN":
                    s = parse_scene(pl, zdata(b, off, size, flags))
                    if s["vmad"]:
                        try:
                            s["vmad"] = parse_scene_vmad(pl, s["vmad"])
                        except Exception as e:
                            s["vmad"] = {"error": str(e), "scripts": [], "fragments": []}
                    ix["scenes"][f] = s
                    ix["names"][f] = ("SCEN", s["edid"])
                elif typ == b"INFO":
                    data = zdata(b, off, size, flags)
                    info = {"dial": dial}
                    for st, d in subrecords(data):
                        if st == b"VMAD":
                            try:
                                info["vmad"] = parse_info_vmad(pl, d)
                            except Exception as e:
                                info["vmad_error"] = str(e)
                        elif st == b"CTDA":
                            info.setdefault("ctda", []).append(parse_ctda(pl, d))
                        elif st == b"CIS2" and info.get("ctda"):
                            info["ctda"][-1]["var"] = d.rstrip(b"\0").decode("latin1")
                    if "vmad" in info:
                        ix["infos"][f] = info
                    for c in info.get("ctda", []):
                        if c["func"] == 629 and c.get("var"):
                            ix["info_var_reads"].setdefault(hx(c["p1"]) if isinstance(c["p1"], int) else c["p1"], set()).add(c["var"].lstrip(":").lower().replace("_var", ""))
                elif typ == b"DIAL":
                    data = zdata(b, off, size, flags)
                    dd = {"edid": "", "quest": None}
                    for st, d in subrecords(data):
                        if st == b"EDID":
                            dd["edid"] = d.rstrip(b"\0").decode("latin1")
                        elif st == b"QNAM":
                            dd["quest"] = hx(pl.runtime_id(u32(d)))
                    ix["dials"][f] = dd
                    ix["names"][f] = ("DIAL", dd["edid"])
                elif typ in BASE_TYPES or typ in NAMED:
                    data = zdata(b, off, size, flags)
                    edid, extra = "", {}
                    for st, d in subrecords(data):
                        if st == b"EDID":
                            edid = d.rstrip(b"\0").decode("latin1")
                        elif st == b"FNAM" and typ == b"DOOR" and d:
                            extra["door_flags"] = d[0]
                        elif st == b"VMAD" and typ in BASE_TYPES:
                            extra["scripts"] = vmad_ref(pl, d)
                        elif st == b"DATA" and typ == b"CELL" and d:
                            extra["interior"] = bool(d[0] & 1)
                        elif st == b"PKDT" and typ == b"PACK" and len(d) >= 8:
                            extra["pack_type"] = d[4]
                        elif st == b"PKCU" and typ == b"PACK" and len(d) >= 8:
                            extra["template"] = hx(pl.runtime_id(u32(d, 4)))
                    ix["names"][f] = (typ.decode(), edid)
                    if typ in BASE_TYPES:
                        ix["bases"][f] = extra
                        extra["plugin"] = i
                    elif typ == b"CELL":
                        ix["cells"][f] = extra.get("interior", False)
                    elif typ == b"PACK":
                        ix["bases"][f] = extra
                off += 24 + size

        walk(pl.records_off, len(b), None, None)
    for f, r in ix["refs"].items():
        if "xesp" in r:
            ix["esp_children"][r["xesp"][0]].append((f, r["xesp"][1]))
    ix["esp_children"] = dict(ix["esp_children"])
    ix["act_children"] = defaultdict(list)
    for f, r in ix["refs"].items():
        for p in r.get("act_parents", []):
            ix["act_children"][p].append(f)
    ix["act_children"] = dict(ix["act_children"])
    return ix


def load_index(data_dir, plugins, cache):
    path = Path(cache) / "coop-hazards-index.pickle" if cache else None
    if path and path.exists():
        return pickle.loads(path.read_bytes())
    ix = build_index(data_dir, plugins)
    if path:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(pickle.dumps(ix, protocol=pickle.HIGHEST_PROTOCOL))
    return ix


# --- Papyrus: what a function does, path by path ---------------------------------------------------------------------
# Symbolic values (tuples): ("k", v) constant, ("player",), ("pbase",) the player's actor base, ("self",),
# ("form", id), ("alias", quest, id), ("aref", quest, id) an alias's reference, ("param", name), ("var", name),
# ("call", method, self, args), ("static", class, method, args), ("get", prop, obj), ("cmp", op, a, b),
# ("not", a), ("?",) unknown.

UNKNOWN = ("?",)
ALIAS_REF = {"getreference", "getref", "getactorref", "getactorreference"}


class Scripts:
    def __init__(self, folder):
        self.folder, self.cache = Path(folder), {}

    def get(self, name):
        key = (name or "").lower()
        if key not in self.cache:
            f = self.folder / f"{key}.pex"
            try:
                self.cache[key] = pex.load(f).objects[0] if f.exists() else None
            except Exception:
                self.cache[key] = None
        return self.cache[key]

    def chain(self, name):
        out, seen = [], set()
        while name and name.lower() not in seen and len(out) < 16:
            seen.add(name.lower())
            o = self.get(name)
            if not o:
                break
            out.append(o)
            name = o["parent"]
        return out

    def find(self, name, method, state=None):
        """-> (defining object, function): virtual dispatch from `name` up (the given state first, then '')."""
        m = method.lower()
        for o in self.chain(name):
            for st in ([state] if state else []) + [""]:
                for fname, fn in o["states"].get(st, {}).items():
                    if fname.lower() == m:
                        return o, fn
        return None, None

    def defaults(self, name):
        """Unset properties as Papyrus has them: 0, 0.0, False, '' or None, by declared type."""
        out = {}
        for o in reversed(self.chain(name)):
            for p in o["properties"]:
                t = p["type"].lower()
                out[p["name"].lower()] = ("k", 0 if t == "int" else 0.0 if t == "float" else False if t == "bool" else "" if t == "string" else None)
            for v in o["variables"]:  # an auto property's initial value
                n = v["name"].lower()
                if n.startswith("::") and n.endswith("_var") and v["value"] is not None and v["value"][0] in ("int", "float", "bool", "str"):
                    out[n[2:-4]] = ("k", v["value"][1])
        return out

    def events(self, name):
        """Every event handler a script answers (any state), the most derived one of each (state, name)."""
        out, seen = [], set()
        for o in self.chain(name):
            for st, fns in o["states"].items():
                for fname, fn in fns.items():
                    k = (st.lower(), fname.lower())
                    if fname.lower().startswith("on") and k not in seen and fn["code"]:
                        seen.add(k)
                        out.append((o, st, fname, fn))
        return out


def bind_props(props, quest=None):
    """VMAD property values -> symbols, by lower-case name."""
    out = {}
    for name, p in (props or {}).items():
        t, v = p["type"], p["value"]
        if t == 1:
            if not v or not v.get("form"):
                s = ("k", None)
            elif v["alias"] >= 0:
                s = ("alias", v["form"], v["alias"])
            elif v["form"] == PLAYER:
                s = ("player",)
            elif v["form"] == "00000007":
                s = ("pbase",)
            else:
                s = ("form", v["form"])
        elif t in (2, 3, 4, 5):
            s = ("k", v)
        else:
            s = UNKNOWN
        out[name.lower()] = s
    return out


def truth(s):
    if s[0] == "k":
        return bool(s[1]) if s[1] is not None else False
    if s[0] in ("form", "alias", "player", "pbase", "self"):
        return True
    if s[0] == "not":
        t = truth(s[1])
        return None if t is None else not t
    return None


def compare(op, a, b):
    if a[0] == "k" and b[0] == "k" and a[1] is not None and b[1] is not None:
        try:
            return ("k", {"cmp_eq": a[1] == b[1], "cmp_lt": a[1] < b[1], "cmp_le": a[1] <= b[1],
                          "cmp_gt": a[1] > b[1], "cmp_ge": a[1] >= b[1]}[op])
        except TypeError:
            return UNKNOWN
    if op == "cmp_eq":
        if (a[0] == "k" and a[1] is None and b[0] in ("call", "form", "player", "pbase")) or \
           (b[0] == "k" and b[1] is None and a[0] in ("call", "form", "player", "pbase")):
            return ("k", False)  # an unset property never equals a real one
        if a == b and a[0] in ("form", "player", "alias"):
            return ("k", True)
    return ("cmp", op, a, b)


class Frame:
    __slots__ = ("obj", "fn", "ip", "env", "self", "props", "dest", "state")

    def __init__(self, obj, fn, selfsym, props, args, dest=None, state=None):
        self.obj, self.fn, self.ip, self.self, self.props, self.dest, self.state = obj, fn, 0, selfsym, props, dest, state
        self.env = {n.lower(): a for (n, _), a in zip(fn["params"], args)}
        for (n, _) in fn["params"][len(args):]:
            self.env.setdefault(n.lower(), ("param", n))

    def copy(self):
        f = Frame.__new__(Frame)
        f.obj, f.fn, f.ip, f.env, f.self, f.props, f.dest, f.state = self.obj, self.fn, self.ip, dict(self.env), self.self, self.props, self.dest, self.state
        return f


def run(scripts, obj, fn, selfsym, props, owner=None, max_paths=96, args=None):
    """Explores a function's paths (forking on unknown branches, into the script's own calls). -> effects:
    (kind, method or prop, self, args, guards) with guards a tuple of (symbol, taken), deduplicated."""
    effects, seen = [], set()
    root = Frame(obj, fn, selfsym, props, args or [])
    work = [([root], (), 0)]
    paths = 0
    while work and paths < max_paths:
        stack, guards, steps = work.pop()
        while stack and steps < 1500:
            fr = stack[-1]
            code = fr.fn["code"]
            if fr.ip >= len(code):
                stack.pop()
                continue
            op, a = code[fr.ip]
            steps += 1

            def val(v, fr=fr):
                if v is None:
                    return ("k", None)
                k, x = v
                if k != "id":
                    return ("k", x)
                n = x.lower()
                if n == "self":
                    return fr.self
                if n in fr.env:
                    return fr.env[n]
                if n.startswith("::") and n.endswith("_var"):
                    return fr.props.get(n[2:-4], ("k", None))
                if n.startswith("::temp") or n == "::nonevar":
                    return UNKNOWN
                return ("var", x)

            def put(dest, s, fr=fr):
                if dest and dest[0] == "id" and dest[1].lower() != "::nonevar":
                    fr.env[dest[1].lower()] = s

            nxt = fr.ip + 1
            if op in ("assign", "cast"):
                put(a[0], val(a[1]))
            elif op == "not":
                t = truth(val(a[1]))
                put(a[0], ("k", not t) if t is not None else ("not", val(a[1])))
            elif op.startswith("cmp_"):
                put(a[0], compare(op, val(a[1]), val(a[2])))
            elif op in ("iadd", "isub", "imul", "idiv", "fadd", "fsub", "fmul", "fdiv", "imod"):
                x, y = val(a[1]), val(a[2])
                if x[0] == "k" and y[0] == "k" and isinstance(x[1], (int, float)) and isinstance(y[1], (int, float)) and op[1:] in ("add", "sub", "mul"):
                    put(a[0], ("k", {"add": x[1] + y[1], "sub": x[1] - y[1], "mul": x[1] * y[1]}[op[1:]]))
                else:
                    put(a[0], UNKNOWN)
            elif op in ("ineg", "fneg", "strcat", "array_create", "array_length", "array_getelement", "array_findelement", "array_rfindelement"):
                put(a[0], UNKNOWN)
            elif op == "jmp":
                nxt = fr.ip + a[0][1]
            elif op in ("jmpf", "jmpt"):
                c = val(a[0])
                t = truth(c)
                if t is None:
                    t = decided(guards, c)
                jump = fr.ip + a[1][1]
                if t is None:
                    # fork: the other branch goes on the work list
                    other = [f.copy() for f in stack]
                    taken_if_jump = op == "jmpt"
                    other[-1].ip = jump
                    work.append((other, guards + ((c, taken_if_jump),), steps))
                    guards = guards + ((c, not taken_if_jump),)
                elif t == (op == "jmpt"):
                    nxt = jump
            elif op == "return":
                r = val(a[0]) if a else ("k", None)
                stack.pop()
                if stack and fr.dest and fr.dest[0] == "id" and fr.dest[1].lower() != "::nonevar":
                    stack[-1].env[fr.dest[1].lower()] = r
                continue
            elif op == "propget":
                o = val(a[1])
                put(a[2], ("get", a[0][1].lower(), o))
            elif op == "propset":
                o, v = val(a[1]), val(a[2])
                key = ("set", a[0][1].lower(), o, (v,), guards)
                if key not in seen:
                    seen.add(key)
                    effects.append(key)
            elif op in ("callmethod", "callparent", "callstatic"):
                if op == "callstatic":
                    cls, method, dest, args_ = a[0][1].lower(), a[1][1], a[2], [val(x) for x in a[3:]]
                    target = ("static", cls)
                else:
                    method = a[0][1]
                    if op == "callmethod":
                        target, dest, args_ = val(a[1]), a[2], [val(x) for x in a[3:]]
                    else:
                        target, dest, args_ = fr.self, a[1], [val(x) for x in a[2:]]
                m = method.lower()
                callee = None
                if op == "callparent":
                    pobj = scripts.get(fr.obj["parent"])
                    if pobj:
                        callee = scripts.find(pobj["name"], method)
                elif target == fr.self and target[0] != "static" and m not in ("gotostate", "getstate", "onbeginstate", "onendstate"):
                    callee = scripts.find(owner or fr.obj["name"], method, fr.state)
                if callee and callee[1] and not callee[1]["native"] and len(stack) < 6:
                    fr.ip = nxt  # (where the callee returns to)
                    stack.append(Frame(callee[0], callee[1], fr.self, fr.props, args_, dest=dest, state=fr.state))
                    continue
                if op == "callstatic" and cls == "game" and m == "getplayer":
                    r = ("player",)
                elif m == "getowningquest":
                    r = ("form", owner_quest(fr.self)) if owner_quest(fr.self) else ("call", m, target, ())
                elif m in ALIAS_REF and target[0] == "alias":
                    r = ("aref", target[1], target[2])
                elif m == "getactorbase" and target == ("player",):
                    r = ("pbase",)
                else:
                    r = ("call", m, target, tuple(args_)) if op != "callstatic" else ("static", cls, m, tuple(args_))
                put(dest, r)
                key = ("call", m, target, tuple(args_), guards)
                if key not in seen:
                    seen.add(key)
                    effects.append(key)
            fr.ip = nxt
        paths += 1
    return effects


def decided(guards, c):
    """A condition this path has already branched on (or its negation): the same answer again."""
    for g, taken in guards:
        if g == c:
            return taken
        if c[0] == "not" and c[1] == g:
            return not taken
        if g[0] == "not" and g[1] == c:
            return not taken
    return None


def owner_quest(selfsym):
    if selfsym[0] in ("scene", "info", "package"):   # (a package: ("package", form, owner quest): Package.GetOwningQuest)
        return selfsym[2]
    if selfsym[0] == "alias":
        return selfsym[1]
    if selfsym[0] == "form":
        return selfsym[1]
    return None


# --- the story model: who sets each stage, what each stage does, what scenes wait on -------------------------------

ENABLE = {"enable", "enablenowait", "trytoenable"}
DISABLE = {"disable", "disablenowait", "trytodisable"}
PLAYER_IMPLICIT = {"disableplayercontrols", "enableplayercontrols", "setplayeraidriven", "forcefirstperson", "forcethirdperson",
                   "setinchargen", "showfirstpersongeometry", "sethudcartmode", "fadeoutgame", "vrfadeoutgame", "playerdelayedmoveto",
                   "playermovetofacing", "playerattachtoactor", "playerfollowactor", "fasttravel", "teachword", "unlockword",
                   "enablefasttravel", "playerallowupdatehmd", "playerquickexitcart"}
MOVES = {"moveto", "movetonode", "playerdelayedmoveto", "playermovetofacing", "fasttravel", "playerattachtoactor", "playerfollowactor"}
LATENT = {"wait", "moveto", "movetonode", "fadeoutgame", "vrfadeoutgame", "playerdelayedmoveto", "playermovetofacing",
          "translateto", "splinetranslateto", "setopen", "disable", "enable", "playanimationandwait", "wait"}
OBJECT_EVENTS = {"onopen": "opens it", "onactivate": "activates it", "oncontainerchanged": "picks it up or moves it",
                 "onitemadded": "gets the item", "onitemremoved": "takes an item from it", "onread": "reads it", "onequipped": "equips it",
                 "onunequipped": "unequips it", "onsit": "sits on it", "ongetup": "gets up from it", "onclose": "closes it",
                 "onlockstatechanged": "unlocks it", "onobjectequipped": "equips something"}
BODY_EVENTS = {"ondeath": "death", "ondying": "death", "onhit": "hit", "oncombatstatechanged": "combat", "onenterbleedout": "bleedout"}
SPACE_EVENTS = {"ontriggerenter": "enter", "ontriggerleave": "leave", "oncellattach": "cell attach", "oncellload": "cell load",
                "onload": "load", "onunload": "unload", "onlocationchange": "location change", "oncelldetach": "cell detach"}
# where a script's engine calls take effect in a party (module docstring)
RUN_WHERE = {"fragment": "server + every game (world state, the player) / the actor's owner; the world host runs it itself too",
             "scene": "the world host's game only", "info": "the talking player's game only", "ref": "every game, each against its own player",
             "alias": "every game where the alias is filled, each against its own player", "quest": "every game (quest script)"}


class Story:
    def __init__(self, ix, scripts):
        self.ix, self.sc = ix, scripts
        self.refs, self.names = ix["refs"], ix["names"]
        self._mentions = None
        self._fx = {}

    # names and places
    def name(self, f):
        if f == PLAYER:
            return "Player"
        r = self.refs.get(f)
        if r:
            base = self.names.get(r.get("base"), ("", ""))
            return r.get("edid") or f"{base[1] or base[0]}"
        return self.names.get(f, ("", f))[1] or f

    def where(self, f):
        r = self.refs.get(f)
        if not r:
            return ""
        cell = self.names.get(r.get("cell"), ("", ""))[1]
        pos = r.get("pos")
        return f"{cell or r.get('cell')}" + (f" ({pos[0]},{pos[1]},{pos[2]})" if pos else "")

    def alias(self, quest, aid):
        q = self.ix["quests"].get(quest)
        for a in (q or {}).get("aliases", []):
            if a["id"] == aid:
                return a
        return None

    def alias_name(self, quest, aid):
        a = self.alias(quest, aid)
        qn = self.ix["quests"].get(quest, {}).get("editor_id", quest)
        return f"{qn}.{a['name'] if a else '?'}({aid})"

    def player_alias(self, quest, aid):
        a = self.alias(quest, aid)
        return bool(a and a.get("forced_ref") == PLAYER)

    def alias_ref(self, quest, aid):
        a = self.alias(quest, aid) or {}
        return a.get("forced_ref") or a.get("unique_actor_ref")

    def sym(self, s):
        """A symbol as text."""
        k = s[0]
        if k == "k":
            return repr(s[1]) if not isinstance(s[1], str) else f"'{s[1]}'"
        if k == "player":
            return "the player"
        if k == "pbase":
            return "the player's base"
        if k == "form":
            return f"{self.name(s[1])}[{s[1]}]"
        if k in ("alias", "aref"):
            return ("player alias " if self.player_alias(s[1], s[2]) else "") + self.alias_name(s[1], s[2])
        if k == "param":
            return s[1]
        if k == "var":
            return f"script var {s[1]}"
        if k == "call":
            return f"{self.sym(s[2])}.{s[1]}({', '.join(self.sym(x) for x in s[3])})"
        if k == "static":
            return f"{s[1]}.{s[2]}({', '.join(self.sym(x) for x in s[3])})"
        if k == "get":
            return f"{self.sym(s[2])}.{s[1]}"
        if k == "cmp":
            return f"{self.sym(s[2])} {dict(cmp_eq='==', cmp_lt='<', cmp_le='<=', cmp_gt='>', cmp_ge='>=')[s[1]]} {self.sym(s[3])}"
        if k == "not":
            return f"not {self.sym(s[1])}"
        if k in ("ref", "scene", "info"):
            return f"{self.name(s[1])}[{s[1]}]"
        return "?"

    # scripts run symbolically
    def fragment_effects(self, script, function, props, selfsym, owner=None):
        key = (script.lower(), function.lower(), id(props))
        if key in self._fx:
            return self._fx[key]
        o = self.sc.get(script)
        out = []
        props = {**self.sc.defaults(script), **props}
        if o:
            _, fn = self.sc.find(script, function)
            if fn:
                out = run(self.sc, o, fn, selfsym, props, owner=script)
        self._fx[key] = out
        return out

    def quest_fragments(self, qid):
        """-> {stage: [(log index, function, effects)]} for the quest's QF script."""
        q = self.ix["quests"][qid]
        v = q.get("vmad") or {}
        file = v.get("fragment_file")
        props = {}
        for sc in v.get("scripts", []):
            if file and sc["name"].lower() == file.lower():
                props = bind_props(sc["props"])
        out = defaultdict(list)
        for fr in v.get("fragments", []):
            out[fr["stage"]].append((fr["log"], fr["function"], self.fragment_effects(fr["script"] or file, fr["function"], props, ("form", qid))))
        return out

    def scene_fragments(self, sid):
        s = self.ix["scenes"][sid]
        v = s.get("vmad") or {}
        props = {}
        for sc in v.get("scripts", []):
            props.update(bind_props(sc["props"]))
        out = []
        for fr in v.get("fragments", []):
            out.append((fr["when"], fr["phase"], fr["function"], self.fragment_effects(fr["script"], fr["function"], props, ("scene", sid, s["quest"]))))
        return out

    def mentions(self):
        """quest -> the references, base objects, quest aliases, scenes and topic infos whose scripts name it."""
        if self._mentions is not None:
            return self._mentions
        m = defaultdict(lambda: defaultdict(list))

        def quests_in(props):
            out = set()
            for p in props.values():
                vals = p["value"] if p["type"] == 11 else [p["value"]] if p["type"] == 1 else []
                for v in vals:
                    if v and v.get("form") in self.ix["quests"]:
                        out.add(v["form"])
            return out

        bases = self.ix["bases"]
        base_refs = defaultdict(list)
        for f, r in self.refs.items():
            bs = bases.get(r.get("base"), {}).get("scripts") or []
            own = {sc["name"].lower(): sc for sc in r.get("scripts", [])}
            # a reference's script = its base object's, with the reference's own property values on top
            merged = []
            for sc in bs:
                o = own.pop(sc["name"].lower(), None)
                if o is None:
                    base_refs[r["base"]].append(f)
                    continue
                merged.append({"name": o["name"], "props": {**sc["props"], **o["props"]}})
            merged += own.values()
            for sc in merged:
                for q in quests_in(sc["props"]):
                    m[q]["ref"].append((f, sc))
        for b, refs in base_refs.items():
            for sc in bases[b]["scripts"]:
                for q in quests_in(sc["props"]):
                    for f in refs[:4]:  # (a generic base's every copy says the same: a few stand for all)
                        m[q]["ref"].append((f, sc))
        for qid, q in self.ix["quests"].items():
            v = q.get("vmad") or {}
            for al in v.get("alias_scripts", []):
                for sc in al["scripts"]:
                    m[qid]["alias"].append((qid, al["alias"], sc))
                    for oq in quests_in(sc["props"]) - {qid}:
                        m[oq]["alias"].append((qid, al["alias"], sc))
            for sc in v.get("scripts", []):
                if sc["name"].lower() == (v.get("fragment_file") or "").lower():
                    for oq in quests_in(sc["props"]) | {qid}:
                        m[oq]["frag"].append(qid)
                else:
                    m[qid]["quest"].append((qid, sc))
                    for oq in quests_in(sc["props"]) - {qid}:
                        m[oq]["quest"].append((qid, sc))
        for iid, info in self.ix["infos"].items():
            dq = (self.ix["dials"].get(info["dial"]) or {}).get("quest")
            qs = {dq} if dq else set()
            for sc in info["vmad"]["scripts"]:
                qs |= quests_in(sc["props"])
            for q in qs:
                m[q]["info"].append((iid, info))
        for sid, s in self.ix["scenes"].items():
            qs = {s["quest"]} if s["quest"] else set()
            for sc in (s.get("vmad") or {}).get("scripts", []):
                qs |= quests_in(sc["props"])
            for q in qs:
                m[q]["scene"].append(sid)
        self._mentions = m
        return m

    def event_effects(self, script, props, selfsym):
        """Each event handler of a script with what it does: [(event, effects)]."""
        out = []
        props = {**self.sc.defaults(script), **props}
        for o, st, fname, fn in self.sc.events(script):
            out.append((fname, st, run(self.sc, o, fn, selfsym, props, owner=script)))
        return out


def stage_calls(effects, quest):
    """SetStage calls in effects on `quest`: [(stage, guards)]."""
    out = []
    for kind, m, target, args, guards in effects:
        if kind == "call" and m in ("setstage", "setcurrentstageid") and target == ("form", quest) and args and args[0][0] == "k" \
                and isinstance(args[0][1], int):
            out.append((args[0][1], guards))
    return out


def gates(story, guards, quest):
    """What a path's guards ask of the world, as plain facts: who may set it off, which stages must be done."""
    g = {"actors": set(), "player": False, "stages": set(), "not_stages": set(), "stage_cmp": set(), "count": False,
         "vars": set(), "other": set()}
    for c, taken in guards:
        if c[0] == "cmp" and c[1] == "cmp_eq" and taken:
            a, b = c[2], c[3]
            for x, y in ((a, b), (b, a)):
                if x[0] == "param" or (x[0] == "call" and x[1] == "getactorbase" and x[2][0] == "param"):
                    if y[0] in ("player", "pbase"):
                        g["player"] = True
                    elif y[0] in ("aref", "alias"):
                        if story.player_alias(y[1], y[2]):
                            g["player"] = True
                        else:
                            g["actors"].add(story.sym(y))
                    elif y[0] == "form":
                        g["actors"].add(story.sym(y))
        sub = c[1] if c[0] == "not" else c
        neg = c[0] == "not"
        if sub[0] == "cmp" and sub[2][0] == "call" and sub[2][1] == "getstagedone" and sub[3][0] == "k":
            pass
        if sub[0] == "call" and sub[1] == "getstagedone" and sub[3] and sub[3][0][0] == "k":
            (g["stages"] if taken != neg else g["not_stages"]).add((story.sym(sub[2]), sub[3][0][1]))
        elif sub[0] == "cmp":
            for side in (sub[2], sub[3]):
                if side[0] == "call" and side[1] == "getstagedone":
                    st = side[3][0][1] if side[3] and side[3][0][0] == "k" else "?"
                    other = sub[3] if side is sub[2] else sub[2]
                    want = (other == ("k", 1) or other == ("k", True)) == (taken != neg)
                    (g["stages"] if want else g["not_stages"]).add((story.sym(side[2]), st))
                elif side[0] == "call" and side[1] in ("getstage", "getcurrentstageid"):
                    g["stage_cmp"].add(f"{story.sym(sub) if not neg else 'not ' + story.sym(sub)} is {taken}")
                elif side[0] == "var" and "count" in side[1].lower():
                    g["count"] = True
                elif side[0] == "get":
                    g["vars"].add(f"{story.sym(side)}")
        if sub[0] == "call" and sub[1] not in ("getstagedone",) and sub[2][0] != "param":
            if sub[1] in ("isincombat", "isdead", "isdisabled", "getitemcount", "isinfaction", "hasperk", "iswordunlocked",
                          "haslos", "getdistance", "isinlocation", "getcurrentlocation", "isinscene", "isinkillmove"):
                g["other"].add(f"{story.sym(sub)} is {taken}")
        if sub[0] == "call" and sub[2][0] == "param" and sub[1] in ("isinfaction", "getitemcount", "isincombat", "hasperk"):
            g["other"].add(f"{story.sym(sub)} is {taken}")
    return g


def join_gates(story, guard_sets, quest):
    """The gates every path to a call shares (an AND over the paths' facts is too strict for OR'd actor lists:
    actors are a union)."""
    gs = [gates(story, gd, quest) for gd in guard_sets] or [gates(story, (), quest)]
    out = {"actors": set().union(*[x["actors"] for x in gs]), "player": any(x["player"] for x in gs),
           "player_only": all(x["player"] and not x["actors"] for x in gs),
           "stages": set.intersection(*[x["stages"] for x in gs]), "not_stages": set.intersection(*[x["not_stages"] for x in gs]),
           "stage_cmp": set.intersection(*[x["stage_cmp"] for x in gs]), "count": all(x["count"] for x in gs) and len(gs) > 0,
           "vars": set.union(*[x["vars"] for x in gs]), "other": set.intersection(*[x["other"] for x in gs])}
    return out


def collect(story, qid):
    """Everything about one quest the rules read."""
    ix, m = story.ix, story.mentions()[qid]
    q = ix["quests"][qid]
    setters = defaultdict(list)  # stage -> [setter]
    calls = []  # every engine call by anything that belongs to the quest: (where kind, source, stage or None, effect)

    def add_calls(kind, src, stage, effects, extra=None):
        for e in effects:
            calls.append({"kind": kind, "src": src, "stage": stage, "e": e, **(extra or {})})

    frags = {}
    for oq in set(m.get("frag", [])) | {qid}:
        fr = story.quest_fragments(oq)
        if oq == qid:
            frags = fr
        for stage, items in fr.items():
            for log, fn, effects in items:
                for st, guards in stage_calls(effects, qid):
                    setters[st].append({"kind": "fragment", "src": f"{ix['quests'][oq]['editor_id']} {stage} {fn}", "quest": oq,
                                        "from_stage": stage if oq == qid else None, "guards": [guards]})
                if oq == qid:
                    add_calls("fragment", f"{fn}", stage, effects, {"log": log})
    for sid in m.get("scene", []):
        s = ix["scenes"][sid]
        for when, phase, fn, effects in story.scene_fragments(sid):
            for st, guards in stage_calls(effects, qid):
                setters[st].append({"kind": "scene", "src": f"{s['edid']}[{sid}] phase {phase} {fn}", "scene": sid, "phase": phase,
                                    "guards": [guards]})
            if s["quest"] == qid:
                add_calls("scene", f"{s['edid']}[{sid}] {fn}", None, effects, {"scene": sid})
    for f, sc in m.get("ref", []):
        props = bind_props(sc["props"])
        for ev, state, effects in story.event_effects(sc["name"], props, ("ref", f)):
            by = defaultdict(list)
            for st, guards in stage_calls(effects, qid):
                by[st].append(guards)
            for st, gl in by.items():
                setters[st].append({"kind": "ref", "src": f, "script": sc["name"], "event": ev, "guards": gl, "props": sc["props"]})
            add_calls("ref", f"{story.name(f)}[{f}] {sc['name']}.{ev}", None, effects, {"ref": f, "event": ev})
    for aq, aid, sc in m.get("alias", []):
        props = bind_props(sc["props"])
        for ev, state, effects in story.event_effects(sc["name"], props, ("alias", aq, aid)):
            by = defaultdict(list)
            for st, guards in stage_calls(effects, qid):
                by[st].append(guards)
            for st, gl in by.items():
                setters[st].append({"kind": "alias", "src": story.alias_name(aq, aid), "alias": (aq, aid), "script": sc["name"], "event": ev,
                                    "guards": gl, "props": sc["props"]})
            if aq == qid:
                add_calls("alias", f"{story.alias_name(aq, aid)} {sc['name']}.{ev}", None, effects, {"alias": aid, "event": ev})
    for oq, sc in m.get("quest", []):
        props = bind_props(sc["props"])
        for ev, state, effects in story.event_effects(sc["name"], props, ("form", oq)):
            by = defaultdict(list)
            for st, guards in stage_calls(effects, qid):
                by[st].append(guards)
            for st, gl in by.items():
                setters[st].append({"kind": "quest", "src": f"{ix['quests'][oq]['editor_id']} {sc['name']}", "script": sc["name"], "event": ev,
                                    "guards": gl})
    for iid, info in m.get("info", []):
        dq = (ix["dials"].get(info["dial"]) or {}).get("quest")
        props = {}
        for sc in info["vmad"]["scripts"]:
            props.update(bind_props(sc["props"]))
        for fr in info["vmad"]["fragments"]:
            effects = story.fragment_effects(fr["script"], fr["function"], props, ("info", iid, dq))
            for st, guards in stage_calls(effects, qid):
                setters[st].append({"kind": "info", "src": f"{iid} ({story.names.get(info['dial'], ('', ''))[1] or info['dial']})",
                                    "info": iid, "guards": [guards]})
            if dq == qid:
                add_calls("info", f"topic info {iid} {fr['function']}", None, effects, {"info": iid})
    scenes = [sid for sid in m.get("scene", []) if ix["scenes"][sid]["quest"] == qid]
    complete = min([st for st, es in q.get("entries", {}).items() if any(e["flags"] & 1 for e in es)] or [None], key=lambda v: (v is None, v))
    return {"quest": q, "id": qid, "complete": complete, "setters": setters, "frags": frags, "calls": calls, "scenes": scenes,
            "entries": q.get("entries", {})}


# --- what our client and server already do (read from their sources, so the report follows the code) ---------------

def coverage(repo):
    out = {"decisions": set(), "side_doors": {}, "world_effects": set(), "shuts_radius": None, "stage_gap_ms": None, "host_first_ms": None}
    try:
        st = (repo / "server-rs/src/story.rs").read_text()
        for blk in re.findall(r"Decision\s*\{\s*quest:\s*0x([0-9A-Fa-f]+).*?options:\s*&\[(.*?)\]\s*,?\s*\}", st, re.S):
            for stage in re.findall(r"\((\d+),", blk[1]):
                out["decisions"].add((blk[0].upper().zfill(8), int(stage)))
        qc = (repo / "client/src/Quests.cpp").read_text()
        for q, stage, door in re.findall(r"\{\s*0x([0-9A-Fa-f]{8}),\s*(\d+),\s*0x([0-9A-Fa-f]{8})\s*\}", qc):
            out["side_doors"][door.upper()] = (q.upper(), int(stage))
        for q, stage, ref in re.findall(r"\{\s*0x([0-9A-Fa-f]{8}),\s*(\d+),\s*0x([0-9A-Fa-f]{8}),\s*\"", qc):
            out["world_effects"].add(ref.upper())
        m = re.search(r"GetDistance\(player->GetPosition\(\)\) < ([0-9.]+)f", qc)
        out["shuts_radius"] = float(m.group(1)) if m else None
        m = re.search(r"kStageGap = std::chrono::milliseconds\((\d+)\)", qc)
        out["stage_gap_ms"] = int(m.group(1)) if m else None
        mr = (repo / "server-rs/src/main.rs").read_text()
        m = re.search(r"HOST_FIRST: Duration = Duration::from_millis\((\d+)\)", mr)
        out["host_first_ms"] = int(m.group(1)) if m else None
    except OSError:
        pass
    return out


# --- the rules ------------------------------------------------------------------------------------------------------

SEV_ORDER = {"blocking": 0, "likely": 1, "covered": 2, "cosmetic": 3}
CLASSES = {1: "a story enable/disable shuts a way a player still needs",
           2: "a branch players can take differently",
           3: "a scene waits on an actor's package",
           4: "stages that arrive together, the later one reading what the earlier one's fragment sets",
           5: "a stage waits on someone doing something to an object or being somewhere with an NPC",
           6: "only the local player (Game.GetPlayer / the player alias) counts, or the player's controls/position",
           7: "an effect that happens in one game only (scene/dialogue fragments, NPC-used objects)"}
BLOCKER = re.compile(r"collision|blocker|rubble|debris|barricade|barrier|portcullis|gate|collapse|cavein|wall", re.I)
WALKWAY = re.compile(r"bridge|stair|walkway|plank|ramp|ladder|catwalk", re.I)
BLOCKS = re.compile(r"rubble|debris|collapse|stoneblock|blocker|collision|barricade|cavein|portcullis", re.I)
WARP = ("warp the party (last resort; gentle only: fade to black and move a player only once they stand still or look away, "
        "or offer it as a prompt 'Join the party? [yes]', never a sudden snap)")


class Rules:
    def __init__(self, story, cov, collected=()):
        self.st, self.cov, self.out = story, cov, []
        self._passages = {}
        self.triggers = defaultdict(list)  # cell -> (quest, stage, ref) of the scanned quests' reference setters
        for d in collected:
            for stage, ss in d["setters"].items():
                for x in ss:
                    if x["kind"] == "ref":
                        self.triggers[story.refs.get(x["src"], {}).get("cell")].append((d["id"], stage, x["src"]))

    def add(self, d, cls, sev, stages, records, title, mechanism, rule, covered="", warp=False):
        self.out.append({"quest": d["quest"]["editor_id"], "quest_id": d["id"], "class": cls, "severity": sev,
                         "stages": sorted(set(s for s in stages if s is not None)), "records": records, "title": title,
                         "mechanism": mechanism, "rule": rule, "covered": covered, "warp": warp})

    def target_ref(self, d, s):
        if s[0] == "form" and s[1] in self.st.refs:
            return s[1]
        if s[0] in ("alias", "aref"):
            a = self.st.alias(s[1], s[2]) or {}
            return a.get("forced_ref")
        return None

    def states(self, ref, enable):
        """ref -> disabled? for a story enable/disable of `ref` and everything following it (enable parents)."""
        out, todo = {}, [(ref, not enable)]
        while todo:
            r, off = todo.pop()
            if r in out:
                continue
            out[r] = off
            for kid, opposite in self.st.ix["esp_children"].get(r, []):
                todo.append((kid, off != bool(opposite)))
        return out

    def disabled_by(self, ref, enable):
        return [r for r, off in self.states(ref, enable).items() if off]

    def later_setters_in(self, d, cell, after):
        """Triggers of this quest's later stages (or of any other scanned quest) in a cell."""
        n = 0
        for qid, stage, ref in self.triggers.get(cell, []):
            if qid != d["id"] or after is None or stage > after:
                n += 1
        return n

    # 1: a way shut
    def ways(self, d):
        cov = self.cov
        for c in d["calls"]:
            kind, m, target, args, guards = c["e"]
            if kind != "call" or m not in ENABLE | DISABLE:
                continue
            ref = self.target_ref(d, target)
            if not ref:
                continue
            enable = m in ENABLE
            for door in self.disabled_by(ref, enable):
                r = self.st.refs[door]
                if not r.get("xtel"):
                    continue
                dest = self.st.refs.get(r["xtel"], {}).get("cell")
                later = self.later_setters_in(d, dest, c["stage"]) if dest else 0
                via = "" if door == ref else f" (its enable child{', opposite' if enable else ''})"
                host_only = c["kind"] in ("scene", "info")
                own = self.later_setters_in(d, r.get("cell"), c["stage"])
                done = d["complete"] is not None and c["stage"] is not None and c["stage"] >= d["complete"]
                sev = "likely" if done and later else "blocking" if later else "likely" if own else "cosmetic"
                covered = (f"partly: ShutsOurWay (c630ff1, 9c002e9) holds a server-sent enable/disable that would shut a load door within "
                           f"{cov['shuts_radius']:.0f} of a non-host player until they are through; the world host runs the fragment itself, unheld"
                           if c["kind"] == "fragment" and cov["shuts_radius"] else
                           "no: a scene/dialogue fragment's call runs in one game only (and is never held)")
                self.add(d, 1, sev, [c["stage"]], [ref, door] + ([r["xtel"]] if r.get("xtel") else []),
                         f"{c['src']}: {m}({self.st.name(ref)}) shuts load door {self.st.name(door)}[{door}]{via}",
                         f"{'Stage ' + str(c['stage']) + ' ' if c['stage'] is not None else ''}{c['src']} calls {m} on "
                         f"{self.st.name(ref)}[{ref}]; load door {door} at {self.st.where(door)} -> {self.st.names.get(dest, ('', dest))[1] or dest} "
                         f"ends up disabled{via}. {later} of the quest's later triggers are in that cell."
                         + (" Runs in one game only." if host_only else "") + (f" (After the quest completes at {d['complete']}: only a straggler is caught.)" if done else ""),
                         "hold the disable until every player is through (or away), in the world host's game too; "
                         "if a player is already shut out, " + WARP, covered, warp=bool(later))
            # a walkway removed, or rubble/collision put in the way (not a door: nothing holds these)
            st_ = self.states(ref, enable)
            base = lambda r: self.st.names.get(self.st.refs.get(r, {}).get("base"), ("", ""))[1]
            label = lambda r: base(r) + " " + (self.st.refs.get(r, {}).get("edid") or "")
            skip = re.compile(r"marker|fx|lever|trigger|activator", re.I)
            gone = [r for r, off in st_.items() if off and WALKWAY.search(label(r)) and not skip.search(label(r))]
            put = [r for r, off in st_.items() if not off and BLOCKS.search(label(r)) and not skip.search(label(r))]
            if gone or put:
                g = self._passages.setdefault((d["id"], c["src"], c["stage"]), {"c": c, "direct": [], "gone": [], "put": [], "via": []})
                g["direct"] += [r for r in gone if r == ref and r not in g["direct"]]
                g["gone"] += [r for r in gone if r != ref]
                g["put"] += put
                g["via"].append(ref)
            # a door shut or locked by the story
        for c in d["calls"]:
            kind, m, target, args, guards = c["e"]
            if kind != "call" or m not in ("lock", "setopen", "setlockeddoorstate"):
                continue
            ref = self.target_ref(d, target)
            r = self.st.refs.get(ref or "", {})
            if not ref or self.st.names.get(r.get("base"), ("",))[0] != "DOOR":
                continue
            closes = (m == "lock" and (not args or args[0] != ("k", False))) or (m == "setopen" and args and args[0] == ("k", False))
            moved = any(x["kind"] == "fragment" and x["stage"] == c["stage"] and x["e"][0] == "call" and x["e"][1] in MOVES and
                        x["e"][2] in (("player",), ("static", "game")) for x in d["calls"])
            if closes and c["kind"] in ("fragment",):
                self.add(d, 1, "likely" if m == "lock" and not moved else "cosmetic", [c["stage"]], [ref],
                         f"{c['src']}: {m}({', '.join(self.st.sym(a) for a in args)}) on door {self.st.name(ref)}[{ref}]",
                         f"The story {'locks' if m == 'lock' else 'shuts'} {self.st.name(ref)} at {self.st.where(ref)}: a player still on the "
                         f"far side {'is locked out' if m == 'lock' else 'has to open it again'}."
                         + (" The same stage moves every player (story.rs ring), so all are on the story's side." if moved else ""),
                         "hold the lock until every player is on the story's side of the door", "no")

    # 6/7: the player moved, controls
    def passages(self, d):
        """One finding per fragment that takes a walkway away or puts blocking pieces down."""
        base = lambda r: self.st.names.get(self.st.refs.get(r, {}).get("base"), ("", ""))[1]
        for (qid, src, stage), g in self._passages.items():
            if qid != d["id"]:
                continue
            n = len(g["gone"]) + len(g["put"])
            sev = "blocking" if g["direct"] else "likely" if n <= 12 else "cosmetic"
            parts = []
            if g["direct"]:
                parts.append(f"takes away {', '.join(self.st.name(r) + '[' + r + ']' for r in g['direct'])}")
            if g["gone"]:
                parts.append(f"removes {len(g['gone'])} walkway pieces ({', '.join(sorted({base(r) for r in g['gone']})[:3])})")
            if g["put"]:
                parts.append(f"puts down {len(g['put'])} blocking pieces ({', '.join(sorted({base(r) for r in g['put']})[:3])})")
            first = (g["direct"] + g["gone"] + g["put"])[0]
            self.add(d, 1, sev, [stage], g["direct"] + sorted(set(g["via"]))[:4],
                     f"{src}: {'; '.join(parts)}",
                     f"{'Stage ' + str(stage) + ' ' if stage is not None else ''}{src} (via {', '.join(self.st.name(v) for v in sorted(set(g['via']))[:3])}) "
                     f"near {self.st.where(first)}: a way through is {'taken away' if g['direct'] or g['gone'] else 'possibly blocked'} for everyone, "
                     f"including players who haven't crossed yet; not a load door, so ShutsOurWay never holds it."
                     + (" A large enable-marker swap: mostly set dressing." if sev == "cosmetic" else ""),
                     "hold it until every player is past it (or out of the cell); if someone is cut off, " + WARP,
                     "no: ShutsOurWay only looks at load doors", warp=bool(g["direct"]))

    def players(self, d):
        moves, controls = [], defaultdict(list)
        for c in d["calls"]:
            kind, m, target, args, guards = c["e"]
            if kind != "call":
                continue
            on_player = target == ("player",) or (target[0] in ("alias", "aref") and self.st.player_alias(target[1], target[2])) or \
                target == ("static", "game")
            if m in MOVES and on_player and (target != ("static", "game") or m != "moveto"):
                dest = args[0] if args else UNKNOWN
                if dest == ("k", None):
                    continue  # (a detach: the end of the same ride)
                moves.append((c, m, dest))
            if m in ("disableplayercontrols", "enableplayercontrols", "setplayeraidriven") and target in (("static", "game"), ("player",)):
                controls[m].append(c)
        ringed = [(c, m, dest) for c, m, dest in moves if c["kind"] == "fragment" and m in ("moveto", "movetonode", "playerdelayedmoveto", "playermovetofacing")]
        if ringed:
            self.add(d, 6, "covered", [c["stage"] for c, _, _ in ringed], [x[2][1] for x in ringed if x[2][0] == "form"][:6],
                     f"{len(ringed)} stage-fragment moves of 'the player' (stages {', '.join(sorted({str(c['stage']) for c, _, _ in ringed}))})",
                     "The server sends a stage fragment's player move to every game, each player to its own spot by the marker.",
                     "every player moves (P4)", "yes: story.rs personalize (ring of spots, navmesh-checked)")
        for c, m, dest in moves:
            if c["kind"] == "fragment" and m in ("moveto", "movetonode", "playerdelayedmoveto", "playermovetofacing"):
                continue  # the server fans it out with a ring of spots (story.rs personalize)
            where = RUN_WHERE.get(c["kind"], "")
            dcell = self.st.refs.get(dest[1], {}).get("cell") if dest[0] == "form" else None
            src_cell = self.st.refs.get(c.get("ref") or "", {}).get("cell")
            far = m != "moveto" and (self.st.ix["cells"].get(dcell) or (src_cell and dcell != src_cell)) or m in ("fasttravel", "playerattachtoactor")
            self.add(d, 6, "blocking" if far else "likely", [c["stage"]], [dest[1]] if dest[0] == "form" else [],
                     f"{c['src']}: {m} moves 'the player' to {self.st.sym(dest)}",
                     f"Runs in {where}: only that game's player is moved{' (into ' + (self.st.names.get(dcell, ('', dcell))[1] or str(dcell)) + ')' if dcell else ''}; "
                     f"the rest of the party stays behind.",
                     ("one rider/traveller: carry the others along (extra seats, or the same travel for each player); else " + WARP
                      if m in ("fasttravel", "playerattachtoactor", "playerfollowactor") else
                      "send it through the server like a stage fragment's move (every player, a ring of spots); else " + WARP),
                     "no (story.rs fans out MoveTo-style moves from stage fragments only)" if c["kind"] != "fragment" else
                     "partly: sent to every game, but nothing gives the others a seat or a matching travel", warp=True)
        dis = [c for c in controls["disableplayercontrols"]]
        ena = [c for c in controls["enableplayercontrols"]]
        reach = lambda k: {"fragment": 3, "ref": 2, "alias": 2, "quest": 2, "scene": 1, "info": 1}.get(k, 0)
        if dis:
            widest_dis = max(reach(c["kind"]) for c in dis)
            widest_en = max([reach(c["kind"]) for c in ena] or [0])
            host_dis = [c for c in dis if c["kind"] in ("scene", "info")]
            for c in host_dis:
                self.add(d, 6, "cosmetic", [c["stage"]], [c.get("scene") or c.get("info") or ""],
                         f"{c['src']}: DisablePlayerControls in {c['kind']} fragment",
                         f"Runs in {RUN_WHERE[c['kind']]}: the others keep their controls while the host's are taken (the scene's framing breaks, "
                         f"nothing stalls).", "fan out to every player near the scene (P1), with the matching enable", "no")
            if widest_dis > widest_en:
                srcs = ", ".join(sorted({c['src'] for c in dis if reach(c['kind']) == widest_dis})[:4])
                self.add(d, 6, "blocking", [c["stage"] for c in dis], [],
                         f"controls taken by {srcs} but given back only in one game",
                         f"DisablePlayerControls runs in {'every game' if widest_dis >= 2 else 'one game'}; every EnablePlayerControls of the quest "
                         f"runs in {'one game (scene/dialogue fragment)' if widest_en == 1 else 'none'}: the other players stay frozen.",
                         "route EnablePlayerControls like its disable (every player), or release controls when the scene ends", "no")

    # 2: branches
    def branches(self, d):
        qid, st = d["id"], self.st
        writes = defaultdict(dict)  # var -> {stage: value}
        for c in d["calls"]:
            kind, m, target, args, guards = c["e"]
            if kind == "set" and target == ("form", qid) and args and args[0][0] == "k" and c["stage"] is not None:
                writes[m][c["stage"]] = args[0][1]
        reads = set()
        for entries in d["entries"].values():
            for e in entries:
                reads |= {c.get("var", "").lstrip(":").lower().replace("_var", "") for c in e["ctda"] if c["func"] == 629}
        for sid in d["scenes"]:
            for p in st.ix["scenes"][sid]["phases"]:
                reads |= {c.get("var", "").lstrip(":").lower().replace("_var", "") for c in p["start"] + p["end"] if c["func"] == 629}
        reads |= st.ix.get("info_var_reads", {}).get(qid, set())
        branch_vars = {v: w for v, w in writes.items() if len(set(w.values())) >= 2 and v in reads}
        branch_stages = {}
        for v, w in branch_vars.items():
            for stage, val in w.items():
                branch_stages[stage] = (v, val)
        place_branch = {}
        for v, w in branch_vars.items():
            stages = sorted(w)
            chooser = []
            for s in stages:
                for x in d["setters"].get(s, []):
                    if x["kind"] in ("ref", "alias", "info"):
                        chooser.append((s, x))
            voted = sum((qid, s) in self.cov["decisions"] for s in stages) >= 2
            recs = sorted({x["src"] for s, x in chooser if x["kind"] == "ref"})
            if chooser:
                how = "; ".join(f"{s} by {x['kind']} {st.name(x['src']) if x['kind'] == 'ref' else x['src']}"
                                f"{'[' + x['src'] + ']' if x['kind'] == 'ref' else ''}" + (f" {x.get('event', '')}" if x.get('event') else "")
                                for s, x in chooser[:8])
                moved = any(x["kind"] == "ref" for s, x in chooser)
                place_branch.update({s: moved or voted for s in stages})
                self.add(d, 2, "covered" if voted else "blocking" if moved else "likely", stages, recs,
                         f"branch on {v} ({', '.join(f'{s}={w[s]}' for s in stages)}) chosen by one player's action",
                         f"Stages {stages} set the quest variable {v} to different values; a player's own action sets them ({how}). "
                         f"Each player can take a different branch in their own game"
                         + (" (by where they walk: the branches are places)" if moved else " (each answers the NPC in their own game; both answers reach the server)")
                         + ", and the first to act decides for everyone.",
                         "party vote on the branch (P7), the losing stage never applied in anyone's game; players who went the other way "
                         "are put on the chosen side (" + WARP + " if no door-side move fits)",
                         ("yes: story.rs DECISIONS votes on it" + ("; Quests.cpp kSideDoors moves a player who came in by the other side" if
                          any(q == qid for q, _ in self.cov['side_doors'].values()) else "")) if voted else "no", warp=not voted)
        # triggers gated on a branch stage being done
        for stage, ss in d["setters"].items():
            for x in ss:
                if x["kind"] not in ("ref", "alias"):
                    continue
                g = join_gates(st, x["guards"], qid)
                for qn, pre in g["stages"]:
                    if pre in branch_stages:
                        v, val = branch_stages[pre]
                        other = [s for s, (vv, vl) in branch_stages.items() if vv == v and vl != val]
                        self.add(d, 2, "blocking" if place_branch.get(pre) else "likely", [stage, pre] + other, [x["src"]] if x["kind"] == "ref" else [],
                                 f"{x['kind']} {st.name(x['src']) if x['kind'] == 'ref' else x['src']}"
                                 f"{'[' + x['src'] + ']' if x['kind'] == 'ref' else ''} sets {stage} once branch stage {pre} is done",
                                 f"{x.get('script', '')}.{x.get('event', '')} needs {pre} done ({v}={val}) in the game where it fires. A player who set "
                                 f"{pre} locally and was then outvoted (the party chose {other}) still has it done there, and this sets {stage} "
                                 f"from the wrong branch's wing{' at ' + st.where(x['src']) if x['kind'] == 'ref' else ''}.",
                                 "never let the losing branch's stage stay done locally (undo it, or block the losing wing's triggers); "
                                 "move such a player to the chosen side",
                                 "partly: kSideDoors moves a player out of the losing wing (MQ101 only)" if any(q == qid for q, _ in self.cov['side_doors'].values()) else "no")
        # per-branch log entries that set enemies on "the player"
        for stage, entries in d["entries"].items():
            for li, e in enumerate(entries):
                vars_ = [c.get("var", "") for c in e["ctda"] if c["func"] == 629]
                if not vars_:
                    continue
                for log, fn, effects in d["frags"].get(stage, []):
                    if log != li:
                        continue
                    aggro = [ef for ef in effects if ef[0] == "call" and (
                        (ef[1] == "startcombat" and any(a == ("player",) for a in ef[3])) or
                        (ef[1] == "setenemy" and any(a[0] == "form" and "player" in st.name(a[1]).lower() for a in ef[3])))]
                    if aggro:
                        who = sorted({st.sym(ef[2]) for ef in aggro})
                        self.add(d, 2, "likely", [stage], [],
                                 f"stage {stage} {fn} (when {', '.join(vars_)}) sets {', '.join(who)} on the player",
                                 "The branch's log entry starts combat with 'the player': the actor's owner's player, who may be in "
                                 "the other wing or not yet arrived; the fight's end (all dead) waits on actors nobody is near.",
                                 "aim the branch's enemies at the nearest player on the chosen side; hold the fight until a player is in reach",
                                 "no")

    # 3: scenes waiting on actors
    def scenes(self, d):
        st = self.st
        for sid in d["scenes"]:
            s = st.ix["scenes"][sid]
            actions = {a["index"]: a for a in s["actions"]}
            for p in s["phases"]:
                for c in p["end"]:
                    if c["func"] != 550:
                        continue
                    a = actions.get(c["p2"])
                    if not a or a["type"] != "package" or a["alias"] < 0:
                        continue
                    al = st.alias(d["id"], a["alias"]) or {}
                    if al.get("forced_ref") == PLAYER:
                        continue
                    pk = ", ".join(f"{st.names.get(x, ('', x))[1]}[{x}]" for x in a["packages"])
                    flying = re.search(r"alduin|dragon|odahviing|paarthurnax|mirmulnir", al.get("name", ""), re.I)
                    self.add(d, 3, "likely" if flying else "covered", self.scene_stages(d, sid), [sid] + a["packages"],
                             f"scene {s['edid']} phase {p['index']} waits for {al.get('name')}({a['alias']})'s package {pk}",
                             f"The phase ends only when action {a['index']} (package {pk}) completes. The scene runs in the world host's game; "
                             f"if {al.get('name')} is a replica there (another game reported it first, or the host's copy wasn't loaded) the package "
                             f"never completes and the scene holds the quest" + (" (a flying actor: its landing is the completion)" if flying else "") + ".",
                             "host-only authority for a scene's actors while the scene runs",
                             f"partly: HOST_FIRST ({self.cov['host_first_ms']} ms, e6191c5) + kSettle keep a just-enabled actor the host's; "
                             f"the host takes over any actor it reports. Not covered: an actor already owned by a non-host when the scene starts")
            # scenes whose phases wait on "the player" (completion conditions), or play only for them (start conditions)
            waits, gated = [], []
            for p in s["phases"]:
                for part, bucket in (("end", waits), ("start", gated)):
                    for c in p[part]:
                        if c.get("ref") == PLAYER or (c["run_on"] == 5 and st.player_alias(d["id"], c["p3"])) or \
                                (c["aliases"] and st.player_alias(d["id"], c["p1"])) or (c["p1"] == 0x14 and not c["aliases"]):
                            bucket.append(f"{p['index']} ({cfunc_names().get(c['func'], 'func ' + str(c['func']))})")
                            break
            if waits:
                self.add(d, 6, "likely", self.scene_stages(d, sid), [sid],
                         f"scene {s['edid']} waits on the player in {len(waits)} phase(s): {'; '.join(waits[:5])}" + (" ..." if len(waits) > 5 else ""),
                         "The scene runs in the world host's game: its phases end only when the host's player is near/in/doing what they test; "
                         "another player standing there doesn't count.",
                         "any player counts as the player for scene conditions (true if it holds for any party member)", "no", warp=False)
            if gated:
                self.add(d, 6, "cosmetic", self.scene_stages(d, sid), [sid],
                         f"scene {s['edid']} plays {len(gated)} phase(s) only if the player is near: {'; '.join(gated[:4])}",
                         "Start conditions on the host's player: phases are skipped when the host is elsewhere, even if others are there.",
                         "any player counts as the player for scene conditions", "no")
            for a in s["actions"]:
                al = st.alias(d["id"], a["alias"]) or {}
                if a["type"] == "dialogue" and al.get("forced_ref") == PLAYER and a["topic"] not in (None, "00000000"):
                    self.add(d, 6, "cosmetic", self.scene_stages(d, sid), [sid, a["topic"]],
                             f"scene {s['edid']} has the player speak (action {a['index']}, topic {a['topic']})",
                             "Only the host's player says the line in the host's game.", "fine as is (one speaker, P3)", "")
                    break

    def scene_stages(self, d, sid):
        out = []
        for stage, ss in d["setters"].items():
            if any(x.get("scene") == sid for x in ss):
                out.append(stage)
        for stage, items in d["frags"].items():
            for log, fn, effects in items:
                if any(e[0] == "call" and e[1] in ("start", "forcestart") and e[2] == ("form", sid) for e in effects):
                    out.append(stage)
        return out

    # 4: stages together
    def together(self, d):
        qid, st = d["id"], self.st
        sets_var = defaultdict(set)  # var -> stages whose fragments set it
        alias_fill = defaultdict(set)  # alias id -> stages whose fragments fill it
        latent = defaultdict(set)
        for c in d["calls"]:
            kind, m, target, args, guards = c["e"]
            if c["kind"] != "fragment" or c["stage"] is None:
                continue
            if kind == "set" and target == ("form", qid):
                sets_var[m].add(c["stage"])
            if kind == "call" and m in ("forcerefto", "forcereftoifempty") and target[0] == "alias":
                alias_fill[target[2]].add(c["stage"])
            if kind == "call" and m in LATENT:
                latent[c["stage"]].add(m)
        chain = defaultdict(set)  # stage -> stages its fragments set
        for stage, ss in d["setters"].items():
            for x in ss:
                if x["kind"] == "fragment" and x.get("from_stage") is not None:
                    chain[x["from_stage"]].add(stage)
        def reach(s0):
            seen, todo = set(), [s0]
            while todo:
                for t in chain.get(todo.pop(), ()):
                    if t not in seen:
                        seen.add(t)
                        todo.append(t)
            return seen

        readers = defaultdict(set)  # ("var", name) or ("alias", id) -> stages whose log entries read it
        for stage, entries in d["entries"].items():
            for e in entries:
                for c in e["ctda"]:
                    if c["func"] == 629:
                        readers[("var", c.get("var", "").lstrip(":").lower().replace("_var", ""))].add(stage)
                    elif c["func"] == 566 and c["aliases"]:
                        readers[("alias", c["p1"])].add(stage)
        gap = self.cov["stage_gap_ms"]
        for (kind, name), rs in sorted(readers.items(), key=str):
            if kind == "var":
                writers = {s for v, ss in sets_var.items() if v.lower() == name for s in ss}
                what = f"quest variable {name}"
            else:
                writers = alias_fill.get(name, set())
                what = f"alias {st.alias_name(qid, name)}"
            writers -= rs
            if not writers:
                continue
            chained = sorted({(w, r) for w in writers for r in rs if r in reach(w)})
            slow = sorted(set().union(*[latent[w] for w, _ in chained] or [set()]) & {"wait", "moveto", "fadeoutgame", "playerdelayedmoveto"})
            sev = ("likely" if slow else "covered") if gap else "blocking"
            self.add(d, 4, sev, sorted(writers | rs), [],
                     f"{len(rs)} stages' log entries read {what}, set by stage(s) {sorted(writers)}' fragments"
                     + (f"; chained: {', '.join(f'{w}->{r}' for w, r in chained[:6])}" if chained else ""),
                     f"Stages {sorted(rs)} pick their log entry by {what}. If one arrives before the fragment that sets it has run "
                     f"(stages applied together: a chain {chained[:3] if chained else ''}, a catch-up after joining, a vote), no entry matches and "
                     f"its fragment never runs." + (f" A writer's fragment makes latent calls ({', '.join(slow)}), so it can outlast a fixed gap." if slow else ""),
                     "apply a quest's stages one at a time, each once the previous one's fragment has finished",
                     (f"yes: the world host sets one server stage per quest every {gap} ms (3693992); the server mirrors quest variables "
                      f"to the other games (ShieldKin.SetVar)" + ("; a fixed gap, not 'the fragment finished'" if slow else "")) if gap else "no")

    # 5/6: what sets each stage
    def setters(self, d):
        qid, st = d["id"], self.st
        player_trigs, npc_trigs = [], []
        for stage, ss in sorted(d["setters"].items()):
            # (a later stage's or the debug stage 0's fragment setting it is a skip, not another way to it)
            alternatives = sum(1 for x in ss if not (x["kind"] == "fragment" and x.get("from_stage") is not None and
                                                     (x["from_stage"] > stage or x["from_stage"] == 0)))
            for x in ss:
                if x["kind"] not in ("ref", "alias"):
                    continue
                g = join_gates(st, x["guards"], qid)
                ev = (x.get("event") or "").lower()
                obj = x["src"] if x["kind"] == "ref" else None
                base = st.names.get(st.refs.get(obj or "", {}).get("base"), ("", ""))[1] if obj else ""
                aname = x["src"] if x["kind"] == "alias" else f"{st.name(obj)}[{obj}]"
                where = f" at {st.where(obj)}" if obj else ""
                needs = [f"{qn.split('[')[0]} {s} done" for qn, s in sorted(g["stages"], key=str)]
                pre = f" (needs {', '.join(needs)})" if needs else ""
                # an NPC must use it
                if obj is None and x["kind"] == "alias":
                    obj = st.alias_ref(*x["alias"])
                    base = st.names.get(st.refs.get(obj or "", {}).get("base"), ("", ""))[1] if obj else ""
                kids = st.ix.get("act_children", {}).get(obj, []) if obj else []
                if ev == "onactivate" and g["player_only"] and kids:
                    shuts = [k for k in kids if st.names.get(st.refs.get(k, {}).get("base"), ("",))[0] == "DOOR" or
                             BLOCKS.search(st.name(k)) or WALKWAY.search(st.name(k)) or re.search(r"gate|door|bridge", st.name(k), re.I)]
                    self.add(d, 7, "blocking" if shuts else "likely", [stage], [obj] + kids[:4],
                             f"{aname} ({base}) sets {stage} when {'an NPC (a NoPlayer base: players cannot use it)' if 'noplayer' in base.lower() else 'a player'} "
                             f"pulls it; it also works {', '.join(st.name(k) + '[' + k + ']' for k in kids[:3])}",
                             f"{x['script']}.{x['event']}{where}{pre}. The stage reaches everyone, but the activation of what it drives (activate "
                             f"parent) happens only in the game where it was pulled{' (the NPC owner: the world host)' if 'noplayer' in base.lower() else ''}: in the others "
                             f"{'the way stays shut' if shuts else 'it stays as it was'}.",
                             "replicate a story activation's effect (the driven reference's open/animation state) to every game",
                             "no: no game shares activation or door state", warp=bool(shuts))
                    continue
                if ev == "onactivate" and not g["player_only"] and ("noplayer" in base.lower() or not g["player"]):
                    drives = ", ".join(f"{st.name(k)}[{k}]" for k in kids[:4])
                    self.add(d, 7, "blocking" if alternatives == 1 and kids else "likely", [stage], ([obj] if obj else []) + kids[:4],
                             f"{aname} ({base}) sets {stage} when activated by anyone: an NPC's package uses it",
                             f"{x['script']}.onActivate{where}{pre}. The NPC who pulls it does so only in its owner's game (the world host's); the stage "
                             f"is reported from there, but what the activation itself does (the object's own animation and the things it drives) "
                             f"happens only in that game{' (it activates ' + drives + ')' if drives else ''}. In the others it stays as it was.",
                             "replicate the activation (or its result) to every game, as kWorldEffects does for furniture",
                             "partly: the stage reaches everyone; kWorldEffects replicates only MQ101DragonAttack 40's wall" if obj not in self.cov["world_effects"] else "yes: kWorldEffects")
                    continue
                if g["count"] or (g["player"] and g["actors"] and ev == "ontriggerenter"):
                    self.add(d, 5, "blocking" if alternatives == 1 else "likely", [stage], [obj] if obj else [],
                             f"{aname} sets {stage} when the player and {', '.join(sorted(g['actors']))} are inside together",
                             f"{x['script']}.{x['event']}{where}{pre}: every listed target must be in the box at once, in the game where it is "
                             f"checked. Each game checks its own player with its copy of the NPC (a replica outside the host's game, driven to the "
                             f"host's copy), so it fires only where one player and that NPC's copy meet.",
                             "any player counts as the player for this trigger; count the NPC where its owner sees it",
                             "partly: any game reports the stage; nothing makes the NPC's replica and a non-host player meet", warp=True)
                    continue
                if ev in OBJECT_EVENTS and (g["player"] or ev in ("onopen", "onread", "oncontainerchanged", "onitemadded")):
                    self.add(d, 5, "cosmetic" if alternatives > 1 else "covered", [stage], [obj] if obj else [],
                             f"{aname} sets {stage} when a player {OBJECT_EVENTS[ev]}{pre}",
                             f"{x['script']}.{x['event']}{where}: any player doing it in their own game reports the stage. The object's state "
                             f"(opened, emptied) changes in that game only, and what the player takes goes to that player alone.",
                             "any player counts as the player", "yes: any game reports a stage its scripts set (Story.cpp)")
                    continue
                if g["actors"] and not g["player"]:
                    npc_trigs.append((stage, aname, sorted(g["actors"])))
                    continue
                if g["player"] and ev in SPACE_EVENTS:
                    local = list(g["stage_cmp"]) + list(g["other"]) + list(g["vars"])
                    player_trigs.append((stage, aname, needs, local))
        talk = sorted({stage for stage, ss in d["setters"].items() if ss and all(x["kind"] == "info" for x in ss)})
        if talk:
            self.add(d, 6, "covered", talk, [],
                     f"{len(talk)} stages are set only by dialogue: {', '.join(map(str, talk))}",
                     "A topic's fragment runs in the game of the player who talked; the stage it sets is reported from there. Two players "
                     "answering the same NPC differently each report their own answer's stage.",
                     "any player counts as the speaker; a vote where answers are exclusive (P7)",
                     "yes for the stage (Story.cpp); no for exclusive answers outside story.rs DECISIONS")
        if player_trigs:
            extra = [f"{s} ({', '.join(l)})" for s, a, n, l in player_trigs if l]
            self.add(d, 6, "covered", [s for s, *_ in player_trigs], [],
                     f"{len(player_trigs)} triggers fire for 'the player' only: stages {', '.join(str(s) for s, *_ in player_trigs)}",
                     "Each fires in any game for that game's own player; the stages they need are the server's, so every game agrees."
                     + (f" Some also check local state: {'; '.join(extra[:6])}." if extra else ""),
                     "any player counts as the player", "yes: any game reports a stage its scripts set (Story.cpp)")
        if npc_trigs:
            self.add(d, 5, "covered", [s for s, *_ in npc_trigs], [],
                     f"{len(npc_trigs)} triggers fire for a specific NPC: " + "; ".join(f"{s} on {', '.join(a)}" for s, n, a in npc_trigs[:8]),
                     "They fire in every game where that NPC's copy does it (a replica driven to its owner's pose too); the first report wins.",
                     "none needed", "yes")

    # 7: world effects in one game only (scene and dialogue fragments)
    def one_game(self, d):
        st = self.st
        groups = defaultdict(list)
        for c in d["calls"]:
            kind, m, target, args, guards = c["e"]
            if kind != "call" or c["kind"] not in ("scene", "info"):
                continue
            if m in ENABLE | DISABLE | {"setopen", "lock", "activate", "placeatme", "setdestroyed", "playgamebryoanimation",
                                        "playanimation", "additem", "removeitem", "delete"}:
                ref = self.target_ref(d, target)
                if m in ("additem", "removeitem") and target in (("player",),):
                    continue  # the talker's own inventory: theirs
                if not ref and target[0] not in ("alias", "aref"):
                    continue
                groups[(c["src"], c["kind"], c.get("scene"))].append((m, ref or "", target, args))
        for (src, kind, sid), items in groups.items():
            names = sorted({f"{m}({st.name(r) if r else st.sym(t)}{', ' + st.sym(a[0]) if a else ''})" for m, r, t, a in items})
            way = lambda r: bool(r) and (st.names.get(st.refs.get(r, {}).get("base"), ("",))[0] == "DOOR" or bool(BLOCKER.search(st.name(r) or "")))
            # what opens a way in one game only (the others stay shut); a close there only leaves the others open
            doors = [r for m, r, t, a in items if way(r) and (
                (m == "setopen" and a and a[0] == ("k", True)) or (m == "lock" and a and a[0] == ("k", False)) or m == "activate" or
                (m in DISABLE and BLOCKS.search(st.name(r) or "")) or (m in ENABLE and st.names.get(st.refs.get(r, {}).get("base"), ("",))[0] == "DOOR"))]
            self.add(d, 7, "blocking" if doors else "likely", self.scene_stages(d, sid) if sid else self.stages_of_src(d, src), [r for m, r, t, a in items if r][:6],
                     f"{src} changes the world in {'the host' if kind == 'scene' else 'the talker'}'s game only: {', '.join(names[:6])}"
                     + (" ..." if len(names) > 6 else ""),
                     f"A {kind} fragment runs in {RUN_WHERE[kind]}; these calls are not mirrored, so the others' worlds differ"
                     + (f" (it opens a way only there: {', '.join(st.name(r) + '[' + r + ']' for r in doors[:3])})" if doors else "") + ".",
                     "run the fragment's world-state calls through the server (as stage fragments are: Route::Everyone)", "no")

    def stages_of_src(self, d, src):
        out = []
        for stage, ss in d["setters"].items():
            for x in ss:
                if x["kind"] in ("scene", "info") and src.split(" ")[0] in x["src"]:
                    out.append(stage)
        return out

    def all(self, d):
        for r in (self.ways, self.passages, self.players, self.branches, self.scenes, self.together, self.setters, self.one_game):
            r(d)
        return self.out


# --- the report -----------------------------------------------------------------------------------------------------

MAIN_QUESTS = ("MQ101,MQ101DragonAttack,MQ102,MQ102A,MQ102B,MQ103,MQ104,MQ105,MQ105Ustengrav,MQGreybeardCall,MQ106,MQ201,MQ201Party,"
               "MQ201Malborn,MQ202,MQ203,MQ204,MQPaarthurnax,MQ205,MQ206,MQ301,MQ302,MQ303,MQ304,MQ305,MQ306,MQkillDragon")


def scan(story, cov, quest_ids):
    collected = [collect(story, q) for q in quest_ids]
    rules = Rules(story, cov, collected)
    for d in collected:
        rules.all(d)
    # one finding per (quest, class, title)
    seen, out = set(), []
    for f in rules.out:
        k = (f["quest_id"], f["class"], f["title"])
        if k not in seen:
            seen.add(k)
            out.append(f)
    return collected, out


MARK = "<!-- coop_hazards.py output below: regenerated on every run -->"


def write_md(path, findings, quest_order, cov):
    """The findings as markdown, below MARK; whatever is above it (the hand-written preface) is kept."""
    path = Path(path)
    keep = path.read_text().split(MARK)[0] if path.exists() and MARK in path.read_text() else "# Co-op story hazards\n\n"
    by_q = defaultdict(list)
    for f in findings:
        by_q[f["quest"]].append(f)
    sevs = ("blocking", "likely", "covered", "cosmetic")
    out = [MARK, "", "## Findings by quest", "",
           "Severity: **blocking** can stall the party (a needed stage or way that one player, or one game, may never get); "
           "**likely** stalls or splits the party in some runs; **covered** is handled by a mechanism we have (said which); "
           "**cosmetic** looks wrong, nothing stalls. Class numbers:", ""]
    out += [f"{k}. {v}" for k, v in CLASSES.items()]
    out += ["", f"Mechanisms read from the code: decisions {sorted(s for _, s in cov['decisions'])}, side doors {len(cov['side_doors'])}, "
            f"world effects {len(cov['world_effects'])}, ShutsOurWay radius {cov['shuts_radius']}, stage gap {cov['stage_gap_ms']} ms, "
            f"HOST_FIRST {cov['host_first_ms']} ms.", "",
            "| quest | " + " | ".join(sevs) + " |", "|---|" + "---|" * len(sevs)]
    for q in quest_order:
        if q in by_q:
            out.append(f"| {q} | " + " | ".join(str(sum(1 for f in by_q[q] if f["severity"] == s)) for s in sevs) + " |")
    out.append("")
    for q in quest_order:
        fs = sorted(by_q.get(q, []), key=lambda f: (SEV_ORDER[f["severity"]], f["class"], f["stages"][:1] or [0]))
        if not fs:
            continue
        out += [f"### {q} ({fs[0]['quest_id']})", ""]
        for f in fs:
            stages = ", ".join(str(s) for s in f["stages"]) or "-"
            recs = ", ".join(dict.fromkeys(r for r in f["records"] if r)) or "-"
            out.append(f"- **{f['severity']}** [{f['class']}] stage {stages}: {f['title']}")
            out.append(f"  - records: {recs}")
            out.append(f"  - mechanism: {f['mechanism']}")
            out.append(f"  - co-op rule: {f['rule']}" + (" (warp the party fits best here)" if f.get("warp") else ""))
            if f["covered"]:
                out.append(f"  - covered: {f['covered']}")
        out.append("")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(keep + "\n".join(out))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("data")
    ap.add_argument("--scripts", required=True)
    ap.add_argument("--plugins", default="Skyrim.esm,Update.esm,Dawnguard.esm,HearthFires.esm,Dragonborn.esm,SkyrimVR.esm")
    ap.add_argument("--quests", help="editor ids, comma-separated (default: the main quest)")
    ap.add_argument("--cache", help="keep the plugin index here (a pickle; game data: never commit it)")
    ap.add_argument("--md")
    ap.add_argument("--json")
    ap.add_argument("--repo", default=str(Path(__file__).resolve().parents[2]))
    a = ap.parse_args()
    ix = load_index(a.data, a.plugins, a.cache)
    story = Story(ix, Scripts(a.scripts))
    by_edid = {q["editor_id"].lower(): f for f, q in ix["quests"].items()}
    names = (a.quests or MAIN_QUESTS).split(",")
    ids = [by_edid[n.lower()] for n in names if n.lower() in by_edid]
    cov = coverage(Path(a.repo))
    collected, findings = scan(story, cov, ids)
    order = [ix["quests"][q]["editor_id"] for q in ids]
    for f in sorted(findings, key=lambda f: (order.index(f["quest"]), SEV_ORDER[f["severity"]], f["class"])):
        print(f"{f['quest']:16} {f['severity']:8} [{f['class']}] {','.join(map(str, f['stages']))[:30]:30} {f['title']}")
    if a.json:
        Path(a.json).write_text(json.dumps(findings, indent=1, default=str))
    if a.md:
        write_md(a.md, findings, order, cov)

if __name__ == "__main__":
    main()
