#!/usr/bin/env python3
"""Export Skyrim's navmeshes, the NAVI navmesh-info map and the load doors into one compact, deterministic
binary file "SKNAV1" for the server's Rust loader (server-rs, navigation for the deterministic sim).

Generated on the operator's machine from their own game files; the output holds Bethesda data and is never
committed.

  navmesh_export.py <Data dir> --out nav.sknav [--plugins Skyrim.esm,Update.esm,...]
                    [--region riverwood | --all] [--load-doors FILE|scan] [--quiet]

  --region riverwood   (default) every exterior navmesh of worldspace 0x3C (Tamriel) within 3 grid cells (Chebyshev)
                       of the cell holding the far side of the Sleeping Giant Inn's load door (door 0x13419, interior
                       cell 0x133C6, destination door 0x13424), plus ALL navmeshes of the interior cells reached by
                       load doors that sit in those exterior cells; the NAVI infos / NVPP paths of exactly those
                       meshes (cross references to meshes that are not exported are dropped and counted on stderr);
                       the load doors whose cell or destination cell is exported (or that stand in the region).
  --all                everything.
  --load-doors         JSON from tools/re/load_doors.py (default ~/.cache/sk-allq/load-doors.json when present);
                       "scan" (or no JSON present) scans the plugins' XTEL references directly.
Later plugins' records override earlier ones by FormID (a deleted NAVM drops the mesh). The output is
deterministic (sorted, no timestamps): two exports of the same plugins are byte-identical. Prints the sha1 on stdout.

======================================================================================================
NVNM (the navmesh subrecord of NAVM), VERIFIED: parsed with this layout, the subrecord is consumed EXACTLY to
its last byte for all 15966 navmeshes of Skyrim.esm (version 12 in all of them). Little-endian.
  u32 version (12)          u32 magic (always 0xA5E9A03C, the engine's class id of "PathingCell")
  u32 parent worldspace     if worldspace == 0: u32 parent cell (interior)   else: i16 grid y, i16 grid x
  u32 nverts   f32x3 each
  u32 ntris    16 bytes each: u16 v0 v1 v2; i16 edge0 edge1 edge2; u16 flags; u16 cover flags.
               edgeK (the neighbour across v[K]-v[K+1]) is a triangle index, -1 none, or (when flags bit K is set)
               an index into the edge-link table (the neighbour is in another navmesh).
  u32 nlinks   10 bytes each: u32 type, u32 navmesh formid, u16 triangle (in that navmesh)       <- stride is 10, NOT
               11: there is no edge byte (the Rust parser's guess "10 or 11" is settled at 10). Which local edge owns
               a link is known from the owning triangle (flags bit K, edgeK == link index); each link is owned by
               exactly one triangle edge.
  u32 ndoors   10 bytes each: u16 triangle, u32 crc (always 0xE48B73F3 = the class id of "PathingDoor"),
               u32 door REFR formid (a load door standing on the navmesh); the triangle has flags bit 0x400 set.
  u32 ncover   u16 each (a triangle list; semantic not confirmed, kept raw)
  -- there is NO cover map and NO waypoint section in version 12 (the layout in the task brief was FO4-ish) --
  grid: u32 divisor, f32 maxXdist, f32 maxYdist, f32 min xyz, f32 max xyz (8 f32),
        then divisor*divisor cells, each u32 count + count x u16 triangle index (no padding in the plugin).
Observed link types (histogram printed by the exporter): 0 = link to a navmesh of ANOTHER cell, 1 and 2 = link to a
navmesh of the SAME cell (always in pairs, one side 1 the other 2); meaning of 1 vs 2 not confirmed.
Triangle flag bits are histogrammed by the exporter; bit0/1/2 = "edge K is an edge link" (confirmed in the engine,
FUN_141129a00 / FUN_1411295f0), 0x400 = door triangle (matches the door table); the rest are NOT confirmed here.

======================================================================================================
NAVI (one record, group NAVI), VERIFIED the same way (every NVMI entry consumed exactly), and against the engine's
loader FUN_14046fc70 (NavMeshInfoMap::Load; vtable 0x141692cc0 slot 6):
  NVER u32 version (12; the engine sets a "legacy" flag if < 5)
  NVMI (repeated; one per navmesh, FUN_141133f20 reads it into a BSNavmeshInfo, 0x48 bytes):
      u32  navmesh formid                         -> info+0x00   (stream slot 0x60: form id, remapped)
      u32  flags                                  -> info+0x42 (byte).  Seen: 0, 0x20 (has an island; 1:1 with the
                                                     island byte below), 0x40 (10 infos).  Other bits unknown.
      f32  x, y, z                                -> info+0x04/08/0C  centre of the navmesh (distance for the A*)
      f32  cost discount                          -> info+0x24.  FUN_141113270: edge cost is multiplied by
                                                     max(1.0 - value, 0.1).  Mostly 0.0.
      u32  n_a, n_a x u32 navmesh formid          list A: info+0x18[0 .. n_a)    A* cost factor 3.0
      u32  n_b, n_b x u32 navmesh formid          list B: info+0x18[n_a ..)      A* cost factor 1.0
           (together they are the neighbouring navmesh infos reachable on foot; count n_a+n_b = info+0x22,
            n_a = info+0x40; cost of an edge = |centre - neighbour centre| * discount * (3.0 | 1.0) + g)
      u32  n_doors, then n_doors x { u32 class id 0xE48B73F3 ("PathingDoor"), u32 door REFR formid }
           the BSPathingDoor list (info+0x10, count info+0x20): load doors standing in this navmesh
           (FUN_14048cfb0 reads the ref id; FUN_14048d390 / FUN_14048d500 resolve its position and the position of the
            ref it teleports to (XTEL destination) into BSPathingLocations (position + navmesh info)).
      u8   has_island (0/1)
      [island, FUN_141135b10]: f32 min xyz, f32 max xyz (bounding box, min first: verified on data),
            u32 ntris, ntris x (u16 v0 v1 v2), u32 nverts, nverts x f32x3     (a simplified outline of the
            navmesh used by the high level search; info+0x30)
      [space, FUN_141104620 / PathingCell, FUN_14048c110]: u32 class id 0xA5E9A03C ("PathingCell"; 0 would be none),
            u32 worldspace (0 = interior); if 0: u32 cell formid, else i16 grid y, i16 grid x     (info+0x38)
  NVPP (FUN_14113a520, the BSPrecomputedNavmeshInfoPathMap):
      u32 n_paths, n_paths x { u32 m, m x u32 navmesh formid }          (precomputed paths between infos)
      u32 n_map,   n_map  x { u32 navmesh formid, u32 path index }      (observed: the key is the LAST navmesh of the
                                                                          path with that index; 10 of 100 paths are keyed)
  NVSI (FUN_14046fc70 loop; absent in Skyrim.esm): array of u32 navmesh formids kept in a set (info map +0xA8..);
      FUN_140470310 treats infos in that set (or without links, or with no resolvable space) as standalone: they are
      not added to the spatial index.  The exporter keeps the list as is.
  Overrides: NVMI replaces the info with the same form; NVPP replaces the whole map (the engine clears first);
  NVSI adds to the set.

======================================================================================================
OUTPUT FORMAT "SKNAV1" (little-endian). Sections are in this order; every section start is 4-byte aligned.
  header (24 bytes): b"SKNAV1\\0\\0", u32 n_mesh, u32 n_info, u32 n_door, u32 reserved = 0
  n_mesh meshes, ascending navmesh formid; each:
      u32 form, u32 world (0 = interior), u32 cell (interior cell formid, else 0), i16 gx, i16 gy (exterior grid; 0 for
      interiors), u32 nv, u32 nt, u32 nl, u32 nd, u32 nc, u32 ncm (=0, no cover map in v12), u32 nw (=0, no waypoints)
      (44 bytes)
      verts:  nv x f32x3
      tris:   nt x 16 bytes exactly as in the plugin (u16 v0 v1 v2, i16 edge0 edge1 edge2, u16 flags, u16 cover flags)
      links:  nl x 12 bytes: u32 type, u32 navmesh formid, u16 triangle (in that navmesh), u8 edge, u8 pad (0)
              edge = the LOCAL edge index 0..2 whose edge slot holds this link (derived from the owning triangle,
              0xFF if no triangle owns it)
      doors:  nd x 12 bytes: u16 triangle, u16 pad (0), u32 crc, u32 door ref formid
      cover:  nc x u16, padded with zero bytes to a multiple of 4
      cover map (ncm x (u16,u16)) and waypoints (nw entries): none (counts are 0)
      grid:   u32 divisor, 8 x f32 (maxXdist, maxYdist, min xyz, max xyz, as in the plugin),
              then divisor*divisor cells, each: u32 count, count x u16 triangle index, padded to a multiple of 4 bytes
  n_info infos (the NVMI entries of the exported meshes), ascending navmesh formid; each:
      u32 form, u32 flags, f32 x, f32 y, f32 z, f32 cost discount, u32 world, u32 cell, i16 gx, i16 gy,
      u32 n_a, u32 n_b, u32 n_door, u32 has_island, u32 island_nt, u32 island_nv          (60 bytes)
      n_a x u32 navmesh form (cost factor 3.0), n_b x u32 navmesh form (cost factor 1.0), n_door x u32 door ref
      if has_island: f32 min xyz, f32 max xyz, island_nt x (u16 v0 v1 v2) padded with zeros to a multiple of 4 bytes,
                     island_nv x f32x3
  n_door load doors, ascending ref; each 48 bytes:
      u32 ref, u32 dest_ref, u32 cell, u32 dest_cell, f32x3 pos, f32x3 dest_pos, f32 dest_rot_z, u32 flags
      (cell: the cell the door stands in; an exterior door lists its worldspace's persistent cell, e.g. 0xD74 for
       Tamriel; dest_cell is looked up from the destination door in the same table, 0 if unknown; flags = the
       REFR record flags as load_doors.py reports them)
  trailer:
      u32 n_standalone, n_standalone x u32 navmesh form                       (NVSI)
      u32 n_paths, n_paths x { u32 m, m x u32 navmesh form }                  (NVPP paths; a region export keeps only
                                                                                paths whose navmeshes are all exported)
      u32 n_pathmap, n_pathmap x { u32 navmesh form, u32 path index }         (indexes renumbered after filtering)
"""
import argparse
import hashlib
import json
import math
import struct
import sys
import zlib
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from quest_catalog import Plugin  # noqa: E402

