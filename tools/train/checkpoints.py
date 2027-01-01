#!/usr/bin/env python3
"""checkpoints.py: a training checkpoint for every quest objective in the game: where a bot starts, where the objective
is, what counts as getting there, and the walking route between (the navmesh), so the bots train on every quest's
walking and not only on Helgen / MQ101.

    python3 tools/train/checkpoints.py gen [--catalog DIR] [--out DIR] [--quests MQ102,...] [--jobs 8]
    python3 tools/train/checkpoints.py report [--out DIR] [--md docs/sim/CHECKPOINTS.md]
    python3 tools/train/checkpoints.py show ID

Inputs ($SK_ALLQ, default ~/.cache/sk-allq; the user's game data, derived on the game PC: never committed):
  quest-objectives.json  tools/re/quest_objectives.py: each objective, the stage showing it, the aliases it targets
  world.txt              tools/re/world_export.py: every placed ref (base, cell, position), cells, locations, ref types,
                         keywords
  load-doors.json        tools/re/load_doors.py: every load door and where it leads
  navmesh.bin            the whole game's navmesh (tools/linux/navpath.py)
Outputs (same directory, `checkpoints/`): checkpoints.jsonl (one checkpoint a line), unresolved.jsonl (objectives that
could not be made into one, and why), summary.json. docs/sim/CHECKPOINTS.md is made from them (ids only).

A checkpoint (ids and numbers only):
  id, quest (edid), qform, stage, obj (objective index), kind, res, start_kind, world (worldspace form | null: interior),
  cell (interior cell | null), start (x, y, z), goal (x, y, z), radius, through ([load door refs]) | null, activate (ref)
  | null, target (ref), alias, route_len, limit (s), n_actors (placed actors near the route: hostiles are not in the
  sim yet), site (see sites.py).
Kinds: travel (reach a place outside), talk (approach an NPC), activate (use a thing: door, switch, container, item),
enter (outside to a load door: the way in), interior (inside, to the target), door (reach a door).
Resolution: "resolved" (the objective's alias names the ref), "sampled" (a find-matching-reference or location-filled
alias: refs satisfying what the catalogue states of its conditions, as far as it states them).
Start kinds: prev (the previous objective's target), door (a load door's outside or inside), entry (inside just through the
door), drop (anywhere on the navmesh within reach, the "dropped anywhere" start).
"""
import argparse
import collections
import hashlib
import json
import math
import os
import random
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "linux"))

ALLQ = os.path.expanduser(os.environ.get("SK_ALLQ", "~/.cache/sk-allq"))
TAMRIEL = "0000003C"
DLC = ()   # (the VR install merges the DLC meshes into Skyrim - Meshes0.bsa: they are there; kept as a switch)
MAXLEG = 6500.0        # the longest walk a checkpoint asks of a bot (units; the sim's volume is the route's box): longer
                       # routes are cut into legs of this length (a "leg" checkpoint along the route)
MINLEG = 350.0         # a start nearer than this to the goal isn't a walk
THING_BASES = {"DOOR", "ACTI", "CONT", "FURN", "BOOK", "MISC", "WEAP", "ARMO", "ALCH", "INGR", "KEYM", "AMMO", "FLOR",
               "SLGM", "APPA", "SCRL", "TACT"}
CFUNC = {"id": 72, "kw": 448, "loc": 359, "localias": 360, "cell": 67, "aliasref": 566, "ref": 136, "faction": 71}


def hexs(v):
    return v if isinstance(v, str) else f"{int(v):08X}"


# -- the world data

