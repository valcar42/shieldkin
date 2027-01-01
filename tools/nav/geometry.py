#!/usr/bin/env python3
"""geometry.py: Helgen's real 3D geometry, assembled from the player's own game files, for the bot simulator.

The navmesh (tools/linux/navpath.py) is the town after the attack and knows nothing of the fires, the fallen beams or
the burned inn floor. This puts every placed object back where the plugins put it, with the meshes the game draws
(visual) and the Havok shapes bodies collide with (collision), plus the landscape, each triangle tagged with the
reference it came from so the sim can switch the attack's debris on and off by enable state.

    python3 tools/nav/geometry.py fetch [user@host]   on the Mac: run `extract` on the game PC over ssh, copy back
    python3 tools/nav/geometry.py extract <Data> <out> on the game PC (stdlib only): refs, bases, land -> scene.json,
                                                       and the NIFs those refs use (cached) -> <out>/meshes/...
    python3 tools/nav/geometry.py build               parse the NIFs, place them: helgen-vis.npz, helgen-col.npz,
                                                       helgen-refs.json (numpy)
    python3 tools/nav/geometry.py render [out.png] [phase]  verification sheet: top-down heights over the
                                                       navmesh; tower, inn and keep cut away, visual and collision
    python3 tools/nav/geometry.py debris              the refs MQ101 turns on or off (enable parents), listed
    python3 tools/nav/geometry.py links <Data> <out.json>  on the game PC (stdlib): every Helgen ref's linked refs
                                                       (XLKR, by keyword) -> catalog/helgen-links.json
    python3 tools/nav/geometry.py doors-esm <Data> <out.json>  on the game PC (stdlib): the doors' locks, load doors
    python3 tools/nav/geometry.py doors [esm.json]    + the story's SetOpen calls -> catalog/helgen-doors.json
    python3 tools/nav/geometry.py triggers            the player's trigger volumes and what they switch
                                                       (helgen-links.json + world.txt) -> helgen-triggers.json
    python3 tools/nav/geometry.py probe x y [z]       floor heights under a point (visual and collision)

Outputs (the user's game data, derived: never committed) go to /tmp/claude-501/catalog/ on the Mac:
  geo/scene.json + geo/meshes/  the extract stage's result (copied from ~/skyrimvr/cache/geo on the PC);
                   geo/parsed/ caches each parsed model
  helgen-vis.npz   what the game draws (BSTriShapes through their node transforms; no effects, no blended alpha):
                   tris (N,3,3) float32 game units, ref (N,) int32 index into refs (-1 landscape), flags (N,) uint8
                   (1 alpha-tested, 2 two-sided, 4 decal), shape (N,) int32 shape index within the model
  helgen-col.npz   what bodies collide with (the Havok shapes: compressed meshes, convex hulls, boxes, capsules;
                   plus placed primitive boxes): tris, ref, layer (N,) uint8 Havok layer (1 static, 2 animstatic,
                   4 clutter, 9 trees, 10 props, 13 terrain, 15 noncollidable; primitives: 27 invisible wall for
                   CollisionMarker boxes, 12 trigger for activator volumes), material (N,) uint32 Havok material,
                   primitive (N,) uint8
  helgen-refs.json {refs: [{form, base, type (STAT, DOOR, ACTI, CONT, MISC...), kind (REFR/ACHR/PGRE/PHZD), edid,
                   name, model, pos, rot, scale, disabled, parent, opposite, persistent, primitive, vis_tris,
                   col_tris, on: {start, attack, after}}...]}: index i is ref id i in the npz files; every ref in
                   town is listed, with or without geometry
  helgen-attack.json  what MQ101 / MQ101DragonAttack's stage scripts enable and disable, by stage (PHASES)
  helgen-doors.json {doors: {form: {locked, lock, load, teleport, flags, story: [{quest, stage, ref, open}]}}, opens}:
                   which doors never open (a lock), which lead inside, which the story opens or closes when
  helgen-triggers.json  the trigger volumes a player walks into that switch refs or set stages (box, script,
                   properties, linked refs by keyword, actions): the sim runs them per body (tools/train/triggers.py)
  helgen-geo.png   the verification sheet

Placement: a ref's rotation (rx, ry, rz) in radians turns the model clockwise about Z, then Y, then X
(world = Rx(-rx) Ry(-ry) Rz(-rz) local * scale + pos), checked against the navmesh on Helgen's tilted objects.
"""
import json
import math
import mmap
import os
import struct
import sys
import zlib
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "re"))
sys.path.insert(0, HERE)  # (on the game PC bsa.py sits beside this file)

WORLD = 0x3C  # Tamriel
BOUNDS = (13000.0, -85500.0, 18500.0, -77500.0)  # x0, y0, x1, y1 (tools/nav/helgen.py)
MARGIN = 1500.0  # refs placed this far outside the bounds still count (big models reach in)
CATALOG = Path(os.environ.get("SK_CATALOG", "/tmp/claude-501/catalog"))
# Sites: the places the sim knows, each its own files (<site>-col.npz, <site>-refs.json...). "helgen": the town (Tamriel,
# around BOUNDS); "keep": Helgen Keep's interior, one cell (0005DE24 HelgenKeep01: the keep, the torture room, the caves
# and the bear, both factions' ways through; the location's two other cells (00013A66/00013A67) are a dozen refs each).
# Interior coordinates are the cell's own, as the game's are inside it. SK_SITE picks the one the CLI works on.
SITES = {"helgen": {"world": WORLD, "cells": None, "bounds": BOUNDS},
         "keep": {"world": None, "cells": [0x5DE24], "bounds": BOUNDS}}
SITE = os.environ.get("SK_SITE", "helgen")
GEO = CATALOG / ("geo" if SITE == "helgen" else f"geo-{SITE}")


def register_site(site, world=None, cells=None, bounds=None):
    """A generated site (tools/train/sites.py: one for any checkpoint): an interior (cells: its cell forms) or an exterior
    (world: the worldspace form, bounds: x0, y0, x1, y1 in game units). Idempotent."""
    SITES[site] = {"world": world, "cells": list(cells) if cells else None, "bounds": tuple(bounds) if bounds else BOUNDS}
    return SITES[site]


def geo_dir(site=None):
    """Where a site's extract (scene.json, meshes) lives. The generated sites share one mesh pool (models are shared)."""
    site = site or SITE
    return CATALOG / ("geo" if site == "helgen" else f"geo-{site}")


def fname(name, site=None):
    """A catalog file of a site: fname("col.npz") -> "helgen-col.npz" (the CLI's SK_SITE by default)."""
    return f"{site or SITE}-{name}"
PLUGINS = ["Skyrim.esm", "Update.esm", "Dawnguard.esm", "HearthFires.esm", "Dragonborn.esm", "SkyrimVR.esm"]
# Archives in the order the game resolves a path (first hit wins); loose files in Data/meshes beat them all.
ARCHIVES = ["Skyrim_VR - Main.bsa", "Skyrim - Patch.bsa", "Skyrim - Meshes1.bsa", "Skyrim - Meshes0.bsa"]
# (The VR install merges the DLC's assets into these: Meshes1 holds the meshes\\dlc0* paths. extract() searches those first, then every
# other *.bsa in Data for a model path: the first hit wins.)


def bsa_list(data_dir):
    d = Path(data_dir)
    names = [a for a in ARCHIVES if (d / a).exists()]
    names += sorted(p.name for p in d.glob("*.bsa") if p.name not in names)
    return names


# Base types whose placed refs are objects with a model.
MODEL_TYPES = {b"STAT", b"MSTT", b"ACTI", b"TACT", b"DOOR", b"FURN", b"CONT", b"TREE", b"FLOR", b"MISC", b"LIGH",
               b"SCOL", b"BOOK", b"WEAP", b"ARMO", b"ALCH", b"INGR", b"KEYM", b"SLGM", b"AMMO", b"APPA", b"IDLM",
               b"HAZD", b"ADDN", b"EXPL", b"GRAS", b"TXST", b"SOUN", b"NPC_", b"LVLN", b"ARMA", b"SCRL", b"LVLI"}
QUESTS = {0x3372B: "MQ101", 0xD0593: "MQ101DragonAttack"}  # whose stage scripts switch Helgen's attack on
HAVOK = 69.99124  # game units per Havok unit (Skyrim)


# ---------------------------------------------------------------- plugins (stdlib)

def _u32(b, o):
    return struct.unpack_from("<I", b, o)[0]


def _subrecords(data):
    out, p, big = [], 0, None
    while p + 6 <= len(data):
        st, sl = data[p:p + 4], struct.unpack_from("<H", data, p + 4)[0]
        if st == b"XXXX":
            big = _u32(data, p + 6)
            p += 6 + sl
            continue
        if big is not None:
            sl, big = big, None
        out.append((st, data[p + 6:p + 6 + sl]))
        p += 6 + sl
    return out


def _zstr(d):
    return bytes(d).split(b"\0", 1)[0].decode("cp1252", "replace")


class Plugin:
    def __init__(self, path, order):
        self.name, self.path = Path(path).name, path
        f = open(path, "rb")
        self.buf = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
        hsize = _u32(self.buf, 4)
        self.masters, p = [], 24
        while p < 24 + hsize:
            sl = struct.unpack_from("<H", self.buf, p + 4)[0]
            if self.buf[p:p + 4] == b"MAST":
                self.masters.append(_zstr(self.buf[p + 6:p + 6 + sl]))
            p += 6 + sl
        self.start = 24 + hsize
        self.order = order
        self.localized = bool(_u32(self.buf, 8) & 0x80)
        self._strings = None

    def string(self, d):
        """A FULL name: inline text, or (localized plugins) an id into Strings/<plugin>_English.STRINGS."""
        if not self.localized:
            return _zstr(d)
        if self._strings is None:
            self._strings = {}
            sdir = Path(self.path).parent / "Strings"
            want = (Path(self.name).stem + "_english.strings").lower()
            for f in (sdir.iterdir() if sdir.is_dir() else []):
                if f.name.lower() == want:
                    b = f.read_bytes()
                    n = _u32(b, 0)
                    base = 8 + 8 * n
                    for k in range(n):
                        sid, off = struct.unpack_from("<II", b, 8 + 8 * k)
                        self._strings[sid] = _zstr(b[base + off:b.find(b"\0", base + off) + 1])
        return self._strings.get(_u32(d, 0), "")

    def rid(self, fid):
        owner = self.masters[fid >> 24] if (fid >> 24) < len(self.masters) else self.name
        return (self.order.index(owner) << 24 | fid & 0xFFFFFF) if owner in self.order else fid

    def record(self, off):
        """(type, flags, fid, data, next offset) of the record at off."""
        b = self.buf
        typ, size, flags, fid = b[off:off + 4], _u32(b, off + 4), _u32(b, off + 8), _u32(b, off + 12)
        data = b[off + 24:off + 24 + size]
        if flags & 0x40000:
            data = zlib.decompress(data[4:])
        return typ, flags, fid, data, off + 24 + size

    def top_groups(self):
        off, b = self.start, self.buf
        while off < len(b):
            size = _u32(b, off + 4)
            yield b[off + 8:off + 12], off, off + size
            off += size


