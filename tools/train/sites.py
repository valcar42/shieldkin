#!/usr/bin/env python3
"""sites.py: the geometry a checkpoint (checkpoints.py) is played in, built on demand for any place in the game.

    python3 tools/train/sites.py plan [--ids cp-..,cp-..] [--limit N]       the sites the checkpoints need (counts)
    python3 tools/train/sites.py spec [--ids ...]                            write catalog/cp/<id>.json (what a worker loads)
    python3 tools/train/sites.py build SITE... --data DIR --root DIR         on the game PC: extract + build site files
    python3 tools/train/sites.py remote [--ids ..] [--limit N] [--sync DIR..]  from the Mac: build what's missing on the PC
                                                                           over ssh, copy the files back to this catalog

A site is a set of cells the sim loads as one world (tools/nav/geometry.py SITES): an interior cell (`i-<cell>`), or the
block of exterior cells (2 x 2 aligned) covering a checkpoint's route plus margin (`x-<world>-<gx0>_<gy0>_<gx1>_<gy1>`).
Its files are the catalog's `<site>-{col.npz, refs.json, attack.json, doors.json}` (vis.npz too, unused by the sim).
Meshes come from the game's archives on the PC into one shared pool (geo-pool): a model is extracted and parsed once.
State: refs follow the plugins (initially-disabled refs off, enable parents); doors shut, locks as the plugin has them
(a lock is a door that never opens); no quest-stage scripting (the target ref itself is switched on).

The checkpoint's scenario (scenarios.py loads catalog/cp/<id>.json on first use): site, start, goal, success, the
route, and the volume to simulate (the route's box plus margin, the floors it spans).
"""
import argparse
import json
import math
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "nav"))
sys.path.insert(0, os.path.join(HERE, "..", "re"))

ALLQ = os.path.expanduser(os.environ.get("SK_ALLQ", "~/.cache/sk-allq"))
CAT = os.environ.get("SK_CATALOG", "/tmp/claude-501/catalog")
PC = "nobody@localhost"
PC_DATA = "~/.steam/debian-installation/steamapps/common/SkyrimVR/Data"
PC_ROOT = "/nowhere/sk-allq"
PC_PY = "/nowhere/ai/VoxCPM/.venv/bin/python"
MARGIN = 900.0     # the simulated volume round the route
CELL = 4096.0


def box_of(cp):
    """(x0, y0, x1, y1, z0, z1): the volume simulated for a checkpoint."""
    pts = cp["route"] + [cp["start"], cp["goal"]] + cp.get("extent", [])  # (extent: corners a wider volume needs, stall_cp.py --pad)
    xs, ys, zs = [p[0] for p in pts], [p[1] for p in pts], [p[2] for p in pts]
    return (min(xs) - MARGIN, min(ys) - MARGIN, max(xs) + MARGIN, max(ys) + MARGIN, min(zs) - 700.0, max(zs) + 900.0)


def site_for(cp):
    """The site a checkpoint plays in: {id, world, cells, bounds}."""
    if cp["cell"]:
        return {"id": f"i-{cp['cell']}", "world": None, "cells": [int(cp["cell"], 16)], "bounds": None}
    x0, y0, x1, y1, _, _ = box_of(cp)
    gx0, gy0, gx1, gy1 = (math.floor(v / CELL) for v in (x0, y0, x1, y1))
    gx0, gy0 = gx0 - gx0 % 2, gy0 - gy0 % 2          # aligned to 2 x 2 blocks: neighbouring checkpoints share
    gx1, gy1 = gx1 + (1 - gx1 % 2), gy1 + (1 - gy1 % 2)
    w = cp["world"]
    return {"id": f"x-{w}-{gx0}_{gy0}_{gx1}_{gy1}", "world": int(w, 16), "cells": None,
            "bounds": (gx0 * CELL, gy0 * CELL, (gx1 + 1) * CELL, (gy1 + 1) * CELL)}


