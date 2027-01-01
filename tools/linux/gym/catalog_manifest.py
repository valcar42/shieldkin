#!/usr/bin/env python3
"""The data guard (mq-run round 410): one manifest of the extracted game data, held on both sides.

The server prints `data: fingerprint v1 <role>=<bytes>:<crc32> ...` at startup (server-rs/src/datafp.rs). Round 410 found the gym's
server on a world.txt of Oct 24 (no D, NX, NS, FV, RS lines; no npc_ai.txt) while the Mac's proofs read the Nov 4 one, so a headless
pass did not predict the game's. This script checks a fingerprint against tools/linux/gym/catalog_manifest.json:

  catalog_manifest.py --check-log <server.log>     gym.sh, after the server is up: exit 0 DATA OK, 3 DATA MISSING / MISMATCH / UNKNOWN
  catalog_manifest.py --check-dirs                 the proofs (tools/test/proof_env.sh): SK_CATALOG, SK_CELL_CACHE, SK_ACTIVATE_PARENTS
  catalog_manifest.py --generate                   REGENERATE the manifest from the Mac's proof catalogue (same three variables):
        eval "$(bash tools/test/proof_env.sh)"; python3 tools/linux/gym/catalog_manifest.py --generate
     then commit catalog_manifest.json. Do it when an extractor or the catalogue changes ON PURPOSE, never to quiet a mismatch.
  catalog_manifest.py --print-dirs                 the fingerprint of the folders, one role a line

Roles (not paths, so two machines compare): story/<n> the --story folder's file; cell/<n> the per-build export (the gym build's
story-data, SK_CELL_CACHE) as the server resolves it; sim/<n> what the sim's find_catalog gives; quests; activate-parents.
Levels: `fail` stops a gym launch (LAUNCH FAILED (DATA ...)) and fails proof_env.sh; `warn` is named in summary.txt only: the sim/
files (find_catalog does not read the --story folder, and the PC's loadout/assault source is not proven) and cell/packages.txt (the
server reads the story folder's copy first; the Mac catalogue's is older than the per-build export: three copies exist, round 410) and story/loadorder.txt (the PC's catalogue has it,
the Mac's proof catalogue does not: the manifest records MISSING and the PC's is named).
Switches, default on: GYM_DATA_GUARD=0 (gym.sh), SK_DATA_GUARD=0 (proof_env.sh), SK_DATA_FINGERPRINT=0 (the server's line)."""
import collections, json, os, sys, zlib

HERE = os.path.dirname(os.path.abspath(__file__))
MANIFEST = os.path.join(HERE, "catalog_manifest.json")
STORY = ("bindings.txt", "world.txt", "stages.txt", "dialogue.txt", "npc_ai.txt", "navmesh.bin", "loadorder.txt")   # (datafp.rs STORY)
CELL = ("scenes.txt", "load_doors.txt", "line_secs.txt", "startup.txt", "packages.txt")
SIM = ("world.txt", "detection.txt", "loadout.txt", "assault.txt", "races.txt", "anims.txt", "idles.txt")
ROLES = tuple(f"story/{n}" for n in STORY) + ("story/scripts",) + tuple(f"cell/{n}" for n in CELL) + tuple(f"sim/{n}" for n in SIM) + ("quests", "activate-parents")
WARN = tuple(f"sim/{n}" for n in SIM) + ("cell/packages.txt", "story/loadorder.txt")
PREFIX = "data: fingerprint v1 "
Result = collections.namedtuple("Result", "verdict fails warns")


def parse(line):
    """A fingerprint line -> {role: print}."""
    return dict(w.split("=", 1) for w in line.strip()[len(PREFIX):].split(" ") if "=" in w)


def check(fp, manifest):
    """-> Result: DATA OK, DATA MISSING (a fail-level file is not there; wins) or DATA MISMATCH, each difference named."""
    fails, warns, missing = [], [], False
    for role, e in manifest["files"].items():
        got = fp.get(role, "MISSING")
        if got == e["print"]:
            continue
        msg = f"{role}: {got} (the manifest has {e['print']})"
        if e.get("level", "fail") == "warn":
            warns.append(msg)
        else:
            fails.append(msg)
            missing = missing or got == "MISSING"
    return Result("DATA MISSING" if missing else "DATA MISMATCH" if fails else "DATA OK", fails, warns)