def _cell_range(bounds=BOUNDS, margin=MARGIN):
    x0, y0, x1, y1 = bounds
    return (math.floor((x0 - margin) / 4096), math.floor((y0 - margin) / 4096),
            math.floor((x1 + margin) / 4096), math.floor((y1 + margin) / 4096))


def _near(x, y, m=MARGIN, bounds=BOUNDS):
    x0, y0, x1, y1 = bounds
    return x0 - m <= x <= x1 + m and y0 - m <= y <= y1 + m


def _read_bases(pl, g0, g1, bases):
    """One top group of base records with models (MODEL_TYPES)."""
    off = g0 + 24
    while off < g1:
        typ, flags, fid, data, off = pl.record(off)
        if typ == b"GRUP":
            continue
        form = pl.rid(fid)
        if flags & 0x20:
            bases.pop(form, None)
            continue
        b = {"type": typ.decode(), "edid": "", "model": "", "name": "", "flags": flags}
        for st, d in _subrecords(data):
            if st == b"EDID":
                b["edid"] = _zstr(d)
            elif st == b"FULL" and len(d) >= 4:
                b["name"] = pl.string(d)
            elif st == b"MODL" and not b["model"]:
                b["model"] = _zstr(d)
            elif st == b"OBND" and len(d) >= 12:  # the object's bounds (an automatic door's: where it fires)
                b["obnd"] = list(struct.unpack_from("<6h", d, 0))
            elif st == b"FNAM" and typ == b"DOOR" and len(d) >= 1:  # 0x02: automatic (walk in: it loads)
                b["door_flags"] = d[0]
        bases[form] = b


def _read_quests(pl, g0, g1, aliases):
    """The QUST group: the aliases of QUESTS."""
    off = g0 + 24
    while off < g1:
        if pl.buf[off:off + 4] == b"GRUP":  # (dialogue children)
            off += _u32(pl.buf, off + 4)
            continue
        typ, flags, fid, data, off = pl.record(off)
        if pl.rid(fid) in QUESTS:
            al, cur = aliases.setdefault(f"{pl.rid(fid):08X}", {}), None
            for st, d in _subrecords(data):
                if st == b"ALST":
                    cur = al.setdefault(str(_u32(d, 0)), {"name": "", "forced": 0})
                elif st == b"ALLS":
                    cur = None
                elif cur is not None and st == b"ALID":
                    cur["name"] = _zstr(d)
                elif cur is not None and st == b"ALFR":
                    cur["forced"] = pl.rid(_u32(d, 0))


class PluginIndex:
    """(r927) `read_plugins` for many sites: each plugin is read once. The bases and aliases are every site's; of the cells, where each
    one's children group lies; of each worldspace's persistent cell (every site of it reads the whole of it), the parsed references.
    `site(id)` replays the records the site's own walk (`_walk_world`, `_walk_interior`) would have read, in the same order (the
    plugins', then the file's), so a later plugin overrides, moves and deletes as before. It returns what read_plugins does, with no
    `land` (the doors files and refs.json read none; geometry's own build uses read_plugins). Read-only: sites share the records.
    Before, the exporter read every plugin again for each of 3,103 sites: about 95 minutes."""

    def __init__(self, data_dir, plugins=PLUGINS):
        self.order = [p for p in plugins if (Path(data_dir) / p).exists()]
        self.pl = [Plugin(Path(data_dir) / name, self.order) for name in self.order]
        self.bases, self.aliases = {}, {}
        self.outer, self.pers, self.inner = {}, {}, {}  # (world, grid) / world / interior cell -> [(plugin, start, end, cell)]
        self.cells = {}  # world -> [(plugin, offset, form, grid)]; interior cell -> [(plugin, offset, form, edid)] under None
        self._parsed = {}
        for n, pl in enumerate(self.pl):
            for label, g0, g1 in pl.top_groups():
                if label in MODEL_TYPES:
                    _read_bases(pl, g0, g1, self.bases)
                elif label == b"QUST":
                    _read_quests(pl, g0, g1, self.aliases)
                elif label in (b"WRLD", b"CELL"):
                    self._cells(n, pl, g0 + 24, g1, label == b"CELL")

    def _cells(self, n, pl, off, end, interior):
        b = pl.buf
        world, cell, grid, blocks = None, None, None, False
        stack = [(off, end)]
        while stack:
            off, end = stack.pop()
            while off < end:
                if b[off:off + 4] == b"GRUP":
                    size, label = _u32(b, off + 4), _u32(b, off + 8)
                    gtype = struct.unpack_from("<i", b, off + 12)[0]
                    if gtype == 6 and pl.rid(label) == cell and (interior or world is not None):
                        seg = (n, off + 24, off + size, cell)
                        where = self.inner.setdefault(cell, []) if interior else self.pers.setdefault(world, []) if grid is None else self.outer.setdefault((world, grid), [])
                        where.append(seg)
                    elif gtype in ((2, 3) if interior else (1, 4, 5)):
                        if gtype == 1:
                            world = pl.rid(label)
                        elif not interior:
                            blocks = True
                        stack.append((off + size, end))
                        off, end = off + 24, off + size
                        continue
                    off += size
                    continue
                at = off
                rtyp, _flags, fid, data, off = pl.record(off)
                if rtyp == b"WRLD":
                    world, blocks = None, False
                elif rtyp == b"CELL":
                    cell, grid, edid = pl.rid(fid), None, ""
                    for st, d in _subrecords(data):
                        if st == b"XCLC" and blocks:
                            grid = struct.unpack_from("<ii", d, 0)
                        elif st == b"EDID":
                            edid = _zstr(d) if interior else ""
                    self.cells.setdefault(None if interior else world, []).append((n, at, cell, edid if interior else grid))

    def _refs(self, segs, grid, interior=False):
        """[(plugin, offset, form, the reference or None: deleted)] of the children groups `segs`."""
        out = []
        for n, start, end, cell in segs:
            pl = self.pl[n]
            stack = [(start, end)]
            while stack:
                off, end = stack.pop()
                while off < end:
                    if pl.buf[off:off + 4] == b"GRUP":
                        size = _u32(pl.buf, off + 4)
                        if struct.unpack_from("<i", pl.buf, off + 12)[0] in (8, 9, 10):
                            stack.append((off + size, end))
                            off, end = off + 24, off + size
                        else:
                            off += size
                        continue
                    at = off
                    rtyp, flags, fid, data, off = pl.record(off)
                    if rtyp in (b"REFR", b"PGRE", b"PHZD", b"ACHR"):
                        form = pl.rid(fid)
                        r = _ref(pl, rtyp, flags, form, data, cell, (0, 0) if interior else grid)
                        if r is not None and interior:
                            r["persistent"] = False
                        out.append((n, at, form, r))
        return out

    def _persistent(self, wid):
        """The world's persistent cell, parsed once: ({form: its records}, {form: the last one, deleted ones out})."""
        if wid not in self._parsed:
            by, last = {}, {}
            for e in self._refs(self.pers.get(wid, []), None):
                by.setdefault(e[2], []).append(e)
                last[e[2]] = e[3]
            self._parsed[wid] = by, {f: r for f, r in last.items() if r is not None}
        return self._parsed[wid]

    def site(self, site):
        sd = SITES[site]
        inner, wid, bounds = sd["cells"], sd.get("world") or WORLD, sd.get("bounds") or BOUNDS
        margin = sd.get("margin", MARGIN)
        gx0, gy0, gx1, gy1 = _cell_range(bounds, margin) if not inner else (1, 1, 0, 0)
        by, last = self._persistent(wid)
        near = lambda r: r is not None and gx0 <= gx1 and _near(r["pos"][0], r["pos"][1], margin, bounds)
        # (plugin, offset, form, reference, whose: 0 an outdoor cell's, 1 the persistent cell's, 2 the interior's)
        ev = [(*e, 0) for x in range(gx0, gx1 + 1) for y in range(gy0, gy1 + 1) for e in self._refs(self.outer.get((wid, (x, y)), []), (x, y))]
        ev += [(*e, 2) for c in sorted(set(inner or ())) for e in self._refs(self.inner.get(c, []), None, True)]
        # of the persistent ones, every record of each form that is ever near or is also one of the cells' own
        forms = {e[2] for e in ev}
        forms |= {f for f, es in by.items() if f not in forms and any(near(e[3]) for e in es)}
        ev += [(*e, 1) for f in forms for e in by.get(f, ())]
        ev.sort(key=lambda e: e[:2])
        refs, persistent = {}, {}
        for _n, _off, form, r, whose in ev:
            if r is None:
                refs.pop(form, None)
                if whose != 2:
                    persistent.pop(form, None)
                continue
            if whose == 1:
                persistent[form] = r
            if whose == 2 or near(r):
                refs[form] = r
            else:
                refs.pop(form, None)
        for r in list(refs.values()):
            p = r.get("parent")
            if p and p not in refs:
                far = persistent.get(p) if p in forms else last.get(p)
                if far is not None:
                    refs[p] = dict(far, far=True)
        cells = {}
        for _n, _at, form, g in self.cells.get(None if inner else wid, []):  # (in the walk's order)
            if inner:
                if form in inner:
                    cells[form] = {"grid": None, "edid": g}
            elif g is not None and gx0 <= g[0] <= gx1 and gy0 <= g[1] <= gy1:
                cells[form] = list(g)
        return self.order, self.bases, refs, cells, {}, self.aliases


def read_plugins(data_dir, plugins=PLUGINS, site=None):
    """Bases with models, the refs in and around Helgen (and every persistent Tamriel ref, for enable parents), and
    the landscape heights of the cells there. Later plugins override earlier ones, deleted records drop out.
    An interior site (SITES[site]["cells"]): the refs of those cells instead (no landscape)."""
    order = [p for p in plugins if (Path(data_dir) / p).exists()]
    bases, refs, cells, land, persistent, aliases = {}, {}, {}, {}, {}, {}
    sd = SITES[site or SITE]
    inner, wid, bounds = sd["cells"], sd.get("world") or WORLD, sd.get("bounds") or BOUNDS
    margin = sd.get("margin", MARGIN)
    gx0, gy0, gx1, gy1 = _cell_range(bounds, margin) if not inner else (1, 1, 0, 0)  # (interior: no Tamriel cell, its persistent refs only)
    for name in order:
        pl = Plugin(Path(data_dir) / name, order)
        for label, g0, g1 in pl.top_groups():
            if label in MODEL_TYPES:
                _read_bases(pl, g0, g1, bases)
            elif label == b"QUST":
                _read_quests(pl, g0, g1, aliases)
            elif label == b"WRLD":
                _walk_world(pl, g0 + 24, g1, refs, cells, land, persistent, (gx0, gy0, gx1, gy1), wid, bounds, margin)
            elif label == b"CELL" and inner:
                _walk_interior(pl, g0 + 24, g1, refs, cells, set(inner))
    # enable parents placed elsewhere in Tamriel's persistent cell
    for r in list(refs.values()):
        p = r.get("parent")
        if p and p not in refs and p in persistent:
            refs[p] = dict(persistent[p], far=True)
    return order, bases, refs, cells, land, aliases