def spec_of(cp):
    """What a worker needs to play a checkpoint (catalog/cp/<id>.json)."""
    s = site_for(cp)
    x0, y0, x1, y1, z0, z1 = box_of(cp)
    return {**{k: v for k, v in cp.items()}, "site": s["id"], "site_def": s, "box": [x0, y0, x1, y1], "zbox": [z0, z1]}


def write_specs(cps, root=None):
    d = os.path.join(root or CAT, "cp")
    os.makedirs(d, exist_ok=True)
    for cp in cps:
        json.dump(spec_of(cp), open(os.path.join(d, cp["id"] + ".json"), "w"))
    return d


def load_cps(ids=None, limit=None):
    import checkpoints as C
    cps = C.load(ALLQ)
    if ids:
        want = set(ids)
        cps = [c for c in cps if c["id"] in want]
    return cps[:limit] if limit else cps


_DOORS = {}


def locked_on_route(cp, cat=None):
    """Key-locked (non-load) doors within 130 of the route: the sim never opens them (the quest hands the key)."""
    cat = cat or CAT
    sid = site_for(cp)["id"]
    if sid not in _DOORS:
        try:
            _DOORS[sid] = json.load(open(os.path.join(cat, f"{sid}-doors.json")))["doors"]
        except OSError:
            _DOORS[sid] = {}
    rt = cp["route"]
    out = []
    for f, d in _DOORS[sid].items():
        if d.get("locked") and not d.get("load") and min(math.hypot(d["pos"][0] - q[0], d["pos"][1] - q[1]) for q in rt) < 130 \
                and min(abs(d["pos"][2] - q[2]) for q in rt) < 200:
            out.append(f)
    return out


def plan(cps):
    sites = {}
    for cp in cps:
        s = site_for(cp)
        sites.setdefault(s["id"], {"def": s, "cps": []})["cps"].append(cp["id"])
    return sites


# -- on the game PC: extract and build

def site_files(site):
    return [f"{site}-{n}" for n in ("col.npz", "refs.json", "attack.json", "doors.json")]


def have(root, site):
    return all(os.path.exists(os.path.join(root, f)) for f in site_files(site))


def doors_json(site, scene, root):
    """The site's doors (the plugin's state): locked, load (teleport), automatic (AutoLoadDoor01's bounds)."""
    bases = scene["bases"]
    res = {}
    for r in scene["refs"]:
        b = bases.get(f"{r['base']:08X}")
        if not b or b["type"] != "DOOR":
            continue
        lk = r.get("lock")
        res[f"{r['form']:08X}"] = {
            "locked": bool(lk), "lock": lk and dict(lk, key=f"{lk['key']:08X}"), "load": bool(r.get("teleport")),
            "teleport": f"{r['teleport']:08X}" if r.get("teleport") else None, "teleport_to": r.get("teleport_to"),
            "auto": bool(b.get("door_flags", 0) & 2), "obnd": b.get("obnd"), "pos": r["pos"], "rot": r["rot"],
            "scale": r["scale"], "flags": r.get("flags", 0), "story": []}
    with open(os.path.join(root, f"{site}-doors.json"), "w") as f:
        json.dump({"doors": res, "opens": []}, f)
    return len(res)


def build_site(sd, data, root, pool=None):
    """Extract and build one site into root (stdlib for the extract; numpy for the build). pool: the mesh pool (default
    root/geo-pool; the catalogue's add-on keeps its own outside the folder it builds, r603)."""
    import geometry
    site = sd["id"]
    if have(root, site):
        return "have"
    geometry.CATALOG = type(geometry.CATALOG)(root)
    geometry.register_site(site, world=sd["world"], cells=sd["cells"], bounds=sd["bounds"])
    geometry.SITES[site]["margin"] = 800.0
    geo = geometry.Path(root) / f"geo-{site}"
    pool = geometry.Path(pool) if pool else geometry.Path(root) / "geo-pool"
    geometry.extract(data, geo, site=site, meshes=pool)
    geometry.build(geo, geometry.Path(root), site=site, meshes=pool, events=False)
    scene = json.loads((geo / "scene.json").read_text())
    n = doors_json(site, scene, root)
    try:
        os.remove(os.path.join(root, f"{site}-vis.npz"))  # (the sim never reads the visual mesh)
    except OSError:
        pass
    # (the scene and its meshes are the build's inputs: the sim wants only the site files)
    import shutil
    shutil.rmtree(geo, ignore_errors=True)
    return f"built, {n} doors"


