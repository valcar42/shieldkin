#!/usr/bin/env python3
"""pack_guard.py (r1064): the last step of both archives (package_server.sh, client/scripts/package.sh).

    pack_guard.py names                                     what the packers must never carry, by name
    pack_guard.py check <folder>                            refuse (exit 1, each file named) when the folder holds anything of the game's
    pack_guard.py pack  <folder> <new.zip> [--note TEXT]... check, then write <new.zip>, <new.zip>.manifest.txt and <new.zip>.sha256

The game's data is Bethesda's: a host's own prepare_data.py run makes it on the host's machine and no archive of ours holds a byte of it.
A file is refused by its extension, by its name (every file prepare_data.py makes) and by its first bytes (the game's own formats, so a
renamed plugin or archive is refused too). A text file with a developer's home folder or address in it is refused as well,
and so is a program (.exe, .dll, ELF) that names a home folder (r1128).
What this cannot see: the tables read from the game that are compiled INTO the server and are in git (docs/design/install-path.md
section 4). There is no exception: condition_functions.txt, read from SkyrimVR.exe, is refused too (r1184; the host's own exe is read).
"""
import hashlib, os, re, sys, zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
EXT = {".esm", ".esp", ".esl", ".bsa", ".ba2", ".nif", ".hkx", ".dds", ".tri", ".pex", ".psc", ".fuz", ".wav", ".xwm", ".lip", ".seq", ".strings", ".dlstrings",
       ".ilstrings", ".ess", ".skse", ".skc", ".sknav", ".npz", ".npy", ".bin", ".json", ".pkl", ".jsonl", ".swf", ".gfx", ".btr", ".bto", ".btt", ".lod", ".log"}
NAMES = {"regions.txt", "prepared.txt", "persistent.txt", "movement.txt", "anim_root.txt", "events.txt", "combat.json", "skyrimvr.exe",
         # the tables in git that are read from the game: compiled in today, never a file of an archive
         "inventories.txt", "npc-names.txt", "weather.txt", "pickpocket.txt", "grudge-catalog.txt", "alias-factions.txt", "created-in.txt", "crime.txt", "trespass.txt",
         "clip-events.txt", "furniture-graphs.txt", "flight-events.txt", "summons.txt", "barrier_layers.txt", "stand_poses.txt", "clip_poses.txt", "getup_poses.txt", "react_poses.txt",
         "condition_functions.txt"}
MAGIC = [(b"TES4", "a plugin"), (b"BSA\0", "a game archive"), (b"BTDX", "a game archive"), (b"Gamebryo File Format", "a model"), (b"NetImmerse File Format", "a model"),
         (b"\xfa\x57\xc0\xde", "a compiled script"), (b"\x57\xe0\xe0\x57", "a Havok file"), (b"DDS ", "a texture"), (b"FUZE", "a voice file"), (b"TESV_SAVEGAME", "a save"),
         (b"PK\x03\x04", "an archive inside the archive"), (b"\x93NUMPY", "an array"), (b"RIFF", "a sound")]
PRIVATE = re.compile(rb"192\.168\.\d+\.\d+")
# (r1128) a program that names the home folder of the machine it was built on (the 21 Dec DLL: 457 times). The build's flags take it out
# (client/CMakeLists.txt, RUSTFLAGS --remap-path-prefix for the server); a program that still has one was built without them.
HOME_PATH = re.compile(rb"(?:/home|/Users)/[A-Za-z0-9_][A-Za-z0-9_.-]*/|(?i:[a-z]:\\users\\)[A-Za-z0-9_][^\\\0/:]*\\")
PROGRAM = (b"MZ", b"\x7fELF", b"\xcf\xfa\xed\xfe")


def names():
    """Every file name prepare_data.py makes (from its own steps, so a new step is covered), and NAMES."""
    sys.path.insert(0, HERE)
    import prepare_data as PD
    made = {os.path.basename(o).lower() for s in PD.steps("/g", "/o/catalog", "/o/work", "/o/nav", "/s", "/o/bank2", "/k") for o in s[2]}
    return NAMES | made - {"done"}


def files(root):
    return sorted(os.path.relpath(os.path.join(d, f), root).replace(os.sep, "/") for d, _, fs in os.walk(root) for f in fs)


def refused(root):
    """[(file, why)] of what may not be packed."""
    bad, deny = [], names()
    for rel in files(root):
        p, base = os.path.join(root, rel), os.path.basename(rel).lower()
        if os.path.islink(p):
            bad.append((rel, "a link")); continue
        with open(p, "rb") as f:
            blob = f.read()
        why = None
        if os.path.splitext(base)[1] in EXT:
            why = "a kind of file only the game or its prepared data has"
        elif base in deny:
            why = "a file made from the game's data"
        else:
            why = next((w for m, w in MAGIC if blob.startswith(m)), None)
        if why is None and b"\0" not in blob[:4096] and PRIVATE.search(blob):
            why = "a developer's own folder or address is in it"
        if why is None and blob.startswith(PROGRAM):
            hits = HOME_PATH.findall(blob) + PRIVATE.findall(blob)
            if hits:
                why = f"a program that names a home folder or a private address {len(hits)} times, first {hits[0].decode('ascii', 'replace')!r}: build it with the path flags"
        if why:
            bad.append((rel, why))
    return bad


def sha(p):
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def check(root):
    if not files(root):
        sys.exit(f"pack_guard: {root} is empty")
    bad = refused(root)
    if bad:
        sys.exit("pack_guard: REFUSED, nothing packed:\n" + "\n".join(f"  {r}: {w}" for r, w in bad))


def pack(root, out, notes):
    check(root)
    for p in (out, out + ".manifest.txt", out + ".sha256"):
        if os.path.lexists(p):
            sys.exit(f"pack_guard: {p} exists: not overwritten")
    tmp = f"{out}.partial-{os.getpid()}"
    lines = [f"# {os.path.basename(out)}: sha256, bytes, file"] + [f"# {n}" for n in notes]
    with zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED) as z:
        for rel in files(root):
            p = os.path.join(root, rel)
            i = zipfile.ZipInfo(rel, (2026, 1, 1, 0, 0, 0))  # (one date for all: the same files give the same archive)
            i.compress_type, i.create_system = zipfile.ZIP_DEFLATED, 3
            i.external_attr = (0o100755 if os.access(p, os.X_OK) else 0o100644) << 16
            with open(p, "rb") as f:
                z.writestr(i, f.read())
            lines.append(f"{sha(p)} {os.path.getsize(p):>9} {rel}")
    os.rename(tmp, out)
    with open(out + ".manifest.txt", "w", newline="\n") as f:
        f.write("\n".join(lines) + "\n")
    with open(out + ".sha256", "w", newline="\n") as f:
        f.write(f"{sha(out)}  {os.path.basename(out)}\n")
    print("\n".join(lines))
    print(f"{out}: {os.path.getsize(out)} bytes, sha256 {sha(out)}")


def main(argv):
    if argv[:1] == ["names"]:
        print("\n".join(sorted(names())))
    elif argv[:1] == ["check"] and len(argv) == 2:
        check(argv[1])
    elif argv[:1] == ["pack"] and len(argv) >= 3:
        rest = argv[3:]
        if len(rest) % 2 or any(x != "--note" for x in rest[::2]):
            sys.exit(__doc__)
        pack(argv[1], argv[2], rest[1::2])
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv[1:])