def _walk_world(pl, off, end, refs, cells, land, persistent, grid, wid=WORLD, bounds=BOUNDS, margin=MARGIN):
    """The wanted world's group (Tamriel): cells inside the grid range, and the world's persistent cell (all of it)."""
    b = pl.buf
    gx0, gy0, gx1, gy1 = grid
    world, cell, cell_grid, blocks = None, None, None, False
    stack = [(off, end)]
    while stack:
        off, end = stack.pop()
        while off < end:
            typ, size = b[off:off + 4], _u32(b, off + 4)
            if typ == b"GRUP":
                label, gtype = _u32(b, off + 8), struct.unpack_from("<i", b, off + 12)[0]
                go = False
                if gtype == 1:
                    go = pl.rid(label) == wid
                elif gtype in (4, 5):
                    go = world == wid
                    blocks = True
                elif gtype == 6:
                    go = world == wid and pl.rid(label) == cell and (cell_grid is None or (
                        gx0 <= cell_grid[0] <= gx1 and gy0 <= cell_grid[1] <= gy1))
                elif gtype in (8, 9, 10):
                    go = True  # (only reached inside a wanted cell)
                if go:
                    if gtype == 1:
                        world = wid
                    stack.append((off + size, end))  # the rest of this level after the subgroup
                    off, end = off + 24, off + size
                    continue
                off += size
                continue
            rtyp, flags, fid, data, nxt = pl.record(off)
            off = nxt
            form = pl.rid(fid)
            if rtyp == b"WRLD":
                world, blocks = None, False  # set when its children group is entered
            elif rtyp == b"CELL":
                cell, cell_grid = form, None
                for st, d in _subrecords(data):
                    if st == b"XCLC" and blocks:  # (the world's persistent cell, before the blocks, has none or 0,0)
                        cell_grid = struct.unpack_from("<ii", d, 0)
                if cell_grid is not None and gx0 <= cell_grid[0] <= gx1 and gy0 <= cell_grid[1] <= gy1:
                    cells[form] = list(cell_grid)
            elif rtyp in (b"REFR", b"PGRE", b"PHZD", b"ACHR"):
                r = _ref(pl, rtyp, flags, form, data, cell, cell_grid)
                if r is None:
                    refs.pop(form, None)
                    persistent.pop(form, None)
                    continue
                if cell_grid is None:
                    persistent[form] = r
                if cell_grid is not None and _near(r["pos"][0], r["pos"][1], margin, bounds):
                    refs[form] = r
                elif cell_grid is None and _near(r["pos"][0], r["pos"][1], margin, bounds) and gx0 <= gx1:
                    refs[form] = r
                else:
                    refs.pop(form, None)
            elif rtyp == b"LAND":
                for st, d in _subrecords(data):
                    if st == b"VHGT" and cell_grid is not None:
                        land[cell] = {"grid": list(cell_grid), "vhgt": bytes(d[:4 + 33 * 33]).hex()}


def _walk_interior(pl, off, end, refs, cells, want):
    """The interior cells group: blocks (2), sub-blocks (3), each CELL then its children (6: persistent 8, temporary 9,
    distant 10); the refs of the wanted cells."""
    b = pl.buf
    cell = None
    stack = [(off, end)]
    while stack:
        off, end = stack.pop()
        while off < end:
            typ, size = b[off:off + 4], _u32(b, off + 4)
            if typ == b"GRUP":
                label, gtype = _u32(b, off + 8), struct.unpack_from("<i", b, off + 12)[0]
                go = gtype in (2, 3) or (gtype == 6 and pl.rid(label) in want) or gtype in (8, 9, 10)
                if go:
                    stack.append((off + size, end))
                    off, end = off + 24, off + size
                    continue
                off += size
                continue
            rtyp, flags, fid, data, nxt = pl.record(off)
            off = nxt
            form = pl.rid(fid)
            if rtyp == b"CELL":
                cell = form
                if form in want:
                    c = {"grid": None, "edid": ""}
                    for st, d in _subrecords(data):
                        if st == b"EDID":
                            c["edid"] = _zstr(d)
                    cells[form] = c
            elif rtyp in (b"REFR", b"PGRE", b"PHZD", b"ACHR") and cell in want:
                r = _ref(pl, rtyp, flags, form, data, cell, (0, 0))
                if r is None:
                    refs.pop(form, None)
                    continue
                r["persistent"] = False
                refs[form] = r


def _ref(pl, rtyp, flags, form, data, cell, cell_grid):
    if flags & 0x20:
        return None
    r = {"form": form, "kind": rtyp.decode(), "base": 0, "cell": cell, "pos": [0, 0, 0], "rot": [0, 0, 0],
         "scale": 1.0, "disabled": bool(flags & 0x800), "persistent": cell_grid is None, "parent": 0,
         "opposite": False, "edid": ""}
    for st, d in _subrecords(data):
        if st == b"NAME":
            r["base"] = pl.rid(_u32(d, 0))
        elif st == b"EDID":
            r["edid"] = _zstr(d)
        elif st == b"DATA" and len(d) >= 24:
            v = struct.unpack_from("<6f", d, 0)
            r["pos"], r["rot"] = list(v[:3]), list(v[3:])
        elif st == b"XSCL":
            r["scale"] = struct.unpack_from("<f", d, 0)[0]
        elif st == b"XESP" and len(d) >= 8:
            r["parent"], r["opposite"] = pl.rid(_u32(d, 0)), bool(_u32(d, 4) & 1)
        elif st == b"XPRM" and len(d) >= 32:
            v = struct.unpack_from("<7fI", d, 0)
            r["primitive"] = {"bounds": list(v[:3]), "type": v[7]}
        elif st == b"XLKR" and len(d) >= 8:  # a linked ref: (keyword, ref); keyword 0 is the plain GetLinkedRef()
            k, t = struct.unpack_from("<II", d, 0)
            r.setdefault("links", []).append([pl.rid(k) if k else 0, pl.rid(t)])
        elif st == b"XLOC" and len(d) >= 9:  # a lock: level (255: needs its key), key, flags
            r["lock"] = {"level": d[0], "key": pl.rid(_u32(d, 4)) if _u32(d, 4) else 0, "flags": d[8]}
        elif st == b"XTEL" and len(d) >= 4:  # a load door: where it leads (the door there; where it puts you)
            r["teleport"] = pl.rid(_u32(d, 0))
            if len(d) >= 28:
                r["teleport_to"] = list(struct.unpack_from("<6f", d, 4))
    r["flags"] = flags
    return r


def links(data_dir, out_path):
    """On the game PC (stdlib): every Helgen ref's linked refs (XLKR, by keyword) and primitive box ->
    {form: {links: [[keyword, ref]], primitive, pos, rot, base}} (hex form ids), for `triggers`."""
    _order, _bases, refs, *_ = read_plugins(data_dir)
    h = lambda v: f"{v:08X}"
    res = {h(f): {"links": [[h(k), h(t)] for k, t in r.get("links", [])], "primitive": r.get("primitive"),
                  "pos": r["pos"], "rot": r["rot"], "base": h(r["base"])}
           for f, r in refs.items() if r.get("links")}
    Path(out_path).write_text(json.dumps(res, indent=0))
    print(f"{len(res)} refs with linked refs -> {out_path}")


def doors_esm(data_dir, out_path):
    """On the game PC (stdlib): every Helgen door's lock (XLOC), load door (XTEL) and record flags ->
    {form: {lock: {level, key, flags} | None, teleport: form | None, flags}} (hex form ids), for `doors`."""
    _order, bases, refs, *_ = read_plugins(data_dir)
    h = lambda v: f"{v:08X}"
    res = {h(f): {"lock": dict(r["lock"], key=h(r["lock"]["key"])) if r.get("lock") else None,
                  "teleport": h(r["teleport"]) if r.get("teleport") else None, "teleport_to": r.get("teleport_to"),
                  "flags": r.get("flags", 0), "pos": r["pos"], "rot": r["rot"], "scale": r["scale"],
                  "auto": bool(bases.get(r["base"], {}).get("door_flags", 0) & 2), "obnd": bases.get(r["base"], {}).get("obnd"),
                  "base_flags": bases.get(r["base"], {}).get("flags", 0)}
           for f, r in refs.items() if bases.get(r["base"], {}).get("type") == "DOOR"}
    Path(out_path).write_text(json.dumps(res, indent=1))
    print(f"{len(res)} doors -> {out_path}")


def door_opens(out=CATALOG, geo=GEO):
    """The doors MQ101 / MQ101DragonAttack's stage fragments open or close (ObjectReference.SetOpen) or lock and
    unlock (Lock), as attack_switches reads their enables: [{quest, stage, ref, open | lock}]."""
    import pex  # tools/re/pex.py
    scene = json.loads((geo / "scene.json").read_text())
    props, frags = {}, {}
    names = {f"QF_{n}_{q}" for q, n in ((f"{k:08X}", v) for k, v in QUESTS.items())}
    for line in open(out / "bindings.txt", encoding="utf-8", errors="replace"):
        p = line.split()
        if len(p) >= 5 and p[0] == "P" and p[1] in names and p[3] == "obj":
            props[(p[1], p[2])] = (p[4], int(p[5]))
        elif len(p) >= 4 and p[0] == "F" and p[2] in names:
            frags[(p[2], p[3])] = int(p[1])
    res = []
    for script in sorted(names):
        quest = QUESTS[int(script.split("_")[-1], 16)]
        path = out / "scripts" / f"{script.lower()}.pex"
        if not path.exists():
            continue
        for _obj, _state, fname, fn in pex.load(path).functions():
            stage = frags.get((script, fname))
            if stage is None:
                continue
            temps = {}

            def target(v):
                if not v or v[0] != "id":
                    return None
                if v[1] in temps:
                    return temps[v[1]]
                name = v[1]
                if name.startswith("::") and name.endswith("_var"):
                    form, alias = props.get((script, name[2:-4]), (None, -1))
                    if alias >= 0:
                        a = scene.get("aliases", {}).get(form, {}).get(str(alias))
                        return f"{a['forced']:08X}" if a and a["forced"] else None
                    return form
                return None

            for op, args in fn["code"]:
                if op == "callmethod":
                    m = args[0][1].lower()
                    if m in ("getref", "getactorref", "getreference"):
                        temps[args[2][1]] = target(args[1])
                    elif m == "setopen":
                        t = target(args[1])
                        val = args[3] if len(args) > 3 else ("bool", True)
                        if t:
                            res.append({"quest": quest, "stage": stage, "ref": t, "open": bool(val[1])})
                    elif m == "lock":  # Lock(abLock = True): the keep's KeepLockedDoor1 unlocked at MQ101 300
                        t = target(args[1])
                        val = args[3] if len(args) > 3 else ("bool", True)
                        if t:
                            res.append({"quest": quest, "stage": stage, "ref": t, "lock": bool(val[1])})
                elif op in ("cast", "assign") and args[0] and args[0][0] == "id":
                    temps[args[0][1]] = target(args[1])
    res.sort(key=lambda e: (e["quest"] != "MQ101", e["stage"]))
    return res


