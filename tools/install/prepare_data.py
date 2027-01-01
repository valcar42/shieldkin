#!/usr/bin/env python3
"""prepare_data.py (r908): ONE command that builds the server's game data from a player's own copy of Skyrim VR.

    python3 tools/install/prepare_data.py <Skyrim VR folder> <output folder> --server <shieldkin-server binary> [--jobs N]

The server runs the world from data read out of the game's own files (docs/design/install-path.md lists every file and who makes it).
That data is Bethesda's: it is never shipped and never committed. This script reads the game's files (it writes nothing there), runs
every step the Act 1 server needs, says what it is doing in plain words, and checks the result by the same roles the server
fingerprints at start (tools/linux/gym/catalog_manifest.py). It refuses to write into a folder that exists, builds in
`<output>.partial-<pid>` and renames at the end; a failed step leaves that folder and its logs/ and is named.

It also reads the condition functions' names from the host's own SkyrimVR.exe (r1184; nothing read from the exe is shipped). That table must be
Skyrim VR 1.4.15's, which the server has compiled in: any other exe is refused before anything is built.

Needs: Python 3.9+ (standard library only) and the server binary (its built-in reader makes navmesh.bin, stages.txt, loadorder.txt and
unpacks the scripts). No other tool.

With --skcells <the skcells binary from the server archive> it also builds the cell bank (walls, floors, terrain), every interior's
references and doors, its furniture's models and regions.txt (tools/install/collision.py: every interior the game defines and every
outdoor cell, as in the bank the legs are played on (r1176); --near-doors: only the outdoors round the load doors, smaller and quicker,
and characters farther out have no walls or ground to stand on). Without --skcells none of that is built, the run says so at the
end, and the server refuses to start on the folder with --data (no interior would run anyone).

    --compare    compare the result with the checked-in manifest of the developers' catalogue and name every difference (the
                 developers' check that this command reproduces their data; a different game version or language differs honestly)
"""
import argparse, concurrent.futures as cf, os, shutil, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
RE = os.path.join(ROOT, "tools", "re")
sys.path.insert(0, os.path.join(ROOT, "tools", "linux", "gym"))
import catalog_manifest as CM  # noqa: E402

PLUGINS = ["Skyrim.esm", "Update.esm", "Dawnguard.esm", "HearthFires.esm", "Dragonborn.esm", "SkyrimVR.esm"]
ANIMS = "Skyrim - Animations.bsa"


def say(msg):
    print(f"[{time.strftime('%H:%M:%S')}] {msg}", flush=True)


def die(msg, code=1):
    print(f"\nprepare_data: FAILED: {msg}", file=sys.stderr, flush=True)
    sys.exit(code)