def check_log_text(text, manifest):
    """The last fingerprint line of a server log (a restarted server prints again); none: DATA UNKNOWN, never a pass."""
    lines = [l for l in text.splitlines() if l.startswith(PREFIX)]
    if not lines:
        return Result("DATA UNKNOWN", ["the server printed no `data: fingerprint` line (a build before round 410, or SK_DATA_FINGERPRINT=0)"], [])
    return check(parse(lines[-1]), manifest)


def file_print(path):
    if not path or not os.path.isfile(path):
        return "MISSING"
    crc = n = 0
    with open(path, "rb") as f:
        while True:
            b = f.read(1 << 22)
            if not b:
                break
            crc = zlib.crc32(b, crc); n += len(b)
    return f"{n}:{crc:08x}"


def scripts_print(d):
    if not os.path.isdir(d):
        return "MISSING"
    names = sorted(n for n in os.listdir(os.fsencode(d)) if n.endswith(b".pex") and not n.startswith(b"._"))
    crc = total = 0
    for n in names:
        size = os.path.getsize(os.path.join(os.fsencode(d), n))
        crc = zlib.crc32(n + b":%d\n" % size, crc); total += size
    return f"{len(names)}f:{total}:{crc:08x}"


def fingerprint_dirs(story, cell, quests, activate, cell_first=False):
    """The server's fingerprint from the folders (datafp.rs `line`), for a machine whose find_catalog lands in the story folder (the
    Mac's proofs: ~/.cache/sk-allq/catalog). `cell_first`: every cell/ file from the per-build export (the manifest's packages.txt)."""
    there = lambda p: p if p and os.path.exists(p) else None
    c = lambda n: there(os.path.join(cell, n)) if cell else None
    s = lambda n: there(os.path.join(story, n))
    fp = {f"story/{n}": file_print(os.path.join(story, n)) for n in STORY}
    fp["story/scripts"] = scripts_print(os.path.join(story, "scripts"))
    for n in CELL:
        fp[f"cell/{n}"] = file_print((s(n) or c(n)) if n == "packages.txt" and not cell_first else (c(n) or s(n)))
    for n in SIM:
        fp[f"sim/{n}"] = file_print(c(n) or s(n))
    fp["quests"] = file_print(quests)
    fp["activate-parents"] = file_print(activate)
    return fp


def env_dirs():
    cat = os.environ.get("SK_CATALOG") or os.path.expanduser("~/.cache/sk-allq/catalog")
    return cat, os.environ.get("SK_CELL_CACHE", ""), os.path.join(cat, "quests.txt"), os.environ.get("SK_ACTIVATE_PARENTS", "")


def report(r, where):
    print(f"data guard: {r.verdict} ({where} against {os.path.basename(MANIFEST)})")
    for m in r.fails:
        print(f"data guard: FAIL {m}")
    for m in r.warns:
        print(f"data guard: warn {m}")
    return 0 if r.verdict == "DATA OK" else 3


def main(argv):
    if len(argv) >= 2 and argv[0] == "--check-log":
        return report(check_log_text(open(argv[1], errors="replace").read(), json.load(open(MANIFEST))), argv[1])
    if argv[:1] == ["--check-dirs"]:
        d = env_dirs()
        return report(check(fingerprint_dirs(*d), json.load(open(MANIFEST))), f"SK_CATALOG={d[0]} SK_CELL_CACHE={d[1]}")
    if argv[:1] == ["--print-dirs"]:
        print("\n".join(f"{k}={v}" for k, v in fingerprint_dirs(*env_dirs()).items()))
        return 0
    if argv[:1] == ["--generate"]:
        d = env_dirs()
        fp = fingerprint_dirs(*d, cell_first=True)
        gone = [k for k, v in fp.items() if v == "MISSING" and k not in WARN]
        if gone:
            print(f"catalog_manifest: not written: MISSING {', '.join(gone)} (eval \"$(bash tools/test/proof_env.sh)\" first)", file=sys.stderr)
            return 1
        m = {"version": 1, "note": "generated by catalog_manifest.py --generate from the Mac's proof catalogue; see that script's header",
             "files": {k: {"print": fp[k], "level": "warn" if k in WARN else "fail"} for k in ROLES}}
        with open(MANIFEST, "w") as f:
            json.dump(m, f, indent=1); f.write("\n")
        print(f"catalog_manifest: {len(m['files'])} files written to {MANIFEST}")
        return 0
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