def doors(esm_json, out=CATALOG, geo=GEO):
    """helgen-doors.json: each door in town: locked (never opens), a load door (XTEL: to an interior), the story's
    SetOpen calls on it by stage. (The door records' "open by default" flag is set on none of Helgen's.)"""
    esm = json.loads(Path(esm_json).read_text())
    try:
        opens = door_opens(out, geo)
    except Exception as e:
        print("no door opens:", e)
        opens = []
    res = {}
    for f, d in esm.items():
        lk = d.get("lock")
        res[f] = {"locked": bool(lk), "lock": lk, "load": bool(d.get("teleport")), "teleport": d.get("teleport"),
                  "teleport_to": d.get("teleport_to"), "auto": d.get("auto", False), "obnd": d.get("obnd"),
                  "pos": d.get("pos"), "rot": d.get("rot"), "scale": d.get("scale", 1.0),
                  "flags": d.get("flags", 0), "story": [e for e in opens if e["ref"] == f]}
    (out / fname("doors.json")).write_text(json.dumps({"doors": res, "opens": opens}, indent=1))
    print(f"{len(res)} doors ({sum(v['locked'] for v in res.values())} locked, {sum(v['load'] for v in res.values())} load "
          f"doors), {len(opens)} story SetOpen calls -> {out / fname('doors.json')}")


def extract(data_dir, out, site=None, meshes=None):
    """On the game PC: scene.json and the NIFs it needs, under out/ (kept between runs: a NIF already there is reused).
    meshes: a directory the NIFs are kept in instead (the generated sites share one pool: a model is extracted once)."""
    import bsa  # tools/re/bsa.py
    site = site or SITE
    data_dir, out = Path(data_dir), Path(out)
    out.mkdir(parents=True, exist_ok=True)
    mdir = Path(meshes) if meshes else out
    order, bases, refs, cells, land, aliases = read_plugins(data_dir, site=site)
    models = sorted({bases[r["base"]]["model"].lower().replace("/", "\\") for r in refs.values()
                     if r["base"] in bases and bases[r["base"]]["model"]})
    have, missing = 0, []
    archives = None
    for m in models:
        key = "meshes\\" + m
        dst = mdir / key.replace("\\", "/")
        if dst.exists():
            have += 1
            continue
        loose = data_dir / key.replace("\\", "/")
        blob = loose.read_bytes() if loose.exists() else None
        if blob is None:
            if archives is None:
                archives = [bsa.BSA(data_dir / a) for a in bsa_list(data_dir)]
            for a in archives:
                if key in a.files:
                    blob = a.read(key)
                    break
        if blob is None:
            missing.append(m)
            continue
        dst.parent.mkdir(parents=True, exist_ok=True)
        tmp = dst.with_name(f".{os.getpid()}.{dst.name}")  # (atomic: sites are built by several workers over one pool)
        tmp.write_bytes(blob)
        os.replace(tmp, dst)
        have += 1
    used = {r["base"] for r in refs.values()}
    scene = {"plugins": order, "bounds": SITES[site].get("bounds") or BOUNDS, "world": SITES[site]["world"], "site": site,
             "bases": {f"{k:08X}": v for k, v in bases.items() if k in used},
             "refs": sorted(refs.values(), key=lambda r: r["form"]), "cells": {f"{k:08X}": v for k, v in cells.items()},
             "land": {f"{k:08X}": v for k, v in land.items()}, "aliases": aliases, "missing_models": missing}
    (out / "scene.json").write_text(json.dumps(scene))
    print(f"{len(refs)} refs, {len(used)} bases, {len(models)} models ({have} extracted, {len(missing)} missing), "
          f"{len(land)} land cells -> {out}")


# ---------------------------------------------------------------- the attack: what MQ101 switches on and off

def attack_switches(out=CATALOG, geo=GEO):
    """Which refs the MQ101 / MQ101DragonAttack stage fragments enable or disable, at which stage: read from the
    fragment scripts (catalog/scripts/*.pex), their property values (bindings.txt) and the quests' forced alias refs.
    -> [{quest, stage, action ('enable'|'disable'), ref, via}] in stage order."""
    import pex  # tools/re/pex.py
    scene = json.loads((geo / "scene.json").read_text())
    props, frags = {}, {}
    names = {f"QF_{n}_{q}" for q, n in ((f"{k:08X}", v) for k, v in QUESTS.items())}
    for line in open(out / "bindings.txt", encoding="utf-8", errors="replace"):
        p = line.split()
        if len(p) >= 5 and p[0] == "P" and p[1] in names and p[3] == "obj":
            props[(p[1], p[2])] = (p[4], int(p[5]))
        elif len(p) >= 4 and p[0] == "F" and p[2] in names:
            frags[(p[2], p[3])] = int(p[1])
    events = []
    for script in sorted(names):
        quest = script.split("_")[-1]
        path = out / "scripts" / f"{script.lower()}.pex"
        if not path.exists():
            continue
        for _obj, _state, fname, fn in pex.load(path).functions():
            stage = frags.get((script, fname))
            if stage is None:
                continue
            temps = {}

            def target(v):
                if not v or v[0] != "id":
                    return None
                name = v[1]
                if name in temps:
                    return temps[name]
                if name.startswith("::") and name.endswith("_var"):
                    prop = name[2:-4]
                    form, alias = props.get((script, prop), (None, -1))
                    if alias >= 0:  # a quest alias: its forced ref
                        a = scene.get("aliases", {}).get(form, {}).get(str(alias))
                        return (f"{a['forced']:08X}", prop) if a and a["forced"] else None
                    return (form, prop) if form else None
                return None

            for op, args in fn["code"]:
                if op == "callmethod":
                    m = args[0][1].lower()
                    if m in ("getref", "getactorref", "getreference"):
                        temps[args[2][1]] = target(args[1])
                    elif m in ("enable", "enablenowait", "disable", "disablenowait"):
                        t = target(args[1])
                        if t:
                            events.append({"quest": QUESTS[int(quest, 16)], "stage": stage,
                                           "action": "enable" if m.startswith("enable") else "disable",
                                           "ref": t[0], "via": t[1]})
                elif op in ("cast", "assign") and args[0] and args[0][0] == "id":
                    temps[args[0][1]] = target(args[1])
    events.sort(key=lambda e: (e["quest"] != "MQ101", e["stage"]))
    return events


def enabled_mask(refs, switched=None):
    """Whether each ref is enabled, following enable parents (XESP, with 'opposite') up to the root; `switched`
    maps a ref's form id to the enable state a script has set it to (else its own 'initially disabled' flag)."""
    import numpy as np
    by = {r["form"]: r for r in refs}
    switched, memo = switched or {}, {}

    def on(f, depth=0):
        if f in memo:
            return memo[f]
        r = by.get(f)
        own = switched.get(f, not r["disabled"] if r else True)
        v = own
        if r and r["parent"] and depth < 32 and f not in switched:
            v = own and (on(r["parent"], depth + 1) != r["opposite"])
        memo[f] = v
        return v

    return np.array([on(r["form"]) for r in refs])


# Named moments of the intro: before anything ran; Alduin's attack (MQ101 up to stage 145 where the attack
# marker comes on, MQ101DragonAttack before 200 where the player is in the keep); after (every switch: the ruins
# the navmesh was made for).
PHASES = {"start": {}, "attack": {"MQ101": 145, "MQ101DragonAttack": 199}, "after": None}


def state(events, phase="attack"):
    """The enable switches set by a phase (a PHASES name, or {quest: last stage run}); None: all of them."""
    upto = PHASES[phase] if isinstance(phase, str) else phase
    sw = {}
    for e in events:  # (list order: MQ101DragonAttack's stages after MQ101's)
        if upto is None or e["stage"] <= upto.get(e["quest"], -1):
            sw[e["ref"]] = e["action"] == "enable"
    return sw


def debris(out=CATALOG):
    refs = json.loads((out / fname("refs.json")).read_text())["refs"]
    by = {r["form"]: r for r in refs}
    events = json.loads((out / fname("attack.json")).read_text())["events"]
    kids = {}
    for r in refs:
        if r["parent"]:
            kids.setdefault(r["parent"], []).append(r)
    rows = []
    for e in events:
        sw = by.get(e["ref"])
        ch = kids.get(e["ref"], [])
        geo = sum(c["vis_tris"] + c["col_tris"] > 0 for c in ch)
        kinds = {}
        for c in ch:
            k = c["type"] + ("~" if c["opposite"] else "")
            kinds[k] = kinds.get(k, 0) + 1
        sample = sorted({c["edid"] for c in ch if c["vis_tris"] + c["col_tris"]})[:6]
        rows.append(dict(e, name=(sw or {}).get("ref_edid") or (sw or {}).get("edid", "?"), initially_disabled=(sw or {}).get("disabled"),
                         pos=[round(v) for v in sw["pos"]] if sw else None, children=len(ch), with_geometry=geo,
                         kinds=kinds, sample=sample, child_forms=[c["form"] for c in ch]))
        print(f"{e['quest']:>17} {e['stage']:>4} {e['action']:<7} {e['ref']} {rows[-1]['name']:<34} "
              f"{'(off at start)' if rows[-1]['initially_disabled'] else '(on at start) '} {len(ch):>3} children "
              f"({geo} with geometry) {kinds} {', '.join(sample)}")
    a = json.loads((out / fname("attack.json")).read_text())
    a["switches"] = rows
    (out / fname("attack.json")).write_text(json.dumps(a, indent=1))
    for ph in PHASES:
        on = [r for r in refs if r["on"][ph] and r["vis_tris"] + r["col_tris"]]
        print(f"{ph}: {len(on)} refs with geometry enabled")
    print(out / fname("attack.json"))


# ---------------------------------------------------------------- trigger volumes: what blocks a player as it goes

# The trigger scripts of the attack that change what blocks a player, as the sim runs them per body (each game runs
# them for its own player): onTriggerEnter by the player -> enable/disable refs or set a stage. Their effects:
#   dunCGEnableDisableScript   onCellLoad caches GetLinkedRef(Structure / FX / Clutter keyword); onTriggerEnter by
#                              the player: Enable (TriggerType 0) or Disable (1) each linked ref found (no fade; the
#                              linked refs are enable parents, their children follow). Every entry, no state.
#   defaultSetStageTrigSCRIPT  state waitingForPlayer; onTriggerEnter by the player: if prereqStageOPT is -1 or done,
#                              SetStage(stage) (whose fragment enables/disables refs), then (doOnce, default true)
#                              goes to hasBeenTriggered and (disableWhenDone, default true) disables itself.
# Not modelled (someone else's entry, or nothing that blocks): defaultSetStageTRIGSpecificActor (an NPC's entry),
# defaultActorEnableDisableLinkedRef (Alduin's), dunCGfakeExplosionTriggerScript (the dragon's: an explosion),
# dunCGPlayerInSquareTriggerScript (starts the dragon's combat), dunCGFireTriggerScript (an explosion on whoever).
TRIGGER_SCRIPTS = {"dunCGEnableDisableScript": "linked", "defaultSetStageTrigSCRIPT": "setstage"}
TRIGGER_SKIPPED = {"defaultSetStageTRIGSpecificActor": "an NPC's entry, not the player's",
                   "defaultActorEnableDisableLinkedRef": "the dragon's entry",
                   "dunCGfakeExplosionTriggerScript": "the dragon's entry: an explosion",
                   "dunCGPlayerInSquareTriggerScript": "starts the dragon's combat",
                   "dunCGFireTriggerScript": "an explosion on whoever enters"}