def steps(data, cat, work, nav, server, bank=None, skcells=None, jobs=3, whole_world=True):
    """(name, what it does in plain words, outputs it must leave, needs (step names), command). `py`: one of our readers in tools/re."""
    py = lambda script, *a: [sys.executable, os.path.join(RE, script), *a]
    c = lambda n: os.path.join(cat, n)
    w = lambda n: os.path.join(work, n)
    plug = [os.path.join(data, p) for p in PLUGINS]
    rust = w("server-extract")
    # (r910) the collision of Act 1's places: only with --skcells
    collision = [] if not skcells else [
        ("cell-inventory", "every cell the game defines, and which have ground or objects", [w("cell-inventory.json")], [], py("cell_inventory.py", data, w("cell-inventory.json"))),
        ("collision", "walls, floors, terrain and doors of every interior and of " + ("every outdoor cell" if whole_world else "the outdoors round every door") + " (read from the game's models; the longest step)", [bank], ["cell-inventory", "load-doors"],
         [sys.executable, os.path.join(HERE, "collision.py"), data, "--inventory", w("cell-inventory.json"), "--load-doors", c("load_doors.txt"), "--skcells", skcells,
          "--bank", bank, "--doors-out", cat, "--meshes-out", os.path.join(os.path.dirname(bank), "meshes"), "--jobs", str(max(1, jobs))]
         + (["--whole-world"] if whole_world else [])),
    ]
    return collision + [
        ("server-extract", "the server's own reader: quest stages, the story navmesh, the load order, and every compiled script unpacked",
         [os.path.join(rust, "done")], [], ["@server-extract", server, data, rust]),
        ("quests", "the quest list, the scripts bound to every quest and object, and each quest's start-up stages",
         [c("quests.txt"), c("bindings.txt"), c("startup.txt")], [], py("quest_catalog.py", data, "--server", c("quests.txt"), "--bindings", c("bindings.txt"), "--startup", c("startup.txt"))),
        ("world", "the world: every placed object, cell, NPC, faction, global and keyword",
         [c("world.txt")], [], py("world_export.py", data, "--out", c("world.txt"))),
        ("activate-parents", "which objects switch others on, off or open", [c("activate_parents.txt")], [], py("world_export.py", data, "--xa-only", "--out", c("activate_parents.txt"))),
        ("furniture", "which seats and beds each piece of furniture offers", [c("furn_mnam.txt")], [], py("world_export.py", data, "--fm-only", "--out", c("furn_mnam.txt"))),
        ("starts-dead", "which placed characters start the game dead", [c("starts_dead.txt")], [], py("world_export.py", data, "--dead-only", "--out", c("starts_dead.txt"))),
        ("packages", "the AI packages: what every NPC does and when", [c("packages.txt")], [], py("package_export.py", data, "--out", c("packages.txt"))),
        ("scenes", "the scripted scenes (who walks, talks and acts in each phase)", [c("scenes.txt")], [], py("scene_export.py", data, "--out", c("scenes.txt"))),
        ("load-doors", "every door that leads to another place, and where it leads", [c("load_doors.txt")], [], py("load_doors.py", data, "--out", c("load_doors.txt"))),
        ("line-lengths", "how long each spoken line lasts (read from the voice files' lengths; no sound is copied)", [c("line_secs.txt")], [], py("voice_export.py", data, "--out", c("line_secs.txt"))),
        ("detection", "what sneaking and detection read: NPC stats and interior lighting", [c("detection.txt")], [], py("detection_export.py", data, "--out", c("detection.txt"))),
        ("assault", "who is hostile to whom: faction reactions, relationships, crime settings", [c("assault.txt")], [], py("assault_export.py", data, "--out", c("assault.txt"))),
        ("combat", "weapons, armour, spells, perks and levelled lists", [w("combat.json")], [], py("combat_export.py", data, "--out", w("combat.json"))),
        ("races", "each race's skeleton, mass and flags", [c("races.txt")], [], py("race_export.py", c("races.txt"), *plug)),
        ("anims", "how long every animation clip lasts", [c("anims.txt")], [], py("anim_export.py", c("anims.txt"), os.path.join(data, ANIMS), "*")),
        ("events", "which clip each animation event plays", [w("events.txt")], [], py("behavior_export.py", w("events.txt"), os.path.join(data, ANIMS), "*\\behaviors\\*")),
        ("sim-navmesh", "the navmesh of the whole game for the server's NPCs", [os.path.join(nav, "all.sknav")], [], py("navmesh_export.py", data, "--out", os.path.join(nav, "all.sknav"), "--all", "--quiet")),
        ("riverwood-navmesh", "the Riverwood navmesh file the server's Travel looks for by name", [os.path.join(nav, "riverwood.sknav")], [], py("navmesh_export.py", data, "--out", os.path.join(nav, "riverwood.sknav"), "--region", "riverwood", "--quiet")),
        # the second wave: each reads a first-wave result
        ("npc-ai", "each NPC's aggression, confidence and level range (the world file's NX lines)", [c("npc_ai.txt")], ["world"], ["@grep-nx", c("world.txt"), c("npc_ai.txt")]),
        ("story-files", "the server reader's stages, navmesh, load order and scripts put in place", [c("stages.txt"), c("navmesh.bin"), c("loadorder.txt"), c("scripts")], ["server-extract"], ["@take", rust, cat]),
        ("dialogue", "every conversation: topics, lines and their conditions", [c("dialogue.txt")], ["story-files"], py("dialogue_export.py", data, "--out", c("dialogue.txt"), "--scripts", c("scripts"))),
        ("loadout", "what each NPC carries and fights with", [c("loadout.txt")], ["combat"], py("loadout_export.py", "--combat", w("combat.json"), "--out", c("loadout.txt"))),
        ("idles", "the idle animations NPCs play at markers and while eating", [c("idles.txt")], ["anims", "events"], py("idle_export.py", c("idles.txt"), c("anims.txt"), "--events", w("events.txt"), *plug)),
    ]