def cmd_build(a):
    root = os.path.expanduser(a.root)
    os.makedirs(root, exist_ok=True)
    defs = json.load(open(a.defs))
    for sid in a.sites or list(defs):
        sd = defs[sid]
        try:
            print(sid, build_site(sd, os.path.expanduser(a.data), root, os.path.expanduser(a.pool) if a.pool else None), flush=True)
        except Exception as ex:
            import traceback
            print(sid, "FAILED", type(ex).__name__, ex, traceback.format_exc()[-600:], flush=True)


def cmd_remote(a):
    """From the Mac: build the sites the chosen checkpoints need on the PC, copy their files here."""
    cps = load_cps(a.ids.split(",") if a.ids else None, a.limit)
    sites = plan(cps)
    local = os.path.expanduser(a.sync or CAT)
    todo = {s: v for s, v in sites.items() if not have(local, s)}
    print(f"{len(cps)} checkpoints in {len(sites)} sites, {len(todo)} to build")
    if not todo:
        return
    defs = os.path.join(ALLQ, "site-defs.json")
    json.dump({s: v["def"] for s, v in todo.items()}, open(defs, "w"))
    run = lambda c, **k: subprocess.run(c, check=True, **k)
    run(["ssh", PC, f"mkdir -p {PC_ROOT}/tools {PC_ROOT}/catalog"])
    run(["scp", "-q", os.path.join(HERE, "..", "nav", "geometry.py"), os.path.join(HERE, "..", "re", "bsa.py"), os.path.join(HERE, "sites.py"), defs,
         f"{PC}:{PC_ROOT}/tools/"])
    run(["ssh", PC, f"cd {PC_ROOT}/tools && nice -n 19 {PC_PY} sites.py build --defs site-defs.json --data {PC_DATA} --root {PC_ROOT}/catalog"])
    files = [f for s in todo for f in site_files(s)]
    lst = os.path.join(ALLQ, "site-files.txt")
    open(lst, "w").write("\n".join(f for f in files) + "\n")
    os.makedirs(local, exist_ok=True)
    subprocess.run(f"ssh {PC} 'cd {PC_ROOT}/catalog && tar -cf - -T -' < {lst} | tar -C {local} -xf -", shell=True, check=True)
    print("copied", len(files), "files to", local)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["plan", "spec", "build", "remote"])
    ap.add_argument("sites", nargs="*")
    ap.add_argument("--ids", default="")
    ap.add_argument("--limit", type=int, default=0)
    ap.add_argument("--data", default=PC_DATA)
    ap.add_argument("--root", default=os.path.join(PC_ROOT, "catalog"))
    ap.add_argument("--defs", default="site-defs.json")
    ap.add_argument("--sync", default="")
    ap.add_argument("--pool", default="", help="build: the mesh pool (default <root>/geo-pool)")
    a = ap.parse_args()
    if a.cmd == "build":
        return cmd_build(a)
    if a.cmd == "remote":
        return cmd_remote(a)
    cps = load_cps(a.ids.split(",") if a.ids else None, a.limit)
    if a.cmd == "spec":
        print("specs ->", write_specs(cps))
        return
    sites = plan(cps)
    print(f"{len(cps)} checkpoints, {len(sites)} sites ({sum(1 for s in sites if s.startswith('i-'))} interiors)")
    for sid, v in sorted(sites.items(), key=lambda kv: -len(kv[1]["cps"]))[:25]:
        print(f"  {sid}: {len(v['cps'])} checkpoints")


if __name__ == "__main__":
    main()