CANON = {k.lower(): k for k in (*TRIGGER_SCRIPTS, *TRIGGER_SKIPPED)}
SCRIPT_DEFAULTS = {"defaultSetStageTrigSCRIPT": {"prereqStageOPT": -1, "doOnce": True, "disableWhenDone": True}}


def triggers(out=CATALOG):
    """helgen-triggers.json: the player-entered trigger volumes (box, transform, script, properties, linked refs by
    keyword) and what each does, from helgen-links.json (`links`, on the PC), world.txt's script lines and refs."""
    refs = json.loads((out / fname("refs.json")).read_text())["refs"]
    by = {r["form"]: r for r in refs}
    links = json.loads((out / fname("links.json")).read_text())
    scripts, props = {}, {}
    for line in open(out / "world.txt", encoding="utf-8", errors="replace"):
        if line[:2] not in ("S ", "P "):
            continue
        p = line.split()
        if p[0] == "S":  # (Papyrus names are case-insensitive: defaultsetStageTrigSCRIPT)
            scripts.setdefault(p[1], []).append(CANON.get(p[2].lower(), p[2]))
        elif len(p) >= 5:
            v = p[4:]
            val = v[1] if v[0] == "obj" else (int(v[1]) if v[0] == "int" else (v[1] in ("1", "True", "true") if v[0] == "bool" else
                                                                             (float(v[1]) if v[0] == "float" else v[1])))
            props.setdefault((p[1], CANON.get(p[2].lower(), p[2])), {})[p[3]] = val
    quests = {f"{k:08X}": v for k, v in QUESTS.items()}
    out_t, skipped = [], []
    for r in refs:
        sc = scripts.get(r["form"], []) or scripts.get(r["base"], [])
        for name in sc:
            if name not in TRIGGER_SCRIPTS and name not in TRIGGER_SKIPPED:
                continue
            if name in TRIGGER_SKIPPED:
                skipped.append({"form": r["form"], "script": name, "why": TRIGGER_SKIPPED[name], "pos": r["pos"]})
                continue
            if not r.get("primitive"):
                skipped.append({"form": r["form"], "script": name, "why": "no primitive box", "pos": r["pos"]})
                continue
            pv = dict(SCRIPT_DEFAULTS.get(name, {}))
            pv.update(props.get((r["base"], name), {}))
            pv.update(props.get((r["form"], name), {}))
            t = {"form": r["form"], "base": r["base"], "script": name, "pos": r["pos"], "rot": r["rot"],
                 "bounds": r["primitive"]["bounds"], "parent": r["parent"], "opposite": r["opposite"],
                 "disabled": r["disabled"], "props": pv, "links": {}, "actions": []}
            kw = {v: k for k, v in pv.items() if isinstance(v, str) and k in ("Structure", "FX", "Clutter")}
            for k, ref in (links.get(r["form"]) or {}).get("links", []):
                t["links"][kw.get(k, k)] = ref
            if TRIGGER_SCRIPTS[name] == "linked":
                for k in ("Structure", "FX", "Clutter"):  # (the script's order)
                    if k in t["links"]:
                        t["actions"].append({"do": "enable" if pv.get("TriggerType", 0) == 0 else "disable", "ref": t["links"][k], "via": k})
            else:
                q = quests.get(pv.get("myQuest"))
                if q is None:
                    skipped.append({"form": r["form"], "script": name, "why": f"quest {pv.get('myQuest')} not modelled", "pos": r["pos"]})
                    continue
                t["actions"].append({"do": "setstage", "quest": q, "stage": pv["stage"], "prereq": pv["prereqStageOPT"]})
                if pv.get("disableWhenDone"):
                    t["actions"].append({"do": "disable", "ref": r["form"], "via": "disableWhenDone"})
            out_t.append(t)
    res = {"triggers": out_t, "skipped": skipped,
           "scripts": {"linked": "onTriggerEnter(player): Enable (TriggerType 0) / Disable (1) GetLinkedRef(Structure, FX, Clutter)",
                       "setstage": "onTriggerEnter(player): SetStage(stage) if prereqStageOPT is -1 or done; once; disableWhenDone disables itself"}}
    (out / fname("triggers.json")).write_text(json.dumps(res, indent=1))
    for t in out_t:
        acts = ", ".join(f"{a['do']} {a.get('ref', '')}{a.get('quest', '')}{' ' + str(a['stage']) if 'stage' in a else ''}"
                         f"{' (' + a['via'] + ')' if a.get('via') else ''}" for a in t["actions"])
        print(f"{t['form']} {t['script']:<26} at {[round(v) for v in t['pos']]} box {[round(v) for v in t['bounds']]}: {acts}")
    print(f"{len(out_t)} triggers, {len(skipped)} skipped -> {out / fname('triggers.json')}")
    return res


# ---------------------------------------------------------------- verification

