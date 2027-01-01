#!/usr/bin/env python3
"""Scenes (SCEN) for the server's scene runner (server-rs/sk-sim/src/ai/scene.rs; docs/re/AI.md 16).

  scene_export.py <Data dir> --out <scenes.txt> [--plugins Skyrim.esm,...]

Writes, per scene (form ids in load order, conditions as package_export.py's `C` lines: the CTDA's 32 bytes as hex with
their form ids remapped, then ` s1=` / ` s2=` string parameters):
  O <index> <plugin>
  S  <form> <edid> quest=<form> flags=<hex>
  SC <form> <ctda hex>[ s1=..]                    the scene's own conditions
  SP <form> <phase> <name>                        a phase, in order
  SPS <form> <phase> <ctda hex>[ s1=..]           its start conditions
  SPE <form> <phase> <ctda hex>[ s1=..]           its completion conditions
  SA <form> <index> <dialogue|package|timer> alias=<n> phases=<first>-<last> flags=<hex> topic=<form|-> seconds=<s|-> packages=<f,f|-> id=<INAM>
     (id: the action's INAM, the number IsSceneActionComplete names it by: BGSSceneAction +0x18 & 0x3FFFFFFF, 0x140359EF0)
  SF <form> <begin|end|phase start|phase end> <phase> <script> <function>
  SX <form> <index> alias=<n> flags=<LNAM hex> behaviour=<DNAM hex>   the scene's actors (LNAM: 0x2 optional; DNAM:
     per event (death, combat, dialogue, observe combat) a pause bit then an end bit)
  PF <pack> <begin|end|change> <script> <function> quest=<form|->
     an AI package's fragment (PACK VMAD after the scripts: i8, u8 flags 1 begin / 2 end / 4 change, the file name, then per
     set bit i8, script, function; PF_ scripts extend Package) and the package's owner quest (QNAM: Package.GetOwningQuest).
     The server runs it when its sim's package begins, ends (completes) or is changed away from (simhost.rs PackageEvent):
     MQ106 25 is set only by Delphine's MQ106DelphineToRoom end fragment (PF_MQ106DelphineToRoom_0003292A: SetStage 25).
  FP <scene|pack> <script> <prop> <value>
     a script property of a scene's or package's VMAD (its SF_ / PF_ fragment script's own properties, the CK's fills: SF_
     MQ105SprintTrialScene's SprintTrialGate), the value as bindings.txt's `P` lines (quest_catalog.py bind_value: obj <form>
     <alias> | objs f:a .. | int | float | bool | str). The server reads them as that form's own script properties (mq-run 161).
The output comes from the operator's own game files: it is never committed.
"""
import argparse, struct, sys, zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from quest_catalog import VR, Plugin, bind_value, subrecords, vmad_scripts  # noqa: E402
from coop_hazards import parse_scene, parse_scene_vmad  # noqa: E402
from package_export import cis_token, remap_ctda  # noqa: E402

DEFAULT_PLUGINS = "Skyrim.esm,Update.esm,Dawnguard.esm,HearthFires.esm,Dragonborn.esm,SkyrimVR.esm"


def raw_conditions(pl, data):
    """The CTDAs of a SCEN by where they are: ("scene", -1) or ("start"/"end", phase), with their CIS strings. A phase
    is the subrecords between two HNAMs (as parse_scene reads them); NEXT starts its completion conditions; an action is
    the subrecords between two ANAMs."""
    out, phase, opened, in_end, in_action = [], -1, False, False, False
    for st, d in subrecords(data):
        if st == b"ANAM":
            in_action = not in_action
            continue
        if in_action:
            continue
        if st == b"HNAM":
            if not opened:
                phase, opened, in_end = phase + 1, True, False
            else:
                opened = False
        elif st == b"NEXT" and opened:
            in_end = True
        elif st == b"CTDA":
            where = ("end" if in_end else "start", phase) if opened else ("scene", -1)
            out.append([where, remap_ctda(d, pl)])
        elif st in (b"CIS1", b"CIS2") and out:
            out[-1][1] += cis_token(st, d)
    return out


def walk(pl, off, end, out, packs, worlds=None):
    b = pl.buf
    while off < end:
        typ, size = b[off:off + 4], struct.unpack_from("<I", b, off + 4)[0]
        if typ == b"GRUP":
            walk(pl, off + 24, off + size, out, packs, worlds)
            off += size
            continue
        flags, fid = struct.unpack_from("<II", b, off + 8)
        if typ == b"WRLD" and worlds is not None:
            # a worldspace's own location (XLCN): where a player stands in one of its cells that has none (WhiterunWorld's cells:
            # 113 of 114 have no XLCN; the engine's current location there is the worldspace's, WhiterunLocation)
            data = b[off + 24:off + 24 + size]
            if flags & 0x40000:
                data = zlib.decompress(data[4:])
            for st, d in subrecords(data):
                if st == b"XLCN" and len(d) >= 4:
                    worlds[pl.runtime_id(fid)] = pl.runtime_id(struct.unpack_from("<I", d, 0)[0])
        if typ in (b"SCEN", b"PACK"):
            data = b[off + 24:off + 24 + size]
            if flags & 0x40000:
                data = zlib.decompress(data[4:])
            (out if typ == b"SCEN" else packs)[pl.runtime_id(fid)] = (pl, data)
        off += 24 + size