class Data:
    def __init__(self, root=ALLQ, log=print):
        t0 = time.time()
        self.root = root
        q = json.load(open(os.path.join(root, "quest-objectives.json")))["quests"]
        self.quests = q
        self.doors = json.load(open(os.path.join(root, "load-doors.json")))["doors"]
        self.type, self.ref, self.cell, self.loc_cells, self.loc_parent = {}, {}, {}, collections.defaultdict(list), {}
        self.rt, self.kw, self.nf = {}, {}, {}
        self.by_base = collections.defaultdict(list)
        self.by_cell = collections.defaultdict(list)
        with open(os.path.join(root, "world.txt")) as f:
            for line in f:
                tag = line[:2]
                if tag == "T ":
                    _, form, typ = line.split()
                    self.type[form] = typ
                elif tag == "R ":
                    p = line.split()
                    r = (p[2], p[3], float(p[4]), float(p[5]), float(p[6]), float(p[9]))  # base, cell, x, y, z, rz
                    self.ref[p[1]] = r
                    self.by_base[p[2]].append(p[1])
                    self.by_cell[p[3]].append(p[1])
                elif tag == "C ":
                    _, c, loc, world, interior, gx, gy, pers = line.split()
                    self.cell[c] = (loc, world, interior == "1", int(gx), int(gy), pers == "1")
                    if loc != "00000000":
                        self.loc_cells[loc].append(c)
                elif tag == "L ":
                    _, loc, par = line.split()
                    self.loc_parent[loc] = par
                elif tag == "RT":
                    _, ref, t = line.split()
                    self.rt[ref] = t.split(",")
                elif tag == "K ":
                    _, form, k = line.split()
                    self.kw[form] = set(k.split(","))
                elif tag == "NF":
                    p = line.split()
                    self.nf[p[1]] = [x.split(":")[0] for x in p[2].split(",")] if len(p) > 2 else []
        self.loc_kids = collections.defaultdict(list)
        for loc, par in self.loc_parent.items():
            self.loc_kids[par].append(loc)
        self.dest_cell = {}
        self.into = collections.defaultdict(list)       # interior/exterior cell -> doors whose far side is in it
        for d, v in self.doors.items():
            dd = self.doors.get(v["dest"])
            if dd:
                v["dest_cell"] = dd["cell"]
                self.into[dd["cell"]].append(d)
        self.exterior_doors = collections.defaultdict(list)  # worldspace -> load doors standing outside in it
        for d, v in self.doors.items():
            c = self.cell.get(v["cell"])
            if c and not c[2]:
                self.exterior_doors[c[1]].append(d)
        log(f"world data: {len(self.ref)} refs, {len(self.cell)} cells, {len(self.doors)} load doors, {len(q)} quests "
            f"({time.time() - t0:.0f} s)")

    # -- where things are
    def place(self, ref):
        """(world | None, cell, interior, (x, y, z)) of a placed ref, or None."""
        r = self.ref.get(ref)
        if not r:
            return None
        c = self.cell.get(r[1])
        if not c:
            return None
        return (None if c[2] else c[1]), r[1], c[2], (r[2], r[3], r[4])

    def base_type(self, ref):
        r = self.ref.get(ref)
        return self.type.get(r[0]) if r else None

    def loc_all_cells(self, loc, depth=0):
        out = list(self.loc_cells.get(loc, []))
        if depth < 3:
            for k in self.loc_kids.get(loc, []):
                out += self.loc_all_cells(k, depth + 1)
        return out


# -- alias resolution

class Target:
    """A place an objective points at: where, and what it is."""
    __slots__ = ("ref", "world", "cell", "interior", "pos", "base", "how", "alias")

    def __init__(self, ref, world, cell, interior, pos, base, how, alias):
        self.ref, self.world, self.cell, self.interior, self.pos, self.base, self.how, self.alias = ref, world, cell, interior, pos, base, how, alias

    def d(self):
        return {"ref": self.ref, "world": self.world, "cell": self.cell, "interior": self.interior, "pos": self.pos,
                "base": self.base, "how": self.how, "alias": self.alias}


