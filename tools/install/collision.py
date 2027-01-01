#!/usr/bin/env python3
"""collision.py (r910): the collision and the placed doors of the cells Act 1 is played in, from a player's own game.

    python3 tools/install/collision.py <Data folder> --inventory cell-inventory.json --load-doors load_doors.txt
            --skcells <skcells binary> --bank <new bank folder> --doors-out <catalog folder> [--jobs N] [--plan]

Two things the server reads and prepare_data.py did not make before:
  the cell bank   one `.skc` per cell (walls, floors, terrain, door leaves): `skcells bake` reads the plugins and the models' collision
                  out of the game's archives itself (server-rs/sk-sim/src/bake.rs; no Python package, no catalogue). Give the folder
                  to the server as SK_BANK.
  i-*-refs.json   (r919) every placed reference of an interior, and under --meshes-out the models of its furniture: the server's
                  interior regions read both (who lives there and where, each seat's and bed's markers). Before, a stranger's
                  server ran no resident of any interior.
  *-doors.json    every placed door of a site (lock, load door and where it leads, record flags), written beside the other catalogue
                  files by the plugin reader of tools/nav/geometry.py (standard library only) and tools/train/sites.py's doors_json.

Which cells (r923: computed from the game's own records, no list of names): EVERY interior cell the game defines, and round every
load door placed outdoors a block of MARGIN cells on each side, in that door's own worldspace (so the outdoor side of every interior's
door and both sides of a city's gates). --whole-world takes every outdoor cell of every worldspace instead. Before r923 the interiors
were the ones whose editor id began with one of seven typed names: Kynesgrove's mine and inn, Ustengrav and the Palace of the Kings
were not among them, and a stranger's server ran nobody there (legs 06 and 00c failed on a stranger's data). An outdoor cell with no
door within MARGIN cells has no collision without --whole-world (the plan line prints the count per worldspace). Nothing of the game
is copied except into the two outputs, which are the player's own data and never shipped.
"""
import argparse, concurrent.futures as cf, json, math, os, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
for d in ("nav", "re", "train"):
    sys.path.insert(0, os.path.join(ROOT, "tools", d))

MARGIN = 4  # cells round every outdoor load door
CELL = 4096.0


def hx(s):
    return f"{int(s, 16):08X}"


def select(inv, load_doors, whole_world=False):
    """(interiors {cell hex: editor id}, {world hex: outdoor cells taken}, exterior cells [(world hex, x, y)]). Every interior of the
    inventory; outdoors, the cells that have ground or objects and are within MARGIN cells of a load door placed in that worldspace
    (every one of them under whole_world)."""
    ints = {hx(c): e for c, e in inv["interiors"].items()}
    if "cell_world" not in inv:
        raise SystemExit("collision: this cell-inventory.json has no cell_world map (it was made by an older tools/re/cell_inventory.py): make it again")
    world_of = {hx(c): hx(w) for c, w in inv["cell_world"].items()}
    rows = [l.split() for l in open(load_doors, encoding="utf-8", errors="replace") if l.startswith("LD ")]
    rows = [f for f in rows if len(f) >= 10]
    near = {}
    for f in rows:  # LD <door> <its cell> <x y z> <the door it leads to> <x y z there>
        w = world_of.get(hx(f[2]))
        if w is None:
            continue  # (a door placed indoors)
        gx, gy = math.floor(float(f[3]) / CELL), math.floor(float(f[4]) / CELL)
        near.setdefault(w, set()).update((x, y) for x in range(gx - MARGIN, gx + MARGIN + 1) for y in range(gy - MARGIN, gy + MARGIN + 1))
    if not near:
        raise SystemExit("collision: no load door placed outdoors was found (is load_doors.txt this game's?)")
    ext, per = [], {}
    for w, v in sorted((hx(w), v) for w, v in inv["worlds"].items()):
        take = [(w, x, y) for x, y, land, refs in v.get("cells", []) if (land or refs) and (whole_world or (x, y) in near.get(w, ()))]
        if take:
            per[w] = len(take)
            ext += take
    return ints, per, sorted(ext)


def site_defs(ints, ext):
    """The sites the doors files are named after: an interior cell, or the 2 x 2 aligned block of exterior cells (tools/train/sites.py)."""
    defs = {}
    for c in ints:
        defs[f"i-{c}"] = {"id": f"i-{c}", "world": None, "cells": [int(c, 16)], "bounds": None}
    for w, x, y in ext:
        x0, y0 = x - x % 2, y - y % 2
        sid = f"x-{w}-{x0}_{y0}_{x0 + 1}_{y0 + 1}"
        defs[sid] = {"id": sid, "world": int(w, 16), "cells": None, "bounds": [x0 * CELL, y0 * CELL, (x0 + 2) * CELL, (y0 + 2) * CELL]}
    return defs