MAGIC = b"SKNAV1\0\0"
NVNM_VERSION = 12
PATHING_CELL_ID = 0xA5E9A03C
PATHING_DOOR_ID = 0xE48B73F3
TAMRIEL = 0x3C
INN_DOOR = 0x13419
CELL_SIZE = 4096.0
DEFAULT_LOAD_DOORS = Path.home() / ".cache" / "sk-allq" / "load-doors.json"
DEFAULT_PLUGINS = "Skyrim.esm,Update.esm,Dawnguard.esm,HearthFires.esm,Dragonborn.esm"


class NavError(ValueError):
    pass


def _pad4(n):
    return (-n) & 3


def subrecords(data):
    """(type, bytes) pairs of a record's data (XXXX large-size escape handled)."""
    p, big = 0, None
    n = len(data)
    while p + 6 <= n:
        st, sl = data[p:p + 4], struct.unpack_from("<H", data, p + 4)[0]
        if st == b"XXXX":
            big = struct.unpack_from("<I", data, p + 6)[0]
            p += 6 + sl
            continue
        if big is not None:
            sl, big = big, None
        yield st, data[p + 6:p + 6 + sl]
        p += 6 + sl


# ---------------------------------------------------------------------------------------------- NVNM

def parse_nvnm(d, rid=lambda f: f):
    """One NVNM subrecord -> mesh dict. Strict: raises NavError unless every byte is consumed.
    `rid` maps a plugin-local form id to its runtime id."""
    n = len(d)
    S = struct.unpack_from

    def need(o, k):
        if k < 0 or o + k > n:
            raise NavError(f"truncated NVNM at {o}+{k} of {n}")

    need(0, 16)
    version, magic, world = S("<III", d, 0)
    if version != NVNM_VERSION:
        raise NavError(f"NVNM version {version}, expected {NVNM_VERSION}")
    m = {"magic": magic}
    if world:
        gy, gx = S("<hh", d, 12)
        m.update(world=rid(world), cell=0, gx=gx, gy=gy)
    else:
        m.update(world=0, cell=rid(S("<I", d, 12)[0]), gx=0, gy=0)
    o = 16
    need(o, 4)
    nv = S("<I", d, o)[0]
    o += 4
    need(o, 12 * nv)
    m["nv"], m["verts"] = nv, bytes(d[o:o + 12 * nv])
    o += 12 * nv
    need(o, 4)
    nt = S("<I", d, o)[0]
    o += 4
    need(o, 16 * nt)
    m["nt"], m["tris"] = nt, bytes(d[o:o + 16 * nt])
    o += 16 * nt
    need(o, 4)
    nl = S("<I", d, o)[0]
    o += 4
    need(o, 10 * nl)
    m["links"] = [(t, rid(f), tri) for t, f, tri in (S("<IIH", d, o + 10 * i) for i in range(nl))]
    o += 10 * nl
    need(o, 4)
    nd = S("<I", d, o)[0]
    o += 4
    need(o, 10 * nd)
    m["doors"] = [(tri, crc, rid(ref)) for tri, crc, ref in (S("<HII", d, o + 10 * i) for i in range(nd))]
    o += 10 * nd
    need(o, 4)
    nc = S("<I", d, o)[0]
    o += 4
    need(o, 2 * nc)
    m["nc"], m["cover"] = nc, bytes(d[o:o + 2 * nc])
    o += 2 * nc
    need(o, 36)
    div = S("<I", d, o)[0]
    m["div"], m["grid_hdr"] = div, bytes(d[o + 4:o + 36])
    o += 36
    cells = []
    for _ in range(div * div):
        need(o, 4)
        k = S("<I", d, o)[0]
        o += 4
        need(o, 2 * k)
        cells.append(bytes(d[o:o + 2 * k]))
        o += 2 * k
    m["cells"] = cells
    if o != n:
        raise NavError(f"NVNM not consumed exactly: {o} of {n}")
    for tri in range(nt):
        if any(v >= nv for v in S("<3H", m["tris"], 16 * tri)):
            raise NavError("triangle vertex out of range")
    return m