class Resolver:
    def __init__(self, D, rng):
        self.D, self.rng = D, rng

    def of_ref(self, ref, how, alias):
        pl = self.D.place(ref)
        if not pl:
            return None
        world, cell, interior, pos = pl
        return Target(ref, world, cell, interior, pos, self.D.base_type(ref), how, alias)

    def alias(self, qf, aid, depth=0, sample=4):
        """[Target], reason-if-empty. qf: quest form; aid: alias id."""
        D = self.D
        q = D.quests.get(qf)
        if not q or depth > 4:
            return [], "alias chain too deep"
        a = q["aliases"].get(str(aid))
        if not a:
            return [], "no such alias"
        fill = a.get("fill")
        if fill == "forced" and a.get("forced_ref"):
            t = self.of_ref(hexs(a["forced_ref"]), "resolved", aid)
            return ([t], "") if t else ([], "forced ref not placed in the plugins")
        if fill == "unique_actor" and a.get("unique_actor"):
            refs = [r for r in D.by_base.get(hexs(a["unique_actor"]), []) if D.type.get(r) == "ACHR"]
            ts = [t for t in (self.of_ref(r, "resolved", aid) for r in refs) if t]
            ts = [t for t in ts if not D.cell[t.cell][5] or t.world]  # (any)
            return (ts[:sample], "") if ts else ([], "unique actor has no placed reference")
        if fill == "external" and a.get("external_quest"):
            return self.alias(hexs(a["external_quest"]), a.get("external_alias", -1), depth + 1, sample)
        if fill == "location_ref_type" or a.get("ref_type"):
            loc_ts, why = self.location_of(qf, a.get("from_alias"), depth)
            if not loc_ts:
                return [], f"location alias unresolved ({why})"
            cells = set()
            for l in loc_ts:
                cells |= set(D.loc_all_cells(l))
            want = hexs(a["ref_type"])
            refs = [r for c in cells for r in D.by_cell.get(c, []) if want in D.rt.get(r, ())]
            ts = [t for t in (self.of_ref(r, "sampled", aid) for r in refs) if t]
            self.rng.shuffle(ts)
            if ts:
                return ts[:sample], ""
            return [], "no reference of that location reference type in the location"
        if fill == "create" or a.get("create"):
            at = a.get("create_at_alias", -1)
            if at is not None and at >= 0:
                ts, why = self.alias(qf, at, depth + 1, sample)
                return [Target(t.ref, t.world, t.cell, t.interior, t.pos, t.base, "sampled", aid) for t in ts], why
            return [], "created at runtime, nowhere stated"
        if fill == "event":
            return [], "filled from the story event's data"
        if a.get("ctda") or fill is None or fill == "near_alias" or fill == "from_alias":
            ts, why = self.by_conditions(qf, a, depth, sample)
            return ts, why
        return [], f"fill {fill} not understood"

    def location_of(self, qf, aid, depth):
        """[location forms] of a location alias (forced location; or from a keyword among a parent's children)."""
        D = self.D
        if aid is None:
            return [], "no location alias"
        q = D.quests.get(qf)
        a = q["aliases"].get(str(aid)) if q else None
        if not a:
            return [], "no such location alias"
        if a.get("forced_location"):
            return [hexs(a["forced_location"])], ""
        if a.get("external_quest"):
            return self.location_of(hexs(a["external_quest"]), a.get("external_alias"), depth + 1)
        return [], "location filled at runtime"

    def by_conditions(self, qf, a, depth, sample):
        """Refs satisfying what the catalogue states of a find-matching-reference alias: base (GetIsID), keyword on the
        base, location / cell, as far as stated. Sampled."""
        D = self.D
        base, kws, locs, cells, refs_ = None, [], [], [], []
        for c in a.get("ctda", []):
            if c["op"] != 0 or abs(float(c["value"] if not isinstance(c["value"], str) else 1) - 1.0) > 1e-3:
                continue  # (only "== 1": the condition holds)
            f, p1 = c["func"], c["p1"]
            if f == CFUNC["id"] and not c["aliases"]:
                base = hexs(p1)
            elif f == CFUNC["kw"]:
                kws.append(hexs(p1))
            elif f == CFUNC["loc"]:
                locs.append(hexs(p1))
            elif f == CFUNC["cell"]:
                cells.append(hexs(p1))
            elif f == CFUNC["ref"]:
                refs_.append(hexs(p1))
        if refs_:
            ts = [t for t in (self.of_ref(r, "sampled", None) for r in refs_) if t]
            if ts:
                return ts[:sample], ""
        cand = []
        scope = set(cells)
        for l in locs:
            scope |= set(D.loc_all_cells(l))
        if base:
            cand = [r for r in D.by_base.get(base, [])]
        elif kws:
            bases = {b for b, k in D.kw.items() if all(x in k for x in kws)}
            if len(bases) > 4000:
                return [], "keyword too common to sample"
            cand = [r for b in bases for r in D.by_base.get(b, [])]
        else:
            return [], "runtime-filled: no condition the catalogue states"
        if scope:
            cand = [r for r in cand if D.ref[r][1] in scope]
        if not cand:
            return [], "no placed reference satisfies the conditions"
        self.rng.shuffle(cand)
        ts = [t for t in (self.of_ref(r, "sampled", None) for r in cand[:40]) if t]
        return ts[:sample], "" if ts else "candidates not placed"