def builtin(cmd, log):
    """The three steps that are not one of the readers."""
    if cmd[0] == "@grep-nx":
        n = 0
        with open(cmd[1], "rb") as src, open(cmd[2], "wb") as dst:
            for line in src:
                if line.startswith(b"NX "):
                    dst.write(line); n += 1
        log.write(f"{n} NX lines\n")
        return 0 if n else 1
    if cmd[0] == "@take":
        src, cat = cmd[1], cmd[2]
        caches = [d for d in os.listdir(src) if os.path.isfile(os.path.join(src, d, "complete"))]
        if len(caches) != 1:
            log.write(f"expected one finished cache in {src}, found {caches}\n"); return 1
        got = os.path.join(src, caches[0])
        for n in ("stages.txt", "navmesh.bin", "loadorder.txt", "scripts"):
            if not os.path.exists(os.path.join(got, n)):
                log.write(f"the server's reader left no {n}\n"); return 1
            os.rename(os.path.join(got, n), os.path.join(cat, n))
        log.write(open(os.path.join(got, "complete")).read() + "\n")
        return 0
    if cmd[0] == "@server-extract":
        server, data, out = cmd[1:]
        os.makedirs(out, exist_ok=True)
        rc = subprocess.call([server, "--game", data, "--plugins", ",".join(PLUGINS), "--cache", out, "--extract-only"], stdout=log, stderr=subprocess.STDOUT)
        if rc == 0:
            open(os.path.join(out, "done"), "w").close()
        return rc
    raise ValueError(cmd[0])


def find_exe(data, given=None):
    """The host's SkyrimVR.exe: the one named with --exe, else the one beside the Data folder."""
    if given:
        return os.path.abspath(given)
    near = [os.path.join(os.path.dirname(d), "SkyrimVR.exe") for d in (data, os.path.realpath(data))]  # (realpath: a Data folder that is a link)
    return next((p for p in near if os.path.isfile(p)), near[0])


def condition_table(exe):
    """The condition function table read from the host's exe, checked against the one this build was made for; anything else ends the run."""
    if not os.path.isfile(exe):
        die(f"{exe} is not there. The data step reads your own SkyrimVR.exe (Skyrim VR 1.4.15), which Steam puts beside the Data folder.\n  If yours is elsewhere, name it: --exe \"<path to SkyrimVR.exe>\"")
    if RE not in sys.path:
        sys.path.append(RE)
    import condition_functions   # (here, not above: pack_guard.py imports this file for its step names where tools/re may not be)
    try:
        return condition_functions.checked(exe)
    except condition_functions.WrongExe as e:
        die(str(e))