def export(order, data_dir, packs=None, worlds=None):
    scenes, packs = {}, ({} if packs is None else packs)
    for i, name in enumerate(order):
        pl = Plugin(Path(data_dir) / name, i, order)
        walk(pl, pl.records_off, len(pl.buf), scenes, packs, worlds)
    return scenes


def world_lines(worlds):
    """`WL <worldspace> <location>` lines: each worldspace's own location (WRLD XLCN), in form order."""
    return [f"WL {w:08X} {loc:08X}" for w, loc in sorted(worlds.items()) if loc]


class _Ids:
    """(the package's script properties are skipped, not kept: their form ids need no remapping)"""
    def runtime_id(self, fid):
        return fid


def parse_package_vmad(d, pl=None, scripts=None):
    """PACK VMAD: the scripts (appended to `scripts` when given; form ids remapped by `pl`), then the package's fragments:
    [(when, script, function)] for flags 1 begin, 2 end, 4 change."""
    r = VR(d)
    version, fmt = r.i16(), r.i16()
    sc = vmad_scripts(r, pl or _Ids(), version, fmt)
    if scripts is not None:
        scripts.extend(sc)
    out = []
    if r.p >= len(d):
        return out
    r.i8()
    flags = r.u8()
    r.wstr()
    for bit, name in ((1, "begin"), (2, "end"), (4, "change")):
        if flags & bit:
            r.i8()
            out.append((name, r.wstr(), r.wstr()))
    return out


def package_fragments(packs):
    """Every package with fragments: [(form, owner quest or 0, [(when, script, function)], its VMAD scripts)], in form order."""
    out = []
    for form in sorted(packs):
        pl, data = packs[form]
        vmad, quest = None, 0
        for st, d in subrecords(data):
            if st == b"VMAD":
                vmad = d
            elif st == b"QNAM" and len(d) >= 4:
                q = struct.unpack_from("<I", d)[0]
                quest = pl.runtime_id(q) if q else 0
        if not vmad:
            continue
        scripts = []
        try:
            frags = [f for f in parse_package_vmad(vmad, pl, scripts) if f[1] and f[2]]
        except Exception:
            continue
        if frags:
            out.append((form, quest, frags, scripts))
    return out


def package_lines(packs):
    """`PF` lines: every package fragment with the package's owner quest (QNAM), in form order; after each package's, its VMAD
    scripts' properties (`FP`)."""
    out = []
    for form, quest, frags, scripts in package_fragments(packs):
        out += [f"PF {form:08X} {when} {script} {function} quest={f'{quest:08X}' if quest else '-'}" for when, script, function in frags]
        out += prop_lines(f"{form:08X}", scripts)
    return out


def lines(order, scenes):
    out = [f"O {i} {n}" for i, n in enumerate(order)]
    for form in sorted(scenes):
        pl, data = scenes[form]
        s = parse_scene(pl, data)
        f = f"{form:08X}"
        out.append(f"S {f} {s['edid'] or '-'} quest={s['quest'] or '-'} flags={s['flags']:X}")
        conds = raw_conditions(pl, data)
        for (where, phase), c in conds:
            if where == "scene":
                out.append(f"SC {f} {c}")
        for p in s["phases"]:
            out.append(f"SP {f} {p['index']} {p['name'] or '-'}")
            for (where, phase), c in conds:
                if phase == p["index"]:
                    out.append(f"{'SPS' if where == 'start' else 'SPE'} {f} {phase} {c}")
        for i, a in enumerate(s["actions"]):
            pk = ",".join(a["packages"]) or "-"
            sec = f"{a['seconds']:g}" if a["seconds"] is not None else "-"
            out.append(f"SA {f} {i} {a['type']} alias={a['alias']} phases={a['start']}-{a['end']} flags={a['flags']:X} "
                       f"topic={a['topic'] or '-'} seconds={sec} packages={pk} id={a['index']}")
        for i, a in enumerate(s["actors"]):
            out.append(f"SX {f} {i} alias={a['alias']} flags={a.get('flags', 0):X} behaviour={a.get('behaviour', 0):X}")
        if s["vmad"]:
            try:
                v = parse_scene_vmad(pl, s["vmad"])
            except Exception:
                v = {"fragments": []}
            for fr in v["fragments"]:
                out.append(f"SF {f} {fr['when']} {fr['phase']} {fr['script'] or '-'} {fr['function'] or '-'}")
            out += prop_lines(f, v.get("scripts", []))
    return out


def prop_lines(form, scripts):
    """`FP` lines: the VMAD scripts' properties of scene or package `form` (hex), in the record's order."""
    return [f"FP {form} {sc['name']} {name} {bind_value(p)}" for sc in scripts for name, p in sc["props"].items()
            if sc["name"] and name and " " not in sc["name"] + name]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("data")
    ap.add_argument("--out", required=True)
    ap.add_argument("--plugins", default=DEFAULT_PLUGINS)
    a = ap.parse_args()
    order = [n for n in a.plugins.split(",") if (Path(a.data) / n).exists()]
    packs, worlds = {}, {}
    scenes = export(order, a.data, packs, worlds)
    sl, pl = lines(order, scenes), package_lines(packs)
    Path(a.out).write_text("\n".join(sl + pl + world_lines(worlds)) + "\n")
    fp = lambda ls: sum(1 for x in ls if x.startswith("FP "))
    print(f"{len(scenes)} scenes ({fp(sl)} fragment script properties), {len(pl) - fp(pl)} package fragments "
          f"({fp(pl)} properties) -> {a.out}")


if __name__ == "__main__":
    main()