def link_edges(m):
    """For each link, the local edge index 0..2 (from the owning triangle), 0xFF if none."""
    nl = len(m["links"])
    out = [0xFF] * nl
    if nl:
        mv = memoryview(m["tris"]).cast("H")
        for i in range(m["nt"]):
            f = mv[8 * i + 6]
            if f & 7:
                for k in range(3):
                    if f >> k & 1:
                        e = mv[8 * i + 3 + k]
                        if e < nl:
                            out[e] = k
    return out


# ---------------------------------------------------------------------------------------------- NAVI

def parse_nvmi(x, rid=lambda f: f):
    """One NVMI entry -> info dict. Strict (consumed exactly)."""
    n = len(x)
    S = struct.unpack_from

    def need(o, k):
        if k < 0 or o + k > n:
            raise NavError(f"truncated NVMI at {o}+{k} of {n}")

    need(0, 24)
    form, flags, px, py, pz, disc = S("<IIffff", x, 0)
    i = {"form": rid(form), "flags": flags, "pos": (px, py, pz), "disc": disc}
    o = 24
    lists = []
    for _ in (0, 1):
        need(o, 4)
        k = S("<I", x, o)[0]
        o += 4
        need(o, 4 * k)
        lists.append([rid(f) for f in S("<%dI" % k, x, o)])
        o += 4 * k
    i["a"], i["b"] = lists
    need(o, 4)
    nd = S("<I", x, o)[0]
    o += 4
    need(o, 8 * nd)
    doors = []
    for k in range(nd):
        cid, ref = S("<II", x, o + 8 * k)
        if cid != PATHING_DOOR_ID:
            raise NavError(f"unknown door class id {cid:#x}")
        doors.append(rid(ref))
    o += 8 * nd
    i["doors"] = doors
    need(o, 1)
    has = x[o]
    o += 1
    i["island"] = None
    if has:
        need(o, 28)
        bb = S("<6f", x, o)
        o += 24
        nt = S("<I", x, o)[0]
        o += 4
        need(o, 6 * nt)
        tris = bytes(x[o:o + 6 * nt])
        o += 6 * nt
        need(o, 4)
        nv = S("<I", x, o)[0]
        o += 4
        need(o, 12 * nv)
        verts = bytes(x[o:o + 12 * nv])
        o += 12 * nv
        i["island"] = {"bb": bb, "nt": nt, "tris": tris, "nv": nv, "verts": verts}
    need(o, 8)
    sid, world = S("<II", x, o)
    o += 8
    if sid != PATHING_CELL_ID:
        raise NavError(f"unknown space class id {sid:#x}")
    need(o, 4)
    if world:
        gy, gx = S("<hh", x, o)
        i.update(world=rid(world), cell=0, gx=gx, gy=gy)
    else:
        i.update(world=0, cell=rid(S("<I", x, o)[0]), gx=0, gy=0)
    o += 4
    if o != n:
        raise NavError(f"NVMI not consumed exactly: {o} of {n}")
    return i