# -- the navmesh

class Nav:
    def __init__(self, root=ALLQ):
        from navpath import Navmeshes
        self.n = Navmeshes(os.path.join(root, "navmesh.bin"))

    def where(self, world, cell, p):
        """(nav world, nav cell) of a place."""
        return (0, int(cell, 16)) if world is None else (int(world, 16), 0)

    def snap(self, world, cell, p, radius=500.0):
        w, c = self.where(world, cell, p)
        s = self.n.locate(w, c, p, 150.0)
        if s:
            return (p[0], p[1], s[2])
        s = self.n.nearest(w, c, p, radius)
        if s:
            k, ti, z = s
            q = self.n.points(k, ti)
            return tuple(sum(v[i] for v in q) / 3 for i in range(3))
        return None

    def route(self, world, cell, a, b):
        w, c = self.where(world, cell, a)
        # (None is the navmesh's own "no route"; anything raised is a bug: it reaches the per-quest handler in
        # generate(), which records the quest as a "generator error" with its traceback, instead of reading as unreachable)
        return self.n.route(w, c, a, b)

    def tris_near(self, world, cell, p, rmin, rmax):
        """Centres of walkable triangles between rmin and rmax of p (xy)."""
        n = self.n
        w, c = self.where(world, cell, p)
        if w == 0:
            ks = n.by_cell.get(c, [])
        else:
            gx, gy = math.floor(p[0] / 4096), math.floor(p[1] / 4096)
            span = int(rmax // 4096) + 1
            ks = [k for dx in range(-span, span + 1) for dy in range(-span, span + 1) for k in n.by_grid.get((w, gx + dx, gy + dy), [])]
        out = []
        for k in ks:
            m = n._load(k)
            for ti in range(len(m.tris)):
                q = n.points(k, ti)
                cen = tuple(sum(v[i] for v in q) / 3 for i in range(3))
                d = math.hypot(cen[0] - p[0], cen[1] - p[1])
                if rmin <= d <= rmax:
                    out.append(cen)
        return out


def route_len(r):
    return sum(math.dist(r[i][:3], r[i - 1][:3]) for i in range(1, len(r)))


def cut(r, maxlen):
    """The last leg of a route of at most maxlen: (the start of the leg, the leg's points) so a long walk is trained as
    the walks of its stretches (the sim's volume is one stretch's box)."""
    L = route_len(r)
    if L <= maxlen:
        return r
    acc, i = 0.0, len(r) - 1
    while i > 0 and acc + math.dist(r[i][:3], r[i - 1][:3]) <= maxlen:
        acc += math.dist(r[i][:3], r[i - 1][:3])
        i -= 1
    return r[i:]


# -- the checkpoints

KIND_OF = {"NPC_": "talk"}


def kind_of(t):
    if t.base == "NPC_" or (t.base is None and False):
        return "talk"
    return "activate" if t.base in THING_BASES else "travel"


def cid(parts):
    return "cp-" + hashlib.sha1("|".join(map(str, parts)).encode()).hexdigest()[:10]


class Gen:
    def __init__(self, D, nav, seed=0):
        self.D, self.nav, self.seed = D, nav, seed
        self.unres = []

    def bad(self, q, obj, why, **kw):
        self.unres.append({"quest": q["edid"], "obj": obj["index"], "stage": obj["stage"], "why": why, **kw})

    def for_quest(self, qf):
        D = self.D
        q = D.quests[qf]
        rng = random.Random(f"{self.seed}/{qf}")
        R = Resolver(D, rng)
        out = []
        if q["plugin"] in DLC:
            for o in q["objectives"]:
                self.bad(q, o, "dlc: the install has no archives for its meshes")
            return out
        prev = []
        for o in sorted(q["objectives"], key=lambda o: (o["stage"] if o["stage"] is not None else 1e9, o["index"])):
            if o["stage"] is None:
                self.bad(q, o, "no stage shows the objective")
                continue
            if not o["targets"]:
                self.bad(q, o, "objective has no target alias")
                continue
            tsall, whys = [], []
            for aid in o["targets"][:3]:
                ts, why = R.alias(qf, aid)
                tsall += ts
                if not ts:
                    whys.append(why)
            tsall = [t for t in tsall if t.pos and abs(t.pos[0]) < 1e7]
            if not tsall:
                self.bad(q, o, "; ".join(dict.fromkeys(whys)) or "no target")
                continue
            made = 0
            seen_cells = set()
            for t in tsall[:3]:
                key = (t.cell, round(t.pos[0] / 500), round(t.pos[1] / 500))
                if key in seen_cells:
                    continue
                seen_cells.add(key)
                cps = self.for_target(q, qf, o, t, prev, rng)
                out += cps
                made += len(cps)
            if not made:
                self.bad(q, o, self.last_why or "no checkpoint made", target=tsall[0].ref, cell=tsall[0].cell)
            prev = tsall[:2]
        return out

    last_why = ""

    def mk(self, q, qf, o, t, kind, start_kind, world, cell, start, goal, route, radius, through=None, activate=None, aliasd=None, extra=None):
        D = self.D
        L = route_len(route)
        # the placed actors near the route (hostiles aren't in the sim yet; their factions are noted for later)
        cp = {"id": cid([qf, o["index"], t.ref, start_kind, kind, [round(c / 100) for c in start]]), "quest": q["edid"], "qform": qf, "stage": o["stage"],
              "obj": o["index"], "how": o.get("how"), "kind": kind, "res": t.how, "start_kind": start_kind, "world": world, "cell": cell,
              "start": [round(c, 1) for c in start], "goal": [round(c, 1) for c in goal], "radius": radius, "through": through,
              "activate": activate, "target": t.ref, "tpos": [round(c, 1) for c in t.pos], "alias": t.alias, "route_len": round(L), "limit": round(min(200.0, max(40.0, 1.7 * L / 300.0 + 25.0))),
              "route": [[round(c, 1) for c in p[:3]] for p in self.thin(route)]}
        if extra:
            cp.update(extra)
        cp["actors"] = self.actors_near(cp)
        return cp

    @staticmethod
    def thin(route, step=120.0):
        out = [route[0]]
        for p in route[1:-1]:
            if math.dist(p[:3], out[-1][:3]) >= step:
                out.append(p)
        out.append(route[-1])
        return out

    def actors_near(self, cp):
        D = self.D
        cells = [cp["cell"]] if cp["cell"] else None
        n, facs = 0, collections.Counter()
        pts = cp["route"][::3] + [cp["goal"]]
        if cells:
            cand = D.by_cell.get(cp["cell"], [])
        else:
            cand = []
            gx = {math.floor(p[0] / 4096) for p in pts}
            gy = {math.floor(p[1] / 4096) for p in pts}
            for c, v in D.cell.items():
                pass
            cand = self.ext_refs(cp["world"], gx, gy)
        for r in cand:
            if D.type.get(r) != "ACHR":
                continue
            x, y = D.ref[r][2], D.ref[r][3]
            if min(math.hypot(x - p[0], y - p[1]) for p in pts) < 1500:
                n += 1
                npc = D.ref[r][0]
                for f in D.nf.get(npc, [])[:6]:
                    facs[f] += 1
        return {"n": n, "factions": [f for f, _ in facs.most_common(6)]}

    _ext = None

    def ext_refs(self, world, gx, gy):
        if self._ext is None:
            self._ext = collections.defaultdict(list)
            D = self.D
            for c, (loc, w, interior, cgx, cgy, pers) in D.cell.items():
                if not interior and not pers:
                    for r in D.by_cell.get(c, []):
                        self._ext[(w, cgx, cgy)].append(r)
        return [r for x in gx for y in gy for r in self._ext.get((world, x, y), [])]

    def for_target(self, q, qf, o, t, prev, rng):
        D, nav = self.D, self.nav
        self.last_why = ""
        kind = kind_of(t)
        out = []
        goal0 = t.pos
        world, cell = t.world, t.cell
        interior = t.interior
        if interior:
            # inside: from the way in (each load door into the cell), the previous target there, dropped anywhere
            doors_all = [d for d in D.into.get(cell, []) if D.doors[d].get("dest_pos")]
            doors = [d for d in doors_all if D.doors[d].get("lock") is None]  # (a locked door is a key or a lockpick away: not a walk)
            if doors_all and not doors:
                self.unres.append({"quest": q["edid"], "obj": o["index"], "stage": o["stage"], "why": "every door into the cell is locked", "cell": cell,
                                   "target": t.ref, "doors": doors_all[:4]})
            goal = nav.snap(None, cell, goal0)
            if goal is None:
                self.last_why = "goal not on the interior's navmesh"
                return out
            if math.dist(goal0, goal) > 400:
                self.last_why = "goal more than 400 from the navmesh (target unreachable on foot)"
                return out
            starts = []
            for d in doors[:2]:
                dp = D.doors[d]["dest_pos"]
                s = nav.snap(None, cell, tuple(dp))
                if s:
                    starts.append(("entry", s, d))
            for p in prev:
                if p.cell == cell:
                    s = nav.snap(None, cell, p.pos)
                    if s:
                        starts.append(("prev", s, None))
            ds = nav.tris_near(None, cell, goal, MINLEG, 6000.0)
            rng.shuffle(ds)
            for c in ds[:1]:
                starts.append(("drop", c, None))
            for sk, s, dr in starts:
                if math.dist(s, goal) < MINLEG:
                    continue
                r = nav.route(None, cell, s, goal)
                if not r:
                    self.last_why = f"no navmesh route from the {sk} start to the goal"
                    self.unres.append({"quest": q["edid"], "obj": o["index"], "stage": o["stage"], "why": f"goal unreachable on navmesh from {sk} start", "cell": cell,
                                       "target": t.ref, "start": [round(c) for c in s], "goal": [round(c) for c in goal]})
                    continue
                r = cut(r, MAXLEG)
                out.append(self.mk(q, qf, o, t, "interior" if kind == "travel" else kind, sk, None, cell, r[0], goal, r,
                                   150.0 if kind != "travel" else 250.0, activate=t.ref if kind == "activate" else None,
                                   extra={"entry_door": dr}))
            # outside: the way in
            for d in doors[:2]:
                dd = D.doors[d]
                oc = dd["cell"]
                c = D.cell.get(oc)
                if not c or c[2]:
                    continue  # (a door from another interior: the entry start covers it)
                dw = c[1]
                door_pos = tuple(dd["pos"])
                dpos = nav.snap(dw, oc, door_pos, 600.0)
                if not dpos:
                    self.last_why = "the door's outside has no navmesh"
                    continue
                far = nav.tris_near(dw, oc, dpos, 1500.0, 6500.0)
                rng.shuffle(far)
                for s in far[:1]:
                    r = nav.route(dw, oc, s, dpos)
                    if not r:
                        self.last_why = "no navmesh route to the door outside"
                        continue
                    r = cut(r, MAXLEG)
                    out.append(self.mk(q, qf, o, t, "enter", "drop", dw, None, r[0], dpos, r, 200.0, through=[d], extra={"door": d, "into": cell, "door_pos": dd["pos"]}))
                nearp = prev[0] if prev and prev[0].world == dw and not prev[0].interior else None
                if nearp and MINLEG < math.dist(nearp.pos, dpos) < MAXLEG:
                    s = nav.snap(dw, nearp.cell, nearp.pos)
                    r = nav.route(dw, nearp.cell, s, dpos) if s else None
                    if r:
                        r = cut(r, MAXLEG)
                        out.append(self.mk(q, qf, o, t, "enter", "prev", dw, None, r[0], dpos, r, 200.0, through=[d], extra={"door": d, "into": cell, "door_pos": dd["pos"]}))
            return out
        # outside
        goal = nav.snap(world, cell, goal0, 700.0)
        if goal is None:
            self.last_why = "goal not on the exterior navmesh"
            return out
        if math.dist(goal0[:2], goal[:2]) > 700 or abs(goal0[2] - goal[2]) > 400:
            self.last_why = "goal more than 700 from the navmesh (target unreachable on foot)"
            return out
        starts = []
        for p in prev:
            if p.world == world and not p.interior and MINLEG < math.dist(p.pos, goal) < 40000:
                s = nav.snap(world, p.cell, p.pos)
                if s:
                    starts.append(("prev", s))
                    break
        doors = sorted((d for d in D.exterior_doors.get(world, []) if math.hypot(D.doors[d]["pos"][0] - goal[0], D.doors[d]["pos"][1] - goal[1]) < 12000),
                       key=lambda d: math.hypot(D.doors[d]["pos"][0] - goal[0], D.doors[d]["pos"][1] - goal[1]))
        for d in doors[:1]:
            s = nav.snap(world, D.doors[d]["cell"], tuple(D.doors[d]["pos"]), 600.0)
            if s and math.dist(s, goal) > MINLEG:
                starts.append(("door", s))
        ds = nav.tris_near(world, cell, goal, 2000.0, 8000.0)
        rng.shuffle(ds)
        for c in ds[:2]:
            starts.append(("drop", c))
        for sk, s in starts:
            r = nav.route(world, cell, s, goal)
            if not r:
                self.last_why = f"no navmesh route from the {sk} start to the goal"
                self.unres.append({"quest": q["edid"], "obj": o["index"], "stage": o["stage"], "why": f"goal unreachable on navmesh from {sk} start", "world": world,
                                   "target": t.ref, "start": [round(c) for c in s], "goal": [round(c) for c in goal]})
                continue
            r = cut(r, MAXLEG)
            out.append(self.mk(q, qf, o, t, kind, sk, world, None, r[0], goal, r, 150.0 if kind != "travel" else 300.0,
                               activate=t.ref if kind == "activate" else None))
        return out


def work(args):
    """(one process) a quest list -> (checkpoints, unresolved)."""
    qfs, root, seed = args
    D = Data(root, log=lambda *_: None)
    nav = Nav(root)
    g = Gen(D, nav, seed)
    cps = []
    for qf in qfs:
        try:
            cps += g.for_quest(qf)
        except Exception as ex:  # (a quest the generator can't take: said, not fatal)
            import traceback
            g.unres.append({"quest": D.quests[qf]["edid"], "why": f"generator error {type(ex).__name__}: {ex}", "tb": traceback.format_exc()[-400:]})
    return cps, g.unres


def gen(a):
    root = os.path.expanduser(a.catalog)
    out = os.path.join(root, "checkpoints")
    os.makedirs(out, exist_ok=True)
    D = Data(root)
    qs = sorted(D.quests)
    if a.quests:
        want = set(a.quests.split(","))
        qs = [q for q in qs if D.quests[q]["edid"] in want or q in want]
    t0 = time.time()
    jobs = max(1, a.jobs)
    chunks = [qs[i::jobs * 4] for i in range(jobs * 4)]
    cps, unres = [], []
    if jobs == 1:
        res = [work((c, root, a.seed)) for c in chunks]
    else:
        import multiprocessing as mp
        with mp.get_context("fork").Pool(jobs) as p:
            res = p.map(work, [(c, root, a.seed) for c in chunks], chunksize=1)
    for c, u in res:
        cps += c
        unres += u
    cps.sort(key=lambda c: (c["quest"], c["stage"], c["obj"], c["id"]))
    with open(os.path.join(out, "checkpoints.jsonl"), "w") as f:
        for c in cps:
            f.write(json.dumps(c) + "\n")
    with open(os.path.join(out, "unresolved.jsonl"), "w") as f:
        for u in unres:
            f.write(json.dumps(u) + "\n")
    print(f"{len(cps)} checkpoints, {len(unres)} unresolved in {time.time() - t0:.0f} s -> {out}")
    report(a)


def load(root=None):
    root = os.path.expanduser(root or ALLQ)
    p = os.path.join(root, "checkpoints", "checkpoints.jsonl")
    return [json.loads(l) for l in open(p)]


def report(a):
    root = os.path.expanduser(a.catalog)
    cps = load(root)
    unres = [json.loads(l) for l in open(os.path.join(root, "checkpoints", "unresolved.jsonl"))]
    by_kind = collections.Counter(c["kind"] for c in cps)
    by_res = collections.Counter(c["res"] for c in cps)
    by_start = collections.Counter(c["start_kind"] for c in cps)
    by_q = collections.Counter(c["quest"] for c in cps)
    why = collections.Counter(u["why"].split(" (")[0][:90] for u in unres)
    md = ["# Checkpoints (generated; ids only)", "",
          "Generated by `tools/train/checkpoints.py gen` from the game's quest objectives, placed references and navmesh. "
          "No game text is carried here.", "",
          f"Total {len(cps)} checkpoints over {len(by_q)} quests; {len(unres)} objectives or starts could not be made into one.", "",
          "## By kind", "", "| kind | checkpoints |", "|---|---|"]
    md += [f"| {k} | {v} |" for k, v in by_kind.most_common()]
    md += ["", "## Resolution", "", "| resolution | checkpoints |", "|---|---|"] + [f"| {k} | {v} |" for k, v in by_res.most_common()]
    md += ["", "## Start kinds", "", "| start | checkpoints |", "|---|---|"] + [f"| {k} | {v} |" for k, v in by_start.most_common()]
    ints = sum(1 for c in cps if c["cell"])
    md += ["", f"Inside an interior cell: {ints}; in a worldspace: {len(cps) - ints}.", "",
           "## Unresolved, by reason", "", "| reason | n |", "|---|---|"] + [f"| {k} | {v} |" for k, v in why.most_common(30)]
    types = collections.defaultdict(collections.Counter)
    for c in cps:
        types[c["quest"]][c["kind"]] += 1
    md += ["", "## By quest (editor id: checkpoints by kind)", "", "| quest | total | kinds |", "|---|---|---|"]
    for q, n in sorted(by_q.items()):
        md.append(f"| {q} | {n} | " + ", ".join(f"{k} {v}" for k, v in types[q].most_common()) + " |")
    os.makedirs(os.path.dirname(os.path.abspath(a.md)), exist_ok=True)
    open(a.md, "w").write("\n".join(md) + "\n")
    json.dump({"total": len(cps), "kinds": by_kind, "res": by_res, "start": by_start, "quests": len(by_q), "unresolved": len(unres),
               "why": why}, open(os.path.join(root, "checkpoints", "summary.json"), "w"), indent=1)
    print("\n".join(md[:40]))
    print(f"-> {a.md}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["gen", "report", "show"])
    ap.add_argument("arg", nargs="?")
    ap.add_argument("--catalog", default=ALLQ)
    ap.add_argument("--quests", default="")
    ap.add_argument("--jobs", type=int, default=8)
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--md", default=os.path.join(HERE, "..", "..", "docs", "sim", "CHECKPOINTS.md"))
    a = ap.parse_args()
    if a.cmd == "gen":
        gen(a)
    elif a.cmd == "report":
        report(a)
    else:
        for c in load(a.catalog):
            if c["id"] == a.arg:
                print(json.dumps(c, indent=1))


if __name__ == "__main__":
    main()