def doors_of(args):
    """One worker: the doors files of some sites (standard library only). The plugins are read once (r927, geometry.PluginIndex);
    `reread`: again for each site, as before, to compare the two outputs."""
    data, out, defs, meshes, reread = args
    import geometry, sites
    n = 0
    index = None if reread else geometry.PluginIndex(data)
    for sd in defs:
        geometry.register_site(sd["id"], world=sd["world"], cells=sd["cells"], bounds=sd["bounds"])
        geometry.SITES[sd["id"]]["margin"] = 800.0
        _order, bases, refs, _cells, _land, _aliases = index.site(sd["id"]) if index else geometry.read_plugins(geometry.Path(data), site=sd["id"])
        used = {r["base"] for r in refs.values()}
        scene = {"bases": {f"{k:08X}": v for k, v in bases.items() if k in used}, "refs": sorted(refs.values(), key=lambda r: r["form"])}
        n += sites.doors_json(sd["id"], scene, out)
        if sd["id"].startswith("i-") and meshes:
            refs_json(sd["id"], scene, out)
            furniture_models(data, scene, meshes)
    return n


def refs_json(site, scene, root):
    """(r919) An interior's `i-<cell>-refs.json`: its placed references with their base's model, as the server's interior regions read
    them from the folder world.txt is in (server-rs/src/simhost.rs interior_parts: each reference's position, without which the region
    has no residents; furniture_markers: a furniture's model, place, turn and scale; streamnpcs.rs read_starts: kind, disabled,
    on.start). The fields are tools/nav/geometry.py build()'s without the ones made from the models' triangles; `on` has the start
    only (the plugin's own state, each enable parent followed inside the cell as geometry.enabled_mask does). Before r919
    prepare_data.py made none: a stranger's server ran no resident of any interior and no Sit / Sleep (r917's three failed proofs)."""
    bases = scene["bases"]
    by = {r["form"]: r for r in scene["refs"]}
    memo = {}

    def on(f, depth=0):
        if f not in memo:
            r = by.get(f)
            v = not r["disabled"] if r else True
            if r and r["parent"] and depth < 32:
                v = v and (on(r["parent"], depth + 1) != r["opposite"])
            memo[f] = v
        return memo[f]

    refs = []
    for r in scene["refs"]:
        b = bases.get(f"{r['base']:08X}", {"type": "?", "edid": "", "model": "", "name": ""})
        refs.append({"form": f"{r['form']:08X}", "base": f"{r['base']:08X}", "type": b["type"], "kind": r["kind"], "edid": b["edid"],
                     "name": b["name"], "ref_edid": r["edid"], "model": b["model"], "pos": r["pos"], "rot": r["rot"], "scale": r["scale"],
                     "disabled": r["disabled"], "parent": f"{r['parent']:08X}" if r["parent"] else None, "opposite": r["opposite"],
                     "persistent": r["persistent"], "primitive": r.get("primitive"), "far": r.get("far", False),
                     "on": {"start": on(r["form"])}})
    with open(os.path.join(root, f"{site}-refs.json"), "w") as f:
        json.dump({"refs": refs}, f)
    return len(refs)


_ARCHIVES = None


def furniture_models(data, scene, meshes):
    """(r919) The models of the furniture placed in a site, out of the player's own game into `meshes` (the folder the server is given
    as SK_MESH_DIR): the server reads each seat's and bed's markers from its model (sk-sim nif.rs furniture_markers). The player's own
    files on the player's own disk, never shipped; a model already there is kept. Returns (written, missing model names)."""
    global _ARCHIVES
    import bsa, geometry
    bases, used = scene["bases"], {f"{r['base']:08X}" for r in scene["refs"]}
    wrote, missing = 0, []
    for m in sorted({bases[b]["model"].lower().replace("/", "\\") for b in used if b in bases and bases[b]["type"] == "FURN" and bases[b]["model"]}):
        dst = os.path.join(meshes, m.replace("\\", "/"))
        if os.path.exists(dst):
            continue
        key = "meshes\\" + m
        loose = os.path.join(data, key.replace("\\", "/"))
        blob = open(loose, "rb").read() if os.path.exists(loose) else None
        if blob is None:
            if _ARCHIVES is None:
                _ARCHIVES = [bsa.BSA(geometry.Path(data) / a) for a in geometry.bsa_list(data)]
            blob = next((a.read(key) for a in _ARCHIVES if key in a.files), None)
        if blob is None:
            missing.append(m)
            continue
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        tmp = os.path.join(os.path.dirname(dst), f".{os.getpid()}.{os.path.basename(dst)}")  # (several workers share the folder)
        with open(tmp, "wb") as f:
            f.write(blob)
        os.replace(tmp, dst)
        wrote += 1
    return wrote, missing