def step_env(table=None):
    """(r1064) The environment of every step: UTF-8 and "\\n" line ends on any system (pylf/sitecustomize.py says why), and no developer's
    data variable (a reader's default folder is ours, not the host's). `table`: the condition function table read from the host's exe."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("SK_")}
    env["PYTHONUTF8"] = "1"
    if table:
        env["SK_CONDITION_TABLE"] = table
    env["PYTHONPATH"] = os.pathsep.join([os.path.join(HERE, "pylf")] + [p for p in [os.environ.get("PYTHONPATH")] if p])
    return env


def run_step(step, logs, table=None):
    name, what, outs, _, cmd = step
    say(f"start  {name}: {what}")
    t = time.time()
    with open(os.path.join(logs, f"{name}.log"), "w") as log:
        rc = builtin(cmd, log) if cmd[0].startswith("@") else subprocess.call(cmd, stdout=log, stderr=subprocess.STDOUT, cwd=ROOT, env=step_env(table))
    missing = [o for o in outs if not os.path.exists(o) or (os.path.isfile(o) and os.path.getsize(o) == 0 and not o.endswith("done"))]
    return name, rc, missing, time.time() - t


def size(p):
    if os.path.isdir(p):
        return sum(os.path.getsize(os.path.join(d, f)) for d, _, fs in os.walk(p) for f in fs)
    return os.path.getsize(p)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[1], formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("game", help="the Skyrim VR folder (the one with SkyrimVR.exe), or its Data folder")
    ap.add_argument("out", help="where to build the data: a folder that does not exist yet")
    ap.add_argument("--server", required=True, help="the shieldkin-server binary (its built-in reader makes four of the files)")
    ap.add_argument("--skcells", help="the skcells binary (beside the server in its archive): also build the collision and doors of Act 1's places")
    # (r1176) every outdoor cell is the default: the legs are played on that bank (53,013 cells), not on the door-only one (about 9,700)
    ap.add_argument("--near-doors", action="store_true", help="with --skcells: outdoors, the collision of the cells within 4 cells of a load door only (about 0.5 GB less and quicker; characters farther out have none; not what the story was tested on)")
    ap.add_argument("--whole-world", action="store_true", help="the default since r1176; still accepted")
    ap.add_argument("--exe", help="your SkyrimVR.exe, when it is not beside the Data folder")
    ap.add_argument("--jobs", type=int, default=3, help="steps run at once (default 3; the world step needs about 3 GB of memory)")
    ap.add_argument("--compare", action="store_true", help="name every difference from the developers' catalogue manifest")
    a = ap.parse_args()
    if a.near_doors and a.whole_world:
        die("give --near-doors or --whole-world, not both", 2)
    a.whole_world = not a.near_doors
    if sys.version_info < (3, 9):
        die(f"this is Python {sys.version.split()[0]}; 3.9 or newer is needed (python.org)")

    # 1. what we were given
    a.game = os.path.abspath(a.game)  # (r1064: the steps run in another folder)
    data = a.game if os.path.isfile(os.path.join(a.game, "Skyrim.esm")) else os.path.join(a.game, "Data")
    need = PLUGINS + [ANIMS, "Skyrim - Misc.bsa", "Skyrim_VR - Main.bsa", "Skyrim - Voices_en0.bsa"]
    gone = [n for n in need if not os.path.isfile(os.path.join(data, n))]
    if gone:
        die(f"{data} is not a complete Skyrim VR Data folder: missing {', '.join(gone)}.\n  Give the folder that holds SkyrimVR.exe (Steam: right-click the game, Manage, Browse local files).")
    if not os.path.isfile(a.server) or not os.access(a.server, os.X_OK):
        die(f"--server {a.server}: not a program this machine can run (give the shieldkin-server binary from the server archive)")
    if a.skcells and (not os.path.isfile(a.skcells) or not os.access(a.skcells, os.X_OK)):
        die(f"--skcells {a.skcells}: not a program this machine can run (give the skcells binary from the server archive)")
    for script in ("quest_catalog.py", "world_export.py", "scene_export.py", "condition_functions.py"):
        if not os.path.isfile(os.path.join(RE, script)):
            die(f"{os.path.join(RE, script)} is missing: run this from the complete server archive (tools/re holds the readers)")
    out = os.path.abspath(a.out)
    if os.path.lexists(out):
        die(f"{out} exists. This command never overwrites: give a new folder, or move the old one away first.", 2)
    tmp = f"{out}.partial-{os.getpid()}"
    if os.path.lexists(tmp):
        die(f"{tmp} exists (nothing done)", 2)
    free = shutil.disk_usage(os.path.dirname(out) or ".").free
    need, stays = (4, "1.8") if a.skcells and a.whole_world else (3, "1.3")
    if free < need * 2**30:
        die(f"under {need} GB free where {out} would go ({free / 2**30:.1f} GB): the data is about {stays} GB and the work files 1 GB more")
    exe = find_exe(data, a.exe)
    names = condition_table(exe)   # (before anything is built: a wrong game is named in the first second)
    cat, work, nav, logs = (os.path.join(tmp, n) for n in ("catalog", "work", "nav", "logs"))
    for d in (cat, work, nav, logs):
        os.makedirs(d)
    say(f"reading the game at {data} (nothing is written there)")
    table = os.path.join(work, "condition_functions.txt")   # (a work file: deleted with the others at the end)
    with open(table, "wb") as f:
        f.write(names)
    say(f"read the condition functions from {exe}: Skyrim VR 1.4.15, as expected")
    say(f"building in {tmp}; it becomes {out} when every step has passed")
    if a.skcells:
        say("this takes about 20 to 40 minutes (an estimate), longer on a slow or busy PC" if a.whole_world else "this takes about 8 to 15 minutes, longer on a slow or busy PC")

    # 2. the steps, in two waves
    bank = os.path.join(tmp, "bank2")
    todo = steps(data, cat, work, nav, os.path.abspath(a.server), bank, a.skcells and os.path.abspath(a.skcells), a.jobs, a.whole_world)
    done, times, t0 = set(), {}, time.time()
    with cf.ThreadPoolExecutor(max_workers=max(1, a.jobs)) as pool:
        running = {}
        while len(done) < len(todo):
            for s in todo:
                if s[0] not in done and s[0] not in running.values() and all(n in done for n in s[3]):
                    running[pool.submit(run_step, s, logs, table)] = s[0]
            fin, _ = cf.wait(running, return_when=cf.FIRST_COMPLETED)
            for f in fin:
                del running[f]
                name, rc, missing, secs = f.result()
                if rc != 0 or missing:
                    why = f"exit code {rc}" if rc != 0 else "it ended without writing " + ", ".join(os.path.basename(m) for m in missing)
                    tail = "".join(open(os.path.join(logs, f"{name}.log"), errors="replace").readlines()[-12:])
                    cf.wait(running)
                    die(f"the step `{name}` failed ({why}). Its log: {os.path.join(logs, name + '.log')}\n{tail}\nThe unfinished folder {tmp} is left for a look; delete it before trying again.")
                done.add(name); times[name] = secs
                say(f"done   {name} ({secs:.0f} s)")
    shutil.rmtree(work)

    # 3. the check: every role the server fingerprints is there, and the three files it reads beside them
    quests, xa = os.path.join(cat, "quests.txt"), os.path.join(cat, "activate_parents.txt")
    fp = CM.fingerprint_dirs(cat, cat, quests, xa)
    extra = {"furn_mnam.txt": os.path.join(cat, "furn_mnam.txt"), "starts_dead.txt": os.path.join(cat, "starts_dead.txt"), "nav/all.sknav": os.path.join(nav, "all.sknav"),
             "nav/riverwood.sknav": os.path.join(nav, "riverwood.sknav")}
    fp.update({f"extra/{k}": CM.file_print(v) for k, v in extra.items()})
    if a.skcells:
        cells = [n for n in os.listdir(bank) if n.endswith(".skc")]
        doors = [n for n in os.listdir(cat) if n.endswith("-doors.json")]
        fp["extra/bank2"] = f"{len(cells)}f:{size(bank)}" if cells else "MISSING"
        fp["extra/doors"] = f"{len(doors)}f" if doors else "MISSING"
        # (r919) the interiors' references and their furniture's models: without them no interior's region runs anyone
        irefs = [n for n in os.listdir(cat) if n.startswith("i-") and n.endswith("-refs.json")]
        nifs = sum(len(fs) for _, _, fs in os.walk(os.path.join(tmp, "meshes")))
        fp["extra/interior-refs"] = f"{len(irefs)}f" if irefs else "MISSING"
        fp["extra/furniture-models"] = f"{nifs}f" if nifs else "MISSING"
    gone = [k for k, v in fp.items() if v == "MISSING" or v.startswith("0f:")]
    if gone:
        die(f"the data is incomplete: missing {', '.join(gone)}. The unfinished folder {tmp} is left for a look.")
    with open(os.path.join(tmp, "PREPARED.txt"), "w") as f:
        f.write(f"built {time.strftime('%Y-%m-%d %H:%M:%S')} by tools/install/prepare_data.py from {data}\n")
        f.write("game files read: " + ", ".join(f"{n} ({os.path.getsize(os.path.join(data, n))} bytes)" for n in PLUGINS) + "\n")
        f.write(("bank2: every interior and " + ("every outdoor cell" if a.whole_world else "the outdoor cells round every load door") + " (tools/install/collision.py)\n") if a.skcells else "NOT built: bank2 (the cell bank: collision from the game's models; give --skcells)\n")
        f.write("".join(f"step {n} {times[n]:.0f} s\n" for n in times))
        f.write("".join(f"{k}={v}\n" for k, v in fp.items()))
    os.rename(tmp, out)
    say(f"every step passed in {time.time() - t0:.0f} s; {size(out) / 2**20:.0f} MB in {out}")

    # 4. the developers' comparison
    if a.compare:
        import json
        r = CM.check(fp, json.load(open(CM.MANIFEST)))
        print(f"\ncompared with the developers' catalogue ({os.path.basename(CM.MANIFEST)}): {r.verdict}")
        for m in r.fails:
            print(f"  DIFFERS (a role the gym refuses on): {m}")
        for m in r.warns:
            print(f"  differs (a role the gym only names):  {m}")
        if not r.fails and not r.warns:
            print("  every fingerprinted file is byte for byte the developers'")

    print(f"""
The data is ready. Start the server with (one line; pick your own name and password):

  "{os.path.abspath(a.server)}" --data "{out}" --campaign <a folder for this party's save> --name "<server name>" --password "<party password>"

--data names this folder whole: the server reads every file from it, checks at its start that every region's files are there
(catalog/regions.txt) and refuses to start, naming each one, when a file is missing.
""")
    if a.skcells:
        print("The collision covers every interior" + (" and every outdoor cell." if a.whole_world else " and the outdoors within 4 cells of every load door; farther out NPCs have none (without --near-doors it is all built)."))
    else:
        print("""STILL MISSING: the cell bank, the interiors' references and regions.txt: run again into a new folder with --skcells <the skcells binary>.
Without them the server refuses to start with --data on this folder. See docs/design/install-path.md.""")
    return 0


if __name__ == "__main__":
    sys.exit(main())