def parse_nvpp(x, rid=lambda f: f):
    n = len(x)
    S = struct.unpack_from
    if n < 4:
        raise NavError("short NVPP")
    cnt = S("<I", x, 0)[0]
    o = 4
    paths = []
    for _ in range(cnt):
        if o + 4 > n:
            raise NavError("truncated NVPP")
        k = S("<I", x, o)[0]
        o += 4
        if o + 4 * k > n:
            raise NavError("truncated NVPP")
        paths.append([rid(f) for f in S("<%dI" % k, x, o)])
        o += 4 * k
    if o + 4 > n:
        raise NavError("truncated NVPP")
    k = S("<I", x, o)[0]
    o += 4
    if o + 8 * k != n:
        raise NavError(f"NVPP not consumed exactly: {o + 8 * k} of {n}")
    pmap = [(rid(S("<I", x, o + 8 * j)[0]), S("<I", x, o + 8 * j + 4)[0]) for j in range(k)]
    return paths, pmap


def parse_navi(data, rid=lambda f: f):
    """NAVI record data -> {'ver', 'infos': {form: info}, 'nvsi': [forms], 'paths', 'pmap'}"""
    out = {"ver": None, "infos": {}, "nvsi": [], "paths": None, "pmap": None}
    for st, x in subrecords(data):
        if st == b"NVER":
            out["ver"] = struct.unpack_from("<I", x, 0)[0]
        elif st == b"NVMI":
            info = parse_nvmi(x, rid)
            out["infos"][info["form"]] = info
        elif st == b"NVPP":
            out["paths"], out["pmap"] = parse_nvpp(x, rid)
        elif st == b"NVSI":
            if len(x) % 4:
                raise NavError("NVSI size")
            out["nvsi"] = [rid(f) for f in struct.unpack("<%dI" % (len(x) // 4), x)]
    return out


# ---------------------------------------------------------------------------------------------- ESM walk

def read_plugin(pl, meshes, navi, cells):
    """Collect NAVM meshes (override by form), the merged NAVI and the CELLs (interior flag, worldspace)."""
    b = pl.buf
    rid = pl.runtime_id
    u32 = struct.Struct("<I").unpack_from

    def walk(off, end, world):
        while off < end:
            typ, size = b[off:off + 4], u32(b, off + 4)[0]
            if typ == b"GRUP":
                label, gtype = u32(b, off + 8)[0], struct.unpack_from("<i", b, off + 12)[0]
                walk(off + 24, off + size, rid(label) if gtype == 1 else world)
                off += size
                continue
            if typ not in (b"NAVM", b"NAVI", b"CELL"):
                off += 24 + size
                continue
            flags, fid = u32(b, off + 8)[0], u32(b, off + 12)[0]
            data = b[off + 24:off + 24 + size]
            off += 24 + size
            form = rid(fid)
            if flags & 0x20:  # deleted
                if typ == b"NAVM":
                    meshes.pop(form, None)
                continue
            if flags & 0x40000:
                data = zlib.decompress(data[4:])
            if typ == b"NAVM":
                for st, d in subrecords(data):
                    if st == b"NVNM":
                        try:
                            m = parse_nvnm(d, rid)
                        except NavError as e:
                            raise NavError(f"{pl.name} NAVM {form:08X}: {e}")
                        m["form"] = form
                        meshes[form] = m
            elif typ == b"CELL":
                interior = 0
                for st, d in subrecords(data):
                    if st == b"DATA" and len(d) >= 1:
                        interior = d[0] & 1
                cells[form] = (interior, world)
            else:
                try:
                    r = parse_navi(data, rid)
                except NavError as e:
                    raise NavError(f"{pl.name} NAVI: {e}")
                navi["ver"] = r["ver"] if r["ver"] is not None else navi["ver"]
                navi["infos"].update(r["infos"])
                if r["paths"] is not None:
                    navi["paths"], navi["pmap"] = r["paths"], r["pmap"]
                navi["nvsi"] = sorted(set(navi["nvsi"]) | set(r["nvsi"]))

    walk(pl.records_off, len(b), 0)


def load_game(data_dir, plugin_names):
    order = [n for n in plugin_names if (Path(data_dir) / n).exists()]
    if not order:
        raise SystemExit(f"none of the plugins {plugin_names} exist in {data_dir}")
    meshes, cells = {}, {}
    navi = {"ver": None, "infos": {}, "nvsi": [], "paths": [], "pmap": []}
    for i, name in enumerate(order):
        read_plugin(Plugin(Path(data_dir) / name, i, order), meshes, navi, cells)
    return order, meshes, navi, cells


# ---------------------------------------------------------------------------------------------- load doors

def load_doors_json(path):
    raw = json.loads(Path(path).read_text())["doors"]
    return {int(k, 16): v for k, v in raw.items()}


def scan_load_doors(data_dir, order):
    from load_doors import scan  # tools/re/load_doors.py
    out = {}
    for i, name in enumerate(order):
        scan(Plugin(Path(data_dir) / name, i, order), out)
    return {int(k, 16): v for k, v in out.items()}


def door_rows(doors):
    """Doors dict {ref: json entry} -> rows ready to pack."""
    rows = {}
    for ref, d in doors.items():
        dest = int(d.get("dest", "0"), 16)
        dd = doors.get(dest)
        rows[ref] = (ref, dest, int(d.get("cell", "0"), 16), int(dd["cell"], 16) if dd and "cell" in dd else 0,
                     tuple(d.get("pos", (0.0, 0.0, 0.0))), tuple(d.get("dest_pos", (0.0, 0.0, 0.0))),
                     (d.get("dest_rot") or (0.0, 0.0, 0.0))[2], d.get("flags", 0) & 0xFFFFFFFF)
    return rows


# ---------------------------------------------------------------------------------------------- selection

def grid_of(x, y):
    return int(math.floor(x / CELL_SIZE)), int(math.floor(y / CELL_SIZE))


def select_riverwood(meshes, rows, cells, radius=3):
    """-> (set of mesh forms, set of door refs to export, centre grid cell)"""
    center = (5, -11)  # the inn's exterior door (0x13424) at x=23259.8 y=-44476.2
    inn = rows.get(INN_DOOR)
    if inn and inn[1] in rows:
        center = grid_of(rows[inn[1]][4][0], rows[inn[1]][4][1])

    def in_region(gx, gy):
        return max(abs(gx - center[0]), abs(gy - center[1])) <= radius

    keep = {f for f, m in meshes.items() if m["world"] == TAMRIEL and in_region(m["gx"], m["gy"])}
    exterior_doors, interiors = set(), set()
    for ref, r in rows.items():
        c = cells.get(r[2])
        if c is None or c[0] or c[1] != TAMRIEL:
            continue  # not an exterior Tamriel door
        if in_region(*grid_of(r[4][0], r[4][1])):
            exterior_doors.add(ref)
            dc = cells.get(r[3])
            if dc and dc[0]:
                interiors.add(r[3])
    keep |= {f for f, m in meshes.items() if m["world"] == 0 and m["cell"] in interiors}
    door_refs = set(exterior_doors)
    for ref, r in rows.items():
        if r[2] in interiors or r[3] in interiors:
            door_refs.add(ref)
    return keep, door_refs, center


# ---------------------------------------------------------------------------------------------- writer

def build(meshes, infos, rows, nvsi, paths, pmap, worlds=()):
    """Serialise (all arguments already filtered). Returns bytes."""
    P = struct.pack
    out = [MAGIC, P("<IIII", len(meshes), len(infos), len(rows), 0)]
    for form in sorted(meshes):
        m = meshes[form]
        out.append(P("<IIIhhIIIIIII", form, m["world"], m["cell"], m["gx"], m["gy"], m["nv"], m["nt"], len(m["links"]),
                     len(m["doors"]), m["nc"], 0, 0))
        out.append(m["verts"])
        out.append(m["tris"])
        edges = m.get("edges") or link_edges(m)
        for (t, nm, tri), e in zip(m["links"], edges):
            out.append(P("<IIHBB", t, nm, tri, e, 0))
        for tri, crc, ref in m["doors"]:
            out.append(P("<HHII", tri, 0, crc, ref))
        out.append(m["cover"] + b"\0" * _pad4(len(m["cover"])))
        out.append(P("<I", m["div"]) + m["grid_hdr"])
        for c in m["cells"]:
            out.append(P("<I", len(c) // 2) + c + b"\0" * _pad4(len(c)))
    for form in sorted(infos):
        i = infos[form]
        isl = i["island"]
        out.append(P("<IIffffIIhhIIIIII", form, i["flags"], *i["pos"], i["disc"], i["world"], i["cell"], i["gx"], i["gy"],
                     len(i["a"]), len(i["b"]), len(i["doors"]), 1 if isl else 0, isl["nt"] if isl else 0,
                     isl["nv"] if isl else 0))
        for lst in (i["a"], i["b"], i["doors"]):
            out.append(P("<%dI" % len(lst), *lst))
        if isl:
            out.append(P("<6f", *isl["bb"]))
            out.append(isl["tris"] + b"\0" * _pad4(len(isl["tris"])))
            out.append(isl["verts"])
    for ref in sorted(rows):
        r = rows[ref]
        out.append(P("<IIII3f3ffI", r[0], r[1], r[2], r[3], *r[4], *r[5], r[6], r[7]))
    out.append(P("<I%dI" % len(nvsi), len(nvsi), *nvsi))
    out.append(P("<I", len(paths)))
    for p in paths:
        out.append(P("<I%dI" % len(p), len(p), *p))
    out.append(P("<I", len(pmap)))
    for k, v in pmap:
        out.append(P("<II", k, v))
    # appended after SKNAV1's trailer (older readers stop before it): u32 n, n x { u32 worldspace, u32 its persistent cell }. Exterior
    # load doors list their worldspace's persistent cell (Tamriel 0x3C: 0xD74; WhiterunWorld 0x1A26F: 0x1A270) as the cell they stand in.
    out.append(P("<I", len(worlds)))
    for w, c in worlds:
        out.append(P("<II", w, c))
    return b"".join(out)


def read_sknav(b):
    """Inverse of build(), used by the tests and as the reference for the Rust loader."""
    S = struct.unpack_from
    if b[:8] != MAGIC:
        raise NavError("not SKNAV1")
    nm, ni, nd, _ = S("<IIII", b, 8)
    o = 24
    meshes, infos, doors = [], [], []
    for _ in range(nm):
        (form, world, cell, gx, gy, nv, nt, nl, ndt, nc, ncm, nw) = S("<IIIhhIIIIIII", b, o)
        o += 44
        m = {"form": form, "world": world, "cell": cell, "gx": gx, "gy": gy, "ncm": ncm, "nw": nw}
        m["verts"] = [S("<3f", b, o + 12 * k) for k in range(nv)]
        o += 12 * nv
        m["tris"] = [S("<3H3hHH", b, o + 16 * k) for k in range(nt)]
        o += 16 * nt
        m["links"] = [S("<IIHBB", b, o + 12 * k) for k in range(nl)]
        o += 12 * nl
        m["doors"] = [S("<HHII", b, o + 12 * k) for k in range(ndt)]
        o += 12 * ndt
        m["cover"] = list(S("<%dH" % nc, b, o))
        o += 2 * nc + _pad4(2 * nc)
        div = S("<I", b, o)[0]
        m["div"], m["grid_hdr"] = div, S("<8f", b, o + 4)
        o += 36
        m["cells"] = []
        for _c in range(div * div):
            k = S("<I", b, o)[0]
            m["cells"].append(list(S("<%dH" % k, b, o + 4)))
            o += 4 + 2 * k + _pad4(2 * k)
        meshes.append(m)
    for _ in range(ni):
        t = S("<IIffffIIhhIIIIII", b, o)
        o += 60
        i = dict(zip(("form", "flags", "x", "y", "z", "disc", "world", "cell", "gx", "gy", "n_a", "n_b", "n_door",
                      "has_island", "island_nt", "island_nv"), t))
        for key, cnt in (("a", i["n_a"]), ("b", i["n_b"]), ("doors", i["n_door"])):
            i[key] = list(S("<%dI" % cnt, b, o))
            o += 4 * cnt
        if i["has_island"]:
            i["bb"] = S("<6f", b, o)
            o += 24
            nt = i["island_nt"]
            i["itris"] = [S("<3H", b, o + 6 * k) for k in range(nt)]
            o += 6 * nt + _pad4(6 * nt)
            i["iverts"] = [S("<3f", b, o + 12 * k) for k in range(i["island_nv"])]
            o += 12 * i["island_nv"]
        infos.append(i)
    for _ in range(nd):
        doors.append(S("<IIII3f3ffI", b, o))
        o += 48
    k = S("<I", b, o)[0]
    nvsi = list(S("<%dI" % k, b, o + 4))
    o += 4 + 4 * k
    k = S("<I", b, o)[0]
    o += 4
    paths = []
    for _ in range(k):
        m_ = S("<I", b, o)[0]
        paths.append(list(S("<%dI" % m_, b, o + 4)))
        o += 4 + 4 * m_
    k = S("<I", b, o)[0]
    o += 4
    pmap = [S("<II", b, o + 8 * j) for j in range(k)]
    o += 8 * k
    worlds = []
    if o < len(b):  # the trailer added after the original format
        k = S("<I", b, o)[0]
        worlds = [S("<II", b, o + 4 + 8 * j) for j in range(k)]
        o += 4 + 8 * k
    if o != len(b):
        raise NavError(f"SKNAV1 not consumed exactly: {o} of {len(b)}")
    return {"meshes": meshes, "infos": infos, "doors": doors, "nvsi": nvsi, "paths": paths, "pmap": pmap, "worlds": worlds}


# ---------------------------------------------------------------------------------------------- main

def filter_navi(navi, keep, door_refs):
    """Infos / paths / NVSI restricted to the exported meshes; counts the dropped cross references."""
    drops = Counter()
    infos = {}
    for form, i in navi["infos"].items():
        if form not in keep:
            drops["infos of other meshes"] += 1
            continue
        j = dict(i)
        for key in ("a", "b"):
            j[key] = [f for f in i[key] if f in keep]
            drops[f"neighbour list {key.upper()} links"] += len(i[key]) - len(j[key])
        j["doors"] = [r for r in i["doors"] if r in door_refs]
        drops["info doors"] += len(i["doors"]) - len(j["doors"])
        infos[form] = j
    nvsi = [f for f in navi["nvsi"] if f in keep]
    drops["NVSI forms"] += len(navi["nvsi"]) - len(nvsi)
    paths, remap = [], {}
    for idx, p in enumerate(navi["paths"]):
        if all(f in keep for f in p):
            remap[idx] = len(paths)
            paths.append(p)
        else:
            drops["precomputed paths"] += 1
    pmap = []
    for k, v in navi["pmap"]:
        if v in remap and k in keep:
            pmap.append((k, remap[v]))
        else:
            drops["path map entries"] += 1
    return infos, nvsi, paths, pmap, drops


def summarize(meshes, infos, rows, blob, drops, log):
    ntri = sum(m["nt"] for m in meshes.values())
    types, flagvals, ncover = Counter(), Counter(), 0
    outside = 0
    for m in meshes.values():
        for t, nm, _ in m["links"]:
            types[t] += 1
            if nm not in meshes:
                outside += 1
        mv = memoryview(m["tris"]).cast("H")
        flagvals.update(mv[6::8])
        ncover += m["nc"]
    bits = Counter()
    for v, c in flagvals.items():
        for bit in range(16):
            if v >> bit & 1:
                bits[bit] += c
    log(f"meshes {len(meshes)}  tris {ntri}  verts {sum(m['nv'] for m in meshes.values())}  "
        f"links {sum(types.values())} (by type {dict(sorted(types.items()))}, {outside} point outside the export)")
    log(f"door tris {sum(len(m['doors']) for m in meshes.values())}  cover list entries {ncover}")
    log("triangle flag bits (tris with the bit set): " + ", ".join(f"{1 << b:#06x}:{bits[b]}" for b in sorted(bits)))
    log(f"infos {len(infos)}  doors {len(rows)}  size {len(blob)} bytes  sha1 {hashlib.sha1(blob).hexdigest()}")
    for k, v in sorted(drops.items()):
        if v:
            log(f"dropped {v} {k}")


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("data", help="the game's Data directory")
    ap.add_argument("--out", required=True)
    ap.add_argument("--plugins", default=DEFAULT_PLUGINS)
    g = ap.add_mutually_exclusive_group()
    g.add_argument("--region", default="riverwood", choices=["riverwood"])
    g.add_argument("--all", action="store_true")
    ap.add_argument("--load-doors", default=None, help="load-doors.json, or 'scan'")
    ap.add_argument("--quiet", action="store_true")
    a = ap.parse_args(argv)
    log = (lambda s: None) if a.quiet else (lambda s: print(s, file=sys.stderr))

    order, meshes, navi, cells = load_game(a.data, a.plugins.split(","))
    log(f"plugins {order}: {len(meshes)} navmeshes, {len(navi['infos'])} infos, {len(cells)} cells")

    src = a.load_doors
    if src is None:
        src = str(DEFAULT_LOAD_DOORS) if DEFAULT_LOAD_DOORS.exists() else "scan"
    doors = scan_load_doors(a.data, order) if src == "scan" else load_doors_json(src)
    log(f"{len(doors)} load doors from {src}")
    rows = door_rows(doors)

    if a.all:
        keep, door_refs = set(meshes), set(rows)
    else:
        keep, door_refs, center = select_riverwood(meshes, rows, cells)
        log(f"region riverwood: exterior grid centre {center}, {len(keep)} navmeshes")
    sel = {f: meshes[f] for f in keep}
    for m in sel.values():
        m["edges"] = link_edges(m)
    sel_rows = {r: rows[r] for r in door_refs}
    infos, nvsi, paths, pmap, drops = filter_navi(navi, set(sel), door_refs)
    missing = [f for f in sel if f not in infos]
    if missing:
        log(f"note: {len(missing)} exported meshes have no NAVI info")
    worlds = []
    for form, (interior, world) in cells.items():
        if not interior and world and world not in [w for w, _ in worlds]:
            worlds.append((world, form))  # the first exterior CELL of a worldspace's group is its persistent cell
    blob = build(sel, infos, sel_rows, nvsi, paths, pmap, sorted(worlds))
    Path(a.out).write_bytes(blob)
    summarize(sel, infos, sel_rows, blob, drops, log)
    log(f"-> {a.out}")
    print(hashlib.sha1(blob).hexdigest())


if __name__ == "__main__":
    main()