def regions_txt(interiors, bank_files, models):
    """(r922) regions.txt, written beside world.txt: what the server's interior regions need and the server checks at its start
    (server-rs/src/datacheck.rs; it refuses to start when one is missing, where before it ran those regions with nobody in them).
    `I <cell>`: the interior's i-<cell>-refs.json beside this file. `B <file>`: its cell of the bank. `M <path>`: a furniture model
    under the meshes folder. An interior the game has no collision for has no B line."""
    have = set(bank_files)
    lines = ["# regions.txt (tools/install/collision.py): the interiors this data was prepared for and the files their regions need.",
             "# I <cell>: i-<cell>-refs.json beside this file. B <file>: a cell of the bank. M <path>: a furniture model under meshes."]
    lines += [f"I {c}" for c in sorted(interiors)]
    lines += [f"B i-{c}.skc" for c in sorted(interiors) if f"i-{c}.skc" in have]
    lines += [f"M {m}" for m in sorted(models)]
    return "\n".join(lines) + "\n"


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("data")
    p.add_argument("--inventory", required=True)
    p.add_argument("--load-doors", required=True)
    p.add_argument("--skcells")
    p.add_argument("--bank")
    p.add_argument("--doors-out")
    p.add_argument("--meshes-out", help="(r919) the interiors' furniture models go here (SK_MESH_DIR) and their refs.json beside the doors files")
    p.add_argument("--jobs", type=int, default=max(1, min(8, (os.cpu_count() or 2) // 2)))
    p.add_argument("--whole-world", action="store_true", help="(r923) every outdoor cell of every worldspace, not only the blocks round the load doors (prepare_data.py asks for it unless told --near-doors, r1176)")
    p.add_argument("--reread", action="store_true", help="(r927) read the plugins again for every site, the slow way before r927 (to compare)")
    p.add_argument("--plan", action="store_true", help="print what would be built and stop")
    a = p.parse_args()
    inv = json.load(open(a.inventory))
    ints, per, ext = select(inv, a.load_doors, a.whole_world)
    defs = site_defs(ints, ext)
    print(f"collision: {len(ints)} interiors (every one the game defines), {len(ext)} outdoor cells in {len(per)} worldspaces "
          f"({'every outdoor cell' if a.whole_world else f'within {MARGIN} cells of a load door'}), {len(defs)} sites", flush=True)
    if a.plan:
        for w, n in sorted(per.items(), key=lambda t: -t[1]):
            print(f"  {w} {inv['worlds'].get(w, inv['worlds'].get(w.lower(), {})).get('edid', '')}: {n} outdoor cells")
        for c, e in sorted(ints.items(), key=lambda t: t[1]):
            print(f"  i-{c} {e}")
        return
    if not (a.skcells and a.bank and a.doors_out):
        raise SystemExit("collision: --skcells, --bank and --doors-out are needed (or --plan)")
    if os.path.exists(a.bank):
        raise SystemExit(f"collision: {a.bank} exists: refusing to write into it")
    t = time.time()
    keys = [f"i-{c}" for c in sorted(ints)] + [f"x-{w}-{x}_{y}" for w, x, y in ext]
    # (r1064) the cells in a file, not as arguments: 9,700 of them are 240 KB, and a Windows command line ends at 32 KB
    listed = a.bank + ".cells.txt"
    with open(listed, "w", encoding="utf-8") as f:
        f.write("".join(k + "\n" for k in keys))
    r = subprocess.run([a.skcells, "bake", "--data", a.data, "--out", a.bank, "--cells-file", listed], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    os.remove(listed)
    tail = "\n".join(r.stdout.splitlines()[-6:])
    if r.returncode != 0:
        raise SystemExit(f"collision: skcells bake failed (exit {r.returncode}):\n{tail}")
    made = [f for f in os.listdir(a.bank) if f.endswith(".skc")]
    if not made:
        raise SystemExit(f"collision: skcells bake wrote no cell:\n{tail}")
    print(f"collision: the cell bank: {len(made)} cells, {sum(os.path.getsize(os.path.join(a.bank, f)) for f in made) / 1e6:.0f} MB in {time.time() - t:.0f} s", flush=True)
    t = time.time()
    todo = list(defs.values())
    parts = [todo[i::a.jobs] for i in range(a.jobs)]
    with cf.ProcessPoolExecutor(a.jobs) as ex:
        doors = sum(ex.map(doors_of, [(a.data, a.doors_out, part, a.meshes_out, a.reread) for part in parts if part]))
    print(f"collision: {doors} placed doors in {len(defs)} doors files in {time.time() - t:.0f} s", flush=True)
    if a.meshes_out:
        refs = [n for n in os.listdir(a.doors_out) if n.startswith("i-") and n.endswith("-refs.json")]
        nifs = sum(len(fs) for _, _, fs in os.walk(a.meshes_out))
        print(f"collision: {len(refs)} interiors' refs.json, {nifs} furniture models in {a.meshes_out}", flush=True)
        if len(refs) != len(ints) or not nifs:
            raise SystemExit(f"collision: {len(refs)} refs.json for {len(ints)} interiors, {nifs} furniture models: the interiors' regions would run nobody")
        models = [os.path.relpath(os.path.join(d, f), a.meshes_out).replace(os.sep, "/") for d, _, fs in os.walk(a.meshes_out) for f in fs]
        with open(os.path.join(a.doors_out, "regions.txt"), "w", encoding="utf-8") as f:
            f.write(regions_txt(ints, made, models))
        print(f"collision: regions.txt: {len(ints)} interiors, {len(models)} models (the server checks them at its start)", flush=True)


if __name__ == "__main__":
    main()