def _splat(np, tris, box, res, zcut=None):
    """Top-down height image (max z per pixel, optionally only below zcut) by sampling points on each triangle."""
    x0, y0, x1, y1 = box
    W, H = int((x1 - x0) / res), int((y1 - y0) / res)
    img = np.full(H * W, -np.inf, np.float32)
    lo, hi = tris[:, :, :2].min(1), tris[:, :, :2].max(1)
    keep = (hi[:, 0] >= x0) & (lo[:, 0] <= x1) & (hi[:, 1] >= y0) & (lo[:, 1] <= y1)
    if zcut is not None:
        keep &= tris[:, :, 2].min(1) <= zcut
    t = tris[keep].astype(np.float64)
    e1, e2 = t[:, 1] - t[:, 0], t[:, 2] - t[:, 0]
    area = np.abs(e1[:, 0] * e2[:, 1] - e1[:, 1] * e2[:, 0]) / 2 / res ** 2
    edge = np.maximum(np.hypot(*e1[:, :2].T), np.hypot(*e2[:, :2].T)) / res
    n = np.clip((area * 8 + edge * 3).astype(int) + 3, 3, 60000)
    rng = np.random.default_rng(0)
    for k in np.unique(2 ** np.ceil(np.log2(n)).astype(int)):
        sel = np.where(2 ** np.ceil(np.log2(n)).astype(int) == k)[0]
        for c in range(0, len(sel), max(1, 4_000_000 // k)):
            s = sel[c:c + max(1, 4_000_000 // k)]
            u, v = rng.random((len(s), k)), rng.random((len(s), k))
            f = u + v > 1
            u[f], v[f] = 1 - u[f], 1 - v[f]
            P = t[s, 0][:, None] + u[..., None] * e1[s][:, None] + v[..., None] * e2[s][:, None]
            P = P.reshape(-1, 3)
            if zcut is not None:
                P = P[P[:, 2] <= zcut]
            ix, iy = ((P[:, 0] - x0) / res).astype(int), ((y1 - P[:, 1]) / res).astype(int)
            ok = (ix >= 0) & (ix < W) & (iy >= 0) & (iy < H)
            np.maximum.at(img, iy[ok] * W + ix[ok], P[ok, 2].astype(np.float32))
    return img.reshape(H, W)


def _shade(np, img, res, zlo, zhi):
    from PIL import Image
    z = np.where(np.isfinite(img), img, zlo)
    gy, gx = np.gradient(z, res)
    light = np.clip(0.6 + 0.4 * (-gx - gy) / np.sqrt(1 + gx * gx + gy * gy) / 1.4, 0.25, 1)
    f = np.clip((z - zlo) / max(1, zhi - zlo), 0, 1)
    rgb = np.stack([40 + 215 * f, 60 + 170 * (1 - np.abs(f - 0.5) * 2), 230 - 200 * f], -1) * light[..., None]
    rgb[~np.isfinite(img)] = (12, 12, 16)
    return Image.fromarray(rgb.clip(0, 255).astype(np.uint8))


def render(path=None, out=CATALOG, phase="attack"):
    """Verification sheet: the town top-down (visual, by height, enable state during the attack) with the navmesh's
    edges over it; the tower, the inn and the keep cut away at several heights, visual beside collision."""
    import numpy as np
    from PIL import Image, ImageDraw
    import helgen
    path = path or str(out / fname("geo.png"))
    vis, refs = load("vis", out)
    col, _ = load("col", out)
    on = np.array([r["on"][phase] for r in refs])
    sel = lambda z, flt=True: z["tris"][(z["ref"] < 0) | on[np.maximum(z["ref"], 0)] & flt]
    vt = sel(vis, (vis["flags"] & 4) == 0)
    ct = sel(col, ~np.isin(col["layer"], (12, 15, 21, 22, 23, 34, 35, 37, 41, 42)))  # no triggers, zones, picks
    h = helgen.Helgen()
    walls = h.walls()

    def panel(tris, box, res, zcut, title, zr=None):
        img = _splat(np, tris, box, res, zcut)
        fin = img[np.isfinite(img)]
        zlo, zhi = zr or (np.percentile(fin, 1), np.percentile(fin, 99.5))
        im = _shade(np, img, res, zlo, zhi)
        d = ImageDraw.Draw(im)
        x0, y0, x1, y1 = box
        px = lambda p: ((p[0] - x0) / res, (y1 - p[1]) / res)
        for a, b in walls:
            if zcut is None or min(a[2], b[2]) <= zcut + 50:
                d.line([px(a), px(b)], fill=(255, 255, 255), width=1)
        for name, p in {**helgen.PLACES, **helgen.TROUBLE}.items():
            if x0 <= p[0] <= x1 and y0 <= p[1] <= y1:
                x, y = px(p)
                d.ellipse([x - 4, y - 4, x + 4, y + 4], outline=(255, 0, 255), width=2)
                d.text((x + 6, y - 6), name, fill=(255, 0, 255))
        d.rectangle([0, 0, im.width, 14], fill=(0, 0, 0))
        d.text((3, 1), f"{title}  z {zlo:.0f}..{zhi:.0f}", fill=(255, 255, 255))
        return im

    town = panel(vt, BOUNDS, 5.0, None, f"Helgen, visual geometry, phase '{phase}' (white: navmesh edges)")
    zooms = [("tower", (14100, -83750, 15300, -82550), [(8600, "below 8600"), (8850, "below 8850"), (9150, "below 9150")]),
             ("inn", (15250, -84050, 16450, -82950), [(8650, "below 8650"), (8800, "below 8800 (upper floor)"), (9300, "roof")]),
             ("keep", (13700, -79400, 16900, -76200), [(None, "all")])]
    rows = []
    for name, box, cuts in zooms:
        res = max((box[2] - box[0]) / 360, 1.5)
        cells = []
        for z, label in cuts:
            for tris, kind in ((vt, "visual"), (ct, "collision")):
                cells.append(panel(tris, box, res, z, f"{name} {kind}, {label}"))
        rows.append(cells)
    W = max(town.width, max(sum(c.width for c in r) for r in rows))
    Ht = town.height + sum(max(c.height for c in r) for r in rows)
    sheet = Image.new("RGB", (W, Ht), (0, 0, 0))
    sheet.paste(town, (0, 0))
    y = town.height
    for r in rows:
        x = 0
        for c in r:
            sheet.paste(c, (x, y))
            x += c.width
        y += max(c.height for c in r)
    sheet.save(path)
    print(path, sheet.size)


def probe(x, y, z=None, out=CATALOG, radius=0.0):
    """Every surface straight above or below (x, y): z, which ref, its base. Visual and collision."""
    import numpy as np
    for which in ("vis", "col"):
        g, refs = load(which, out)
        t = g["tris"].astype(np.float64)
        a, b, c = t[:, 0], t[:, 1], t[:, 2]
        v0, v1 = b[:, :2] - a[:, :2], c[:, :2] - a[:, :2]
        v2 = np.array([x, y]) - a[:, :2]
        d = v0[:, 0] * v1[:, 1] - v0[:, 1] * v1[:, 0]
        ok = np.abs(d) > 1e-9
        d = np.where(ok, d, 1)
        u = (v2[:, 0] * v1[:, 1] - v2[:, 1] * v1[:, 0]) / d
        w = (v0[:, 0] * v2[:, 1] - v0[:, 1] * v2[:, 0]) / d
        m = np.where(ok & (u >= 0) & (w >= 0) & (u + w <= 1))[0]
        zs = a[m, 2] + u[m] * (b[m, 2] - a[m, 2]) + w[m] * (c[m, 2] - a[m, 2])
        hits = sorted(zip(zs, m), reverse=True)
        print("   (enabled at [s]tart, during the [a]ttack, a[f]ter)") if which == "vis" else None
        print(f"{which} at ({x:.0f}, {y:.0f}):")
        for zz, i in hits:
            if z is not None and abs(zz - z) > 600:
                continue
            r = refs[g["ref"][i]] if g["ref"][i] >= 0 else {"form": "-", "edid": "landscape", "parent": None, "on": {}}
            extra = f" layer {g['layer'][i]}" if which == "col" else ""
            on = "".join("saf"[k] if r["on"].get(ph, True) else "-" for k, ph in enumerate(PHASES))
            print(f"   z {zz:8.1f}  [{on}] {r['form']} {r['edid']}{extra}{' parent ' + r['parent'] if r.get('parent') else ''}")
    return


def fetch(host="nobody@localhost"):
    """From the Mac: run `extract` on the game PC (tools copied to a scratch dir there), copy the result back."""
    import subprocess
    data = "~/.steam/debian-installation/steamapps/common/SkyrimVR/Data"
    rt, ro = "/tmp/sk-geo-tools", "~/skyrimvr/cache/geo"
    subprocess.run(["ssh", host, f"mkdir -p {rt} {ro}"], check=True)
    subprocess.run(["scp", "-q", os.path.join(HERE, "geometry.py"), os.path.join(HERE, "..", "re", "bsa.py"), f"{host}:{rt}/"], check=True)
    # (low priority: the game may be running a test)
    subprocess.run(["ssh", host, f"cd {rt} && nice -n 19 ionice -c3 python3 -I {rt}/geometry.py extract {data} {ro}"], check=True)
    GEO.mkdir(parents=True, exist_ok=True)
    subprocess.run(f"ssh {host} 'tar -C {ro} -cf - .' | tar -C {GEO} -xf -", shell=True, check=True)
    print("copied to", GEO)


# ---------------------------------------------------------------- NIFs (numpy from here on)

NODES = {"NiNode", "BSFadeNode", "BSLeafAnimNode", "BSMultiBoundNode", "BSOrderedNode", "BSTreeNode", "BSValueNode",
         "NiBillboardNode", "NiSwitchNode", "BSBlastNode", "BSDamageStage", "BSDebrisNode", "BSMasterParticleSystem",
         "NiLODNode", "BSRangeNode"}
TRISHAPES = {"BSTriShape", "BSMeshLODTriShape", "BSLODTriShape"}


ROOT_LOCAL_IGNORED = os.environ.get("SK_NIF_ROOT", "ignore") == "ignore"


class Nif:
    """The parts of an SSE NIF (20.2.0.7, BS stream 100) the sim needs: the node tree with its transforms, the
    BSTriShapes it draws and the Havok shapes it collides with. Block sizes are in the header, so every other
    block type is skipped unread."""

    def __init__(self, data):
        import numpy as np
        self.np, b = np, data
        self.b = b
        p = b.index(b"\n") + 1
        ver, _, _, n, self.bsver = struct.unpack_from("<IBIII", b, p)
        assert ver == 0x14020007, f"NIF version {ver:x}"
        p += 17
        for _ in range(3):  # export info
            p += 1 + b[p]
        nt = struct.unpack_from("<H", b, p)[0]
        p += 2
        types = []
        for _ in range(nt):
            k = _u32(b, p)
            types.append(b[p + 4:p + 4 + k].decode())
            p += 4 + k
        idx = struct.unpack_from(f"<{n}H", b, p)
        p += 2 * n
        sizes = struct.unpack_from(f"<{n}I", b, p)
        p += 4 * n
        ns = _u32(b, p)
        p += 8
        self.strings = []
        for _ in range(ns):
            k = _u32(b, p)
            self.strings.append(b[p + 4:p + 4 + k].decode("cp1252", "replace"))
            p += 4 + k
        p += 4 + 4 * _u32(b, p)  # groups
        self.types, self.off = [], []
        for i in range(n):
            self.types.append(types[idx[i] & 0x7FFF])
            self.off.append(p)
            p += sizes[i]
        self.vis, self.col = [], []  # (tris (k,3,3), flags) / (tris, layer, material)
        self.skipped = []

    def f(self, o, n=1):
        v = struct.unpack_from(f"<{n}f", self.b, o)
        return v if n > 1 else v[0]

    def i(self, o):
        return struct.unpack_from("<i", self.b, o)[0]

    def av(self, k):
        """NiAVObject fields of block k: name, flags, local transform (R, t, s), collision ref, end offset."""
        o = self.off[k]
        name = self.i(o)
        o += 4
        o += 4 + 4 * _u32(self.b, o)  # extra data
        o += 4  # controller
        flags = _u32(self.b, o)
        t = self.np.array(self.f(o + 4, 3))
        R = self.np.array(self.f(o + 16, 9)).reshape(3, 3)
        s = self.f(o + 52)
        coll = self.i(o + 56)
        return (self.strings[name] if 0 <= name < len(self.strings) else ""), flags, (R, t, s), coll, o + 60

    def parse(self):
        np = self.np
        I = (np.eye(3), np.zeros(3), 1.0)
        self._walk(0, I, False, set())
        return self

    def _walk(self, k, parent, hidden, seen):
        if k < 0 or k >= len(self.types) or k in seen:
            return
        seen.add(k)
        t = self.types[k]
        if t not in NODES and t not in TRISHAPES:
            if t in ("NiTriShape", "NiTriStrips", "NiParticleSystem", "BSDynamicTriShape"):
                self.skipped.append(t)
            return
        name, flags, local, coll, o = self.av(k)
        Rp, tp, sp = parent
        R, tl, s = local
        if k == 0 and ROOT_LOCAL_IGNORED:
            # (the game puts a reference's 3D root where the reference says, replacing the root node's own transform:
            # WRCastleBridge01's root is turned 90 degrees in the file, and with it applied the sim's bridge lay across
            # the way the game's navmesh walks over it)
            R, tl, s = self.np.eye(3), self.np.zeros(3), 1.0
        # NIF rotations are stored row-major and act on column vectors: v_parent = R v s + t
        world = (Rp @ R, Rp @ (tl * sp) + tp, sp * s)
        hidden = hidden or bool(flags & 1) or name.lower().startswith("editormarker")
        if coll >= 0:
            self._collision(coll, world)
        if t in TRISHAPES:
            if not hidden:
                self._trishape(k, o, world)
            return
        n = _u32(self.b, o)
        kids = struct.unpack_from(f"<{n}i", self.b, o + 4)
        if t == "NiSwitchNode":  # only the active child is drawn
            e = o + 4 + 4 * n
            e += 4 + 4 * _u32(self.b, e)
            active = _u32(self.b, e + 2)
            kids = [c for j, c in enumerate(kids) if j == active]
        for c in kids:
            self._walk(c, world, hidden, seen)

    # -- visual
    def _trishape(self, k, o, world):
        np, b = self.np, self.b
        o += 16  # bounding sphere
        skin, shader, alpha = struct.unpack_from("<3i", b, o)
        o += 12
        desc = struct.unpack_from("<Q", b, o)[0]
        ntri, nvert, dsize = struct.unpack_from("<HHI", b, o + 8)
        o += 16
        skinned = None
        if skin >= 0 or dsize == 0 or nvert == 0:
            skinned = self._skin_partition(skin)  # (SSE keeps a skinned shape's vertices in its partition)
            if skinned is None:
                self.skipped.append("skinned BSTriShape")
                return
        flags = 0
        st = self.types[shader] if 0 <= shader < len(self.types) else ""
        if st == "BSEffectShaderProperty":
            return  # fire, smoke, glow: no depth
        if st == "BSLightingShaderProperty":
            f1, f2 = struct.unpack_from("<II", b, self.off[shader] + 16)
            flags |= (4 if f1 & 0x0C000000 else 0) | (2 if f2 & 0x10 else 0)
        if 0 <= alpha < len(self.types) and self.types[alpha] == "NiAlphaProperty":
            ao = self.off[alpha] + 4
            ao += 4 + 4 * _u32(b, ao) + 4
            af = struct.unpack_from("<H", b, ao)[0]
            if af & 0x200:
                flags |= 1
            elif af & 1:
                return  # blended, no alpha test: glass, cobwebs, mist (the depth pass skips them)
        if skinned is not None:
            v, tri = skinned  # (bind pose: the trees at rest)
        else:
            v = self._positions(o, nvert, desc)
            o += nvert * (desc & 0xF) * 4
            tri = np.frombuffer(b, np.uint16, ntri * 3, o).reshape(ntri, 3).astype(np.int64)
        tri = tri[(tri < len(v)).all(1)]
        R, t, s = world
        w = v @ R.T * s + t
        self.vis.append((w[tri].astype(np.float32), np.full(len(tri), flags, np.uint8), k))

    def _positions(self, o, n, desc):
        np = self.np
        stride = (desc & 0xF) * 4
        raw = np.frombuffer(self.b, np.uint8, n * stride, o).reshape(n, stride)
        if (desc >> 44) & 0x400 or self.bsver == 100:  # SSE: full precision positions
            return raw[:, :12].copy().view(np.float32).reshape(n, 3).astype(np.float64)
        return raw[:, :6].copy().view(np.float16).reshape(n, 3).astype(np.float64)

    def _skin_partition(self, skin):
        """NiSkinInstance -> NiSkinPartition (SSE): the shared vertex buffer and each partition's triangles."""
        np, b = self.np, self.b
        if not (0 <= skin < len(self.types)) or self.types[skin] not in ("NiSkinInstance", "BSDismemberSkinInstance"):
            return None
        part = self.i(self.off[skin] + 4)
        if not (0 <= part < len(self.types)) or self.types[part] != "NiSkinPartition" or self.bsver != 100:
            return None
        o = self.off[part]
        nparts, dsize, vsize = struct.unpack_from("<III", b, o)
        desc = struct.unpack_from("<Q", b, o + 12)[0]
        if not vsize or not dsize:
            return None
        nv = dsize // vsize
        v = self._positions(o + 20, nv, desc)
        o += 20 + dsize
        tris = []
        for _ in range(nparts):
            pv, pt, pb, ps, pw = struct.unpack_from("<5H", b, o)
            o += 10 + 2 * pb
            vmap = None
            if b[o]:
                vmap = np.frombuffer(b, np.uint16, pv, o + 1).astype(np.int64)
                o += 2 * pv
            o += 1
            if b[o]:
                o += 4 * pv * pw
            o += 1
            strips = struct.unpack_from(f"<{ps}H", b, o)
            o += 2 * ps
            has_faces = b[o]
            o += 1
            local = []
            if has_faces:
                if ps:
                    for sl in strips:
                        idx = struct.unpack_from(f"<{sl}H", b, o)
                        o += 2 * sl
                        local += [idx[j:j + 3] for j in range(sl - 2)]
                else:
                    local = np.frombuffer(b, np.uint16, 3 * pt, o).reshape(pt, 3)
                    o += 6 * pt
            if b[o]:
                o += pv * pw
            o += 1
            o += 2 + 8  # LOD level, global vertex desc
            o += 6 * pt  # (the triangles again, global indices)
            local = np.array(local, np.int64).reshape(-1, 3)
            if vmap is not None and len(local):
                local = vmap[np.minimum(local, len(vmap) - 1)]
            tris.append(local)
        return v, (np.concatenate(tris) if tris else np.zeros((0, 3), np.int64))

    # -- collision
    def _collision(self, k, world):
        if self.types[k] not in ("bhkCollisionObject", "bhkSPCollisionObject", "bhkBlendCollisionObject"):
            return
        body = self.i(self.off[k] + 6)
        if body < 0 or not self.types[body].startswith("bhkRigidBody"):
            return
        o = self.off[body]
        shape, filt = self.i(o), _u32(self.b, o + 4)
        np = self.np
        R, t, s = world
        T = (R * HAVOK, t)  # havok units -> nif units (collision ignores node scale)
        if self.types[body] == "bhkRigidBodyT":
            tr = np.array(self.f(o + 52, 3))
            q = self.f(o + 68, 4)
            T = (T[0] @ _quat(np, q), T[0] @ tr + T[1])
        self._shape(shape, T, filt & 0x7F, 0, 0)

    def _emit(self, tris, T, layer, material):
        np = self.np
        if len(tris):
            M, t = T
            w = tris.reshape(-1, 3) @ M.T + t
            n = len(tris)
            self.col.append((w.reshape(n, 3, 3).astype(np.float32), np.full(n, layer, np.uint8),
                             np.full(n, material, np.uint32)))

    def _shape(self, k, T, layer, material, depth):
        if k < 0 or k >= len(self.types) or depth > 16:
            return
        np, b, o, t = self.np, self.b, self.off[k], self.types[k]
        if t == "bhkMoppBvTreeShape":
            self._shape(self.i(o), T, layer, material, depth + 1)
        elif t in ("bhkListShape", "bhkConvexListShape"):
            n = _u32(b, o)
            for c in struct.unpack_from(f"<{n}i", b, o + 4):
                self._shape(c, T, layer, material, depth + 1)
        elif t in ("bhkTransformShape", "bhkConvexTransformShape"):
            m = np.array(self.f(o + 20, 16)).reshape(4, 4).T  # column-major hkTransform
            M, tt = T
            self._shape(self.i(o), (M @ m[:3, :3], M @ m[:3, 3] + tt), layer, _u32(b, o + 4), depth + 1)
        elif t == "bhkConvexVerticesShape":
            n = _u32(b, o + 32)
            v = np.array(self.f(o + 36, 4 * n)).reshape(n, 4)[:, :3] if n else np.zeros((0, 3))
            self._emit(_hull(np, v), T, layer, _u32(b, o))
        elif t == "bhkBoxShape":
            hx, hy, hz = self.f(o + 16, 3)
            c = np.array([[x, y, z] for x in (-hx, hx) for y in (-hy, hy) for z in (-hz, hz)])
            self._emit(_hull(np, c), T, layer, _u32(b, o))
        elif t == "bhkSphereShape":
            self._emit(_hull(np, _ball(np, np.zeros(3), self.f(o + 4))), T, layer, _u32(b, o))
        elif t == "bhkCapsuleShape":
            p1, r1, p2, r2 = np.array(self.f(o + 16, 3)), self.f(o + 28), np.array(self.f(o + 32, 3)), self.f(o + 44)
            self._emit(_hull(np, np.vstack([_ball(np, p1, r1), _ball(np, p2, r2)])), T, layer, _u32(b, o))
        elif t == "bhkCompressedMeshShape":
            self._cms(self.i(o + 52), T, layer)
        elif t == "bhkNiTriStripsShape":  # old-style mesh collision (an uprooted tree in Helgen): NiTriStripsData
            n = _u32(b, o + 48)
            datas = struct.unpack_from(f"<{n}i", b, o + 52)
            lay = [b[o + 56 + 4 * n + 4 * j] for j in range(_u32(b, o + 52 + 4 * n))]
            M, tt = T
            for j, d in enumerate(datas):
                if 0 <= d < len(self.types) and self.types[d] == "NiTriStripsData":
                    # (its vertices are in NIF units, not Havok's)
                    self._emit(self._strips(d), (M / HAVOK, tt), (lay[j] if j < len(lay) else 0) or layer, _u32(b, o))
        else:
            self.skipped.append(t)

    def _strips(self, k):
        """NiTriStripsData (20.2.0.7, Bethesda): its triangles (n,3,3)."""
        np, b = self.np, self.b
        o = self.off[k]
        nv, has_v = struct.unpack_from("<H", b, o + 4)[0], b[o + 8]
        p = o + 9
        v = np.frombuffer(b, np.float32, 3 * nv, p).reshape(nv, 3).astype(np.float64) if has_v else np.zeros((0, 3))
        p += 12 * nv if has_v else 0
        vf = struct.unpack_from("<H", b, p)[0]
        p += 2 + 4  # vector flags, material CRC
        if b[p]:
            p += 12 * nv * (3 if vf & 0x1000 else 1)  # normals (tangents, bitangents)
        p += 1 + 16  # center, radius
        if b[p]:
            p += 16 * nv  # colors
        p += 1 + 8 * nv * (vf & 0x3F) + 2 + 4  # UV sets, consistency, additional data
        ns = struct.unpack_from("<H", b, p + 2)[0]
        lens = struct.unpack_from(f"<{ns}H", b, p + 4)
        p += 4 + 2 * ns
        tris = []
        if b[p]:
            p += 1
            for sl in lens:
                idx = struct.unpack_from(f"<{sl}H", b, p)
                p += 2 * sl
                tris += [(idx[j], idx[j + 1], idx[j + 2]) for j in range(sl - 2)]
        tris = np.array([q for q in tris if len(set(q)) == 3 and max(q) < nv], np.int64).reshape(-1, 3)
        return v[tris]

    def _cms(self, k, T, layer):
        """bhkCompressedMeshShapeData: chunks of quantized triangle strips and lists, plus 'big' triangles."""
        np, b = self.np, self.b
        o = self.off[k] + 4 * 5 + 32 + 2  # bit widths, error, AABB, welding/material type
        for _ in range(3):  # materials 32/16/8
            o += 4 + 4 * _u32(b, o)
        n = _u32(b, o)
        mats = [struct.unpack_from("<II", b, o + 4 + 8 * j) for j in range(n)]  # (material, havok filter)
        o += 4 + 8 * n
        o += 4  # named materials
        n = _u32(b, o)
        xforms = [(np.array(self.f(o + 4 + 32 * j, 3)), _quat(np, self.f(o + 4 + 32 * j + 16, 4))) for j in range(n)]
        o += 4 + 32 * n
        n = _u32(b, o)
        big_v = np.array(self.f(o + 4, 4 * n)).reshape(n, 4)[:, :3] if n else np.zeros((0, 3))
        o += 4 + 16 * n
        n = _u32(b, o)
        big_t = [struct.unpack_from("<3HI", b, o + 4 + 12 * j) for j in range(n)]
        o += 4 + 12 * n
        for t1, t2, t3, m in big_t:
            mat, lay = (mats[m][0], mats[m][1] & 0x7F) if m < len(mats) else (0, layer)
            self._emit(big_v[[t1, t2, t3]][None], T, lay or layer, mat)
        n = _u32(b, o)
        o += 4
        for _ in range(n):
            tr = np.array(self.f(o, 3))
            mi, _ref, xi = struct.unpack_from("<IHH", b, o + 16)
            o += 24
            nv = _u32(b, o)
            v = np.frombuffer(b, np.uint16, nv, o + 4).reshape(-1, 3) / 1000.0 + tr
            o += 4 + 2 * nv
            ni = _u32(b, o)
            idx = np.frombuffer(b, np.uint16, ni, o + 4).astype(np.int64)
            o += 4 + 2 * ni
            ns = _u32(b, o)
            strips = struct.unpack_from(f"<{ns}H", b, o + 4)
            o += 4 + 2 * ns
            o += 4 + 2 * _u32(b, o)  # welding
            if xi < len(xforms):
                xt, xr = xforms[xi]
                v = v @ xr.T + xt
            tris, p = [], 0
            for sl in strips:
                for j in range(sl - 2):
                    tris.append((idx[p + j], idx[p + j + 1], idx[p + j + 2]))
                p += sl
            for j in range(p, ni - 2, 3):
                tris.append((idx[j], idx[j + 1], idx[j + 2]))
            tris = np.array([q for q in tris if len(set(q)) == 3 and max(q) < len(v)], np.int64).reshape(-1, 3)
            mat, lay = (mats[mi][0], mats[mi][1] & 0x7F) if mi < len(mats) else (0, layer)
            self._emit(v[tris], T, lay or layer, mat)


def _quat(np, q):
    x, y, z, w = q
    return np.array([[1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w)],
                     [2 * (x * y + z * w), 1 - 2 * (x * x + z * z), 2 * (y * z - x * w)],
                     [2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y)]])


def _ball(np, c, r, n=8):
    a = np.linspace(0, 2 * np.pi, n, endpoint=False)
    pts = [c + r * np.array([0, 0, 1.0]), c - r * np.array([0, 0, 1.0])]
    for el in (-np.pi / 4, 0, np.pi / 4):
        pts += [c + r * np.array([math.cos(el) * math.cos(t), math.cos(el) * math.sin(t), math.sin(el)]) for t in a]
    return np.array(pts)


def _hull(np, pts):
    from scipy.spatial import ConvexHull
    if len(pts) < 4:
        return np.zeros((0, 3, 3))
    try:
        h = ConvexHull(pts)
    except Exception:
        return np.zeros((0, 3, 3))
    return pts[h.simplices]


def ref_matrix(rot, scale=1.0):
    """A placed reference's rotation (radians): clockwise about Z, then Y, then X, i.e. Rx(-rx) Ry(-ry) Rz(-rz) on
    column vectors. (Of the 48 orders and signs, this one puts the most navmesh vertices on the tilted rocks and
    beams in Helgen; heading alone, clockwise beats counter-clockwise 94% to 86%.)"""
    import numpy as np
    rx, ry, rz = rot
    cx, sx, cy, sy, cz, sz = math.cos(rx), math.sin(rx), math.cos(ry), math.sin(ry), math.cos(rz), math.sin(rz)
    Rx = np.array([[1, 0, 0], [0, cx, sx], [0, -sx, cx]])
    Ry = np.array([[cy, 0, -sy], [0, 1, 0], [sy, 0, cy]])
    Rz = np.array([[cz, sz, 0], [-sz, cz, 0], [0, 0, 1]])
    return Rx @ Ry @ Rz * scale


def land_tris(np, cells):
    """LAND heightmaps (VHGT: an offset, then 33x33 signed byte steps, rows south to north) as triangles."""
    out = []
    for c in cells.values():
        d = bytes.fromhex(c["vhgt"])
        off = struct.unpack_from("<f", d, 0)[0]
        steps = np.frombuffer(d, np.int8, 33 * 33, 4).reshape(33, 33).astype(np.float64)
        rows = off + np.cumsum(steps[:, 0])
        h = (rows[:, None] + np.cumsum(np.hstack([np.zeros((33, 1)), steps[:, 1:]]), 1)) * 8
        gx, gy = c["grid"]
        ys, xs = np.mgrid[0:33, 0:33]
        P = np.stack([gx * 4096 + xs * 128.0, gy * 4096 + ys * 128.0, h], -1)
        a, b2, c2, d2 = P[:-1, :-1], P[:-1, 1:], P[1:, :-1], P[1:, 1:]
        out.append(np.stack([a, b2, d2], -2).reshape(-1, 3, 3))
        out.append(np.stack([a, d2, c2], -2).reshape(-1, 3, 3))
    return np.concatenate(out).astype(np.float32)


def load_models(scene, geo=GEO, meshes=None):
    """Every model the scene's refs use, parsed once (cache: geo/parsed/<model>.npz)."""
    import numpy as np
    models, cache, bad = {}, (meshes or geo) / "parsed", set()
    meshes = meshes or geo
    for b in scene["bases"].values():
        m = b["model"].lower().replace("/", "\\")
        if not m or m in models:
            continue
        src = meshes / "meshes" / m.replace("\\", "/")
        dst = cache / (m.replace("\\", "/") + ".npz")
        if dst.exists() and dst.stat().st_mtime >= max(src.stat().st_mtime if src.exists() else 0, os.path.getmtime(__file__)):
            z = np.load(dst)
            models[m] = {k: z[k] for k in z.files}
            continue
        if not src.exists():
            continue
        try:
            nif = Nif(src.read_bytes()).parse()
        except Exception as ex:  # (a model the reader can't take: no geometry from it, said once)
            print(f"model {m}: unparsed ({type(ex).__name__}: {ex})")
            bad.add(m)
            continue
        e3, e1 = np.zeros((0, 3, 3), np.float32), np.zeros(0, np.uint8)
        r = {"vis": np.concatenate([v[0] for v in nif.vis]) if nif.vis else e3,
             "vis_flags": np.concatenate([v[1] for v in nif.vis]) if nif.vis else e1,
             "vis_shape": np.concatenate([np.full(len(v[0]), j, np.int32) for j, v in enumerate(nif.vis)]) if nif.vis else np.zeros(0, np.int32),
             "col": np.concatenate([c[0] for c in nif.col]) if nif.col else e3,
             "col_layer": np.concatenate([c[1] for c in nif.col]) if nif.col else e1,
             "col_mat": np.concatenate([c[2] for c in nif.col]) if nif.col else np.zeros(0, np.uint32),
             "skipped": np.array(sorted(set(nif.skipped)))}
        dst.parent.mkdir(parents=True, exist_ok=True)
        tmp = dst.with_name(f".{os.getpid()}.{dst.name}")
        np.savez(tmp, **r)
        os.replace(tmp, dst)
        models[m] = r
    return models


def build(geo=GEO, out=CATALOG, site=None, meshes=None, events=True):
    import numpy as np
    site = site or SITE
    scene = json.loads((geo / "scene.json").read_text())
    models = load_models(scene, geo, meshes)
    bases = scene["bases"]
    refs, vis, col = [], [[], [], [], []], [[], [], [], [], []]
    no_geo = 0
    for r in scene["refs"]:
        b = bases.get(f"{r['base']:08X}", {"type": "?", "edid": "", "model": "", "name": ""})
        m = b["model"].lower().replace("/", "\\")
        i = len(refs)
        refs.append({"form": f"{r['form']:08X}", "base": f"{r['base']:08X}", "type": b["type"], "kind": r["kind"],
                     "edid": b["edid"], "name": b["name"], "ref_edid": r["edid"], "model": b["model"],
                     "pos": r["pos"], "rot": r["rot"], "scale": r["scale"], "disabled": r["disabled"],
                     "parent": f"{r['parent']:08X}" if r["parent"] else None, "opposite": r["opposite"],
                     "persistent": r["persistent"], "primitive": r.get("primitive"), "far": r.get("far", False),
                     "vis_tris": 0, "col_tris": 0})
        # editor-only meshes (XMarker, map and heading markers) are never drawn in the game
        g = None if m.split("\\")[-1].startswith(("marker", "autoloadmarker")) or m.startswith("markers\\") else models.get(m)
        M, t = ref_matrix(r["rot"], r["scale"]), np.array(r["pos"])
        pr = r.get("primitive")
        # (occlusion primitives: planes, rooms and portals, block nothing: the keep's 35 room boxes walled it all in; nor
        # do other kinds' boxes: an acoustic space's (ASPC: the keep's caves, 10000 x 22000) walled off the pool's stair)
        if pr and pr["type"] == 1 and b["type"] in ("STAT", "ACTI") and b["edid"] not in ("PlaneMarker", "RoomMarker", "PortalMarker"):
            # a placed box (half-extents): invisible walls (CollisionMarker) and trigger volumes (activators)
            hx, hy, hz = pr["bounds"]
            c = np.array([[x, y, z] for x in (-hx, hx) for y in (-hy, hy) for z in (-hz, hz)])
            box = _hull(np, c)
            col[0].append((box.reshape(-1, 3) @ M.T + t).reshape(-1, 3, 3).astype(np.float32))
            col[1].append(np.full(len(box), i, np.int32))
            col[2].append(np.full(len(box), 12 if b["type"] == "ACTI" else 27, np.uint8))
            col[3].append(np.zeros(len(box), np.uint32))
            col[4].append(np.ones(len(box), np.uint8))
            refs[-1]["col_tris"] = len(box)
        if r["kind"] == "ACHR" or g is None or b["type"] in ("NPC_", "LVLN", "SOUN", "TXST"):
            continue
        for dst, tris, extra in ((vis, g["vis"], (g["vis_flags"], g["vis_shape"])), (col, g["col"], (g["col_layer"], g["col_mat"], np.zeros(len(g["col"]), np.uint8)))):
            if len(tris):
                dst[0].append((tris.reshape(-1, 3).astype(np.float64) @ M.T + t).reshape(-1, 3, 3).astype(np.float32))
                dst[1].append(np.full(len(tris), i, np.int32))
                for k, e in enumerate(extra):
                    dst[2 + k].append(e)
        refs[-1]["vis_tris"], refs[-1]["col_tris"] = int(len(g["vis"])), int(len(g["col"])) + refs[-1]["col_tris"]
        no_geo += not (len(g["vis"]) or len(g["col"]))
    land = land_tris(np, scene["land"]) if scene["land"] else np.zeros((0, 3, 3), np.float32)
    nl = len(land)
    for dst, extra in ((vis, (np.zeros(nl, np.uint8), np.zeros(nl, np.int32))),
                       (col, (np.full(nl, 13, np.uint8), np.zeros(nl, np.uint32), np.zeros(nl, np.uint8)))):
        dst[0].append(land)
        dst[1].append(np.full(nl, -1, np.int32))
        for k, e in enumerate(extra):
            dst[2 + k].append(e)
    cat = [np.concatenate(x) for x in vis], [np.concatenate(x) for x in col]
    # the attack's switches, and every ref's enable state at the start, during the attack and after it
    try:
        evs = attack_switches(out, geo) if events else []
    except Exception as e:  # (no fragment scripts in the catalog: every ref keeps its plugin state)
        print("no attack switches:", e)
        evs = []
    events = evs
    for ph in PHASES:
        for r, v in zip(refs, enabled_mask(refs, state(events, ph))):
            r.setdefault("on", {})[ph] = bool(v)
    (out / fname("attack.json", site)).write_text(json.dumps({"phases": PHASES, "events": events}, indent=1))
    np.savez_compressed(out / fname("vis.npz", site), tris=cat[0][0], ref=cat[0][1], flags=cat[0][2], shape=cat[0][3])
    np.savez_compressed(out / fname("col.npz", site), tris=cat[1][0], ref=cat[1][1], layer=cat[1][2], material=cat[1][3],
                        primitive=cat[1][4])
    (out / fname("refs.json", site)).write_text(json.dumps({"refs": refs, "bounds": scene.get("bounds") or BOUNDS, "plugins": scene["plugins"]}, indent=0))
    skipped = sorted({str(s) for g in models.values() for s in g["skipped"]})
    print(f"visual {len(cat[0][0])} tris, collision {len(cat[1][0])} tris (landscape {nl} in each), {len(refs)} refs "
          f"({no_geo} placed with no geometry); skipped block kinds: {', '.join(skipped)}")
    print(out / fname("vis.npz", site), out / fname("col.npz", site), out / fname("refs.json", site))


def load(which="vis", out=CATALOG, site="helgen"):
    """(npz arrays, refs) of a site for the sim: geometry.load('col')['tris']..."""
    import numpy as np
    z = np.load(out / fname(f"{which}.npz", site))
    return {k: z[k] for k in z.files}, json.loads((out / fname("refs.json", site)).read_text())["refs"]


if __name__ == "__main__":
    cmd = sys.argv[1] if len(sys.argv) > 1 else "build"
    if cmd == "extract":
        extract(sys.argv[2], sys.argv[3])
    elif cmd == "triggers":
        triggers()
    elif cmd == "links":
        links(sys.argv[2], sys.argv[3])
    elif cmd == "doors-esm":
        doors_esm(sys.argv[2], sys.argv[3])
    elif cmd == "doors":
        doors(sys.argv[2] if len(sys.argv) > 2 else CATALOG / fname("doors-esm.json"))
    elif cmd == "fetch":
        fetch(*sys.argv[2:3])
    elif cmd == "build":
        build()
    elif cmd == "render":
        render(*sys.argv[2:4])
    elif cmd == "debris":
        debris()
    elif cmd == "probe":
        probe(*map(float, sys.argv[2:]))
    else:
        print(__doc__)
