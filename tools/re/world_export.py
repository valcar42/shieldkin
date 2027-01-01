#!/usr/bin/env python3
"""Export the world data the server's Papyrus runtime needs (docs/design/world-model.md): placed
references (base object, cell, linked refs), cells (location, worldspace), keywords, form lists, global
starting values, NPC level/race/crime faction, and every form's record type (for casts).

Generated on the player's/server's machine from their own game files; never committed.
  world_export.py <Data dir> --out world.txt [--plugins Skyrim.esm,Update.esm,...]

Line format (hex form ids):
  T <form> <TYPE>                      record type of every form
  R <ref> <base> <cell> <x> <y> <z> <rx> <ry> <rz> [<kw>:<ref> ...]   placed reference, position, linked refs
  C <cell> <location|0> <worldspace|0> <interior 0|1> <grid x> <grid y> <persistent 0|1>
                                       (an exterior cell without a grid (XCLC) is its worldspace's persistent cell)
  L <location> <parent location|0>
  RT <ref> <location ref type>         (XLRT) what role a reference plays in its location (boss, door...)
  NF <npc> <faction>:<rank>,...        an NPC's factions (SNAM)
  K <form> <kw>,<kw>,...               keywords (KWDA)
  N <npc> <level> <race|0> <crimefaction|0> <flags> <voice|0> <template|0> <template flags>
                                       (ACBS flags: 0x1 female, 0x2 essential, 0x20 unique, 0x800 protected;
                                        template flags: 0x1 traits (race, sex, voice) come from the template)
  NX <npc> <calc min> <calc max> <aggression> <confidence> <energy> <morality>
                                       the NPC's level calc bounds (ACBS) and AI data (AIDT bytes 0..3); confidence 0 cowardly
                                       .. 4 foolhardy
  RC <race> <flags>                    race flags (RACE DATA: 0x4 child)
  RL <npc> <npc> <rank> <association>  relationship (RELA; rank 4 lover .. 0 acquaintance .. -4 archnemesis)
  AT <association> <flags> <edid>      association type (ASTP: 0x1 family)
  FR <faction> <other>:<reaction>,...  faction relations (XNAM; reaction 0 neutral, 1 enemy, 2 ally, 3 friend)
  V <form> <gold value>                an item's base value
  SP <npc> <spell>,<spell>,...         an NPC's spells and shouts (SPLO)
  SQ <scene> <quest>                   the quest a scene belongs to (SCEN PNAM)
  OW <ref|cell> <owner>                owner (XOWN): an NPC or a faction
  O <index> <plugin>                   the load order the form ids were resolved with (high byte = index)
  F <list> <form>,<form>,...           form list (FLST)
  G <global> <value>
  S <form> <script>                    a script attached to a reference or base object (VMAD)
  P <form> <script> <prop> <value>     its property value (same value syntax as the quest bindings)
  FV <faction> <start hour> <end hour> <radius> <vendor list> <vendor chest> <location type> <location value>
                                       a faction's vendor data (VENV hours and radius, VEND buy/sell list, VENC chest, PLVD location)
  FVC <faction> <ctda hex>             one of its vendor conditions (the 32 CTDA bytes, form ids in load order)
  RS <race> <spell>,<spell>,...        a race's spells and abilities (RACE SPLO)
  XP <ref> <bx> <by> <bz> <type> <scale>
                                       a primitive (XPRM): the box's bounds (HALF extents, game units), its type (1 box, 2 sphere, 3
                                       plane) and the reference's scale (XSCL, 1 if none): trigger volumes
  LG <ligh> <radius> <r> <g> <b> <flags> <fade>   a light's record (LIGH DATA radius, colour, flags; FNAM fade)
  XR <ref> <radius>                    a placed light's radius offset (XRDS)
  XL <ref> <fade offset>               a placed light's fade offset (XLIG +4)
  CL <cell> <ar> <ag> <ab> <dr> <dg> <db> <dir fade> <template|0> <inherit flags>   an interior's lighting (XCLL
                                       ambient and directional colours, directional fade, inherit flags; LTMP template)
  LT <lgtm> <ar> <ag> <ab> <dr> <dg> <db> <dir fade>   a lighting template (LGTM DATA)
  NB <npc> <x1> <y1> <z1> <x2> <y2> <z2> <height>   an NPC's bounds (OBND) and height (NAM6; x its race's height x
                                       the reference's scale = the actor's scale)
  RH <race> <male height> <female height>   a race's heights (RACE DATA +16, +20)
  XS <ref> <scale>                     a placed reference's scale (XSCL)
  FM <furn> <mnam>                     a furniture's MNAM (marker and flag bits: 0x40000000 can sit, 0x80000000 can sleep)
  NS <npc> <skill values x18> <skill offsets x18>   an NPC's skills (DNAM; order OneHanded .. Enchanting, Sneak is the
                                       10th); with ACBS flag 0x10 (auto-calc) the class and level decide instead
  D <ref>                              a placed reference that starts disabled (record flag 0x800, "Initially Disabled")
  XA <ref> <parent>                    an activate parent (XAPR): activating <parent> activates <ref> (a lever's gate); one line each
  XE <ref> <parent> <flags>            an enable parent (XESP): <ref>'s enabled state follows <parent>'s (flags 0x1: the opposite of it;
                                       0x2: pop in); one per reference (mq-run round 100: Skuldafn's Nahkriin follows MQ303SetStage160)
"""
import argparse, struct, zlib
from pathlib import Path

from quest_catalog import VR, Plugin, bind_value, subrecords, vmad_scripts
from package_export import remap_ctda

KEYWORDED = {b"NPC_", b"ARMO", b"WEAP", b"LCTN", b"ACTI", b"MISC", b"BOOK", b"ALCH", b"INGR", b"KEYM", b"FURN",
             b"FLOR", b"CONT", b"DOOR", b"RACE", b"SPEL", b"MGEF", b"ENCH", b"AMMO", b"SCRL", b"SLGM", b"TREE", b"LIGH"}
# Where an item's gold value sits: (subrecord, byte offset).
VALUE_AT = {b"WEAP": (b"DATA", 0), b"ARMO": (b"DATA", 0), b"MISC": (b"DATA", 0), b"KEYM": (b"DATA", 0), b"SLGM": (b"DATA", 0),
            b"SCRL": (b"DATA", 0), b"BOOK": (b"DATA", 8), b"AMMO": (b"DATA", 12), b"ALCH": (b"ENIT", 0), b"INGR": (b"ENIT", 0)}


def export(order, data_dir, *, starts_dead=None):
    types, refs, cells, keywords, npcs, lists, globs, scripts, locs = {}, {}, {}, {}, {}, {}, {}, {}, {}
    reftypes, factions = {}, {}
    races, rels, assocs, frels, values, spells, scenes, owners = {}, {}, {}, {}, {}, {}, {}, {}
    disabled = set()
    act_parents = {}
    en_parents = {}   # ref -> (enable parent, XESP flags)
    prims = {}
    vendors, vendor_conds, race_spells = {}, {}, {}
    lighs, ref_light, cell_light, templates = {}, {}, {}, {}
    skills = {}
    nb, race_h = {}, {}
    furn_mnam = {}
    FURN_KEYWORD.clear()
    MARKER_KEYWORD.clear()
    for i, name in enumerate(order):
        path = Path(data_dir) / name
        if not path.exists():
            continue
        pl = Plugin(path, i, order)
        rid = pl.runtime_id
        u32 = lambda d, o=0: struct.unpack_from("<I", d, o)[0]

        def walk(off, end, cell, world):
            b = pl.buf
            while off < end:
                typ, size = b[off:off + 4], u32(b, off + 4)
                if typ == b"GRUP":
                    label, gtype = u32(b, off + 8), struct.unpack_from("<i", b, off + 12)[0]
                    c, w = cell, world
                    if gtype in (6, 8, 9, 10):  # cell children: the label is the cell
                        c = rid(label)
                    elif gtype == 1:            # world children: the label is the worldspace
                        w = rid(label)
                    walk(off + 24, off + size, c, w)
                    off += size
                    continue
                flags, fid = u32(b, off + 8), u32(b, off + 12)
                if starts_dead is not None:
                    # Header-only pass. 0x200 is Starts Dead on ACHR only. The
                    # winning plugin may delete the actor or clear the flag.
                    if typ == b"ACHR":
                        form = rid(fid)
                        if flags & 0x200 and not flags & 0x20:
                            starts_dead.add(form)
                        else:
                            starts_dead.discard(form)
                    off += 24 + size
                    continue
                data = b[off + 24:off + 24 + size]
                off += 24 + size
                if flags & 0x40000:
                    data = zlib.decompress(data[4:])
                form = rid(fid)
                types[form] = typ.decode("latin1")
                if typ not in (b"QUST", b"INFO", b"SCEN", b"PACK", b"PERK"):  # those carry fragments (quest_catalog)
                    for st, d in subrecords(data):
                        if st == b"VMAD":
                            try:
                                r = VR(d)
                                version, fmt = r.i16(), r.i16()
                                scripts[form] = vmad_scripts(r, pl, version, fmt)
                            except Exception:
                                pass
                            break
                if typ == b"COLL":   # (a collision layer: its index, name and the layers it collides with; mq-run round 416)
                    rec = dict(subrecords(data))
                    if b"BNAM" in rec:
                        cn = rec.get(b"CNAM", b"")
                        COLL[form] = (u32(rec[b"BNAM"]), rec.get(b"EDID", b"").rstrip(b"\0").decode("latin1"), {rid(u32(cn, k)) for k in range(0, len(cn) - 3, 4)})
                if typ in (b"REFR", b"ACHR"):
                    if flags & 0x800:   # Initially Disabled (a later plugin's override decides: the last record wins)
                        disabled.add(form)
                    else:
                        disabled.discard(form)
                    base, links, pos = 0, [], (0.0,) * 6
                    PATROL_IDLE.pop(form, None)   # (a later plugin's override decides)
                    act_parents.pop(form, None)   # (a later plugin's override decides: the last record wins)
                    en_parents.pop(form, None)
                    REF_LAYER.pop(form, None)
                    for st, d in subrecords(data):
                        if st == b"XTRI" and len(d) >= 4:   # (a primitive's collision layer: the COLL record's index)
                            REF_LAYER[form] = u32(d)

                        if st == b"NAME":
                            base = rid(u32(d))
                        elif st == b"XAPR" and len(d) >= 4:  # (activating that reference activates this one: a lever's gates)
                            act_parents.setdefault(form, []).append(rid(u32(d)))
                        elif st == b"XESP" and len(d) >= 5:  # (its enabled state follows that reference's: flag 0x1 the opposite)
                            en_parents[form] = (rid(u32(d)), d[4])
                        elif st == b"XLKR" and len(d) >= 8:  # (a linked reference: keyword, reference; the exporter read "LNKR" until 2026-11-04, so no link was ever exported)
                            links.append((rid(u32(d)), rid(u32(d, 4))))
                        elif st == b"DATA" and len(d) >= 24:
                            pos = struct.unpack_from("<6f", d, 0)
                        elif st == b"XPRD" and len(d) >= 4:  # (patrol data: the idle time at this node, seconds; mq-run round 369)
                            PATROL_IDLE[form] = struct.unpack_from("<f", d, 0)[0]
                        elif st == b"XLRT":
                            reftypes[form] = [rid(u32(d, k)) for k in range(0, len(d) - 3, 4)]
                        elif st == b"XOWN":
                            owners[form] = rid(u32(d))
                        elif st == b"XPRM" and len(d) >= 32:
                            prims[form] = list(struct.unpack_from("<3f", d, 0)) + [u32(d, 28)] + [prims.get(form, [0, 0, 0, 0, 1.0])[4]]
                        elif st == b"XSCL" and len(d) >= 4:
                            prims.setdefault(form, [0.0, 0.0, 0.0, 0, 1.0])[4] = struct.unpack_from("<f", d, 0)[0]
                            ref_light.setdefault(form, {})["scale"] = struct.unpack_from("<f", d, 0)[0]
                        elif st == b"XRDS" and len(d) >= 4:
                            ref_light.setdefault(form, {})["xrds"] = struct.unpack_from("<f", d, 0)[0]
                        elif st == b"XLIG" and len(d) >= 8:
                            ref_light.setdefault(form, {})["fade"] = struct.unpack_from("<f", d, 4)[0]
                    refs[form] = (base, cell, links, pos)
                elif typ == b"CELL":
                    loc, interior, grid = 0, 0, None
                    for st, d in subrecords(data):
                        if st == b"XLCN":
                            loc = rid(u32(d))
                        elif st == b"DATA" and len(d) >= 1:
                            interior = d[0] & 1
                        elif st == b"XCLC" and len(d) >= 8:
                            grid = struct.unpack_from("<ii", d, 0)
                        elif st == b"XOWN":
                            owners[form] = rid(u32(d))
                        elif st == b"XCLL" and len(d) >= 32:
                            amb, dif = d[0:3], d[4:7]
                            fade = struct.unpack_from("<f", d, 28)[0]
                            inherit = u32(d, 88) if len(d) >= 92 else 0
                            cell_light[form] = [tuple(amb), tuple(dif), fade, cell_light.get(form, [0] * 5)[3] if form in cell_light else 0, inherit]
                        elif st == b"LTMP" and len(d) >= 4:
                            cell_light.setdefault(form, [(0, 0, 0), (0, 0, 0), 0.0, 0, 0])[3] = rid(u32(d))
                    cells[form] = (loc, world, interior, grid)
                elif typ == b"LIGH":
                    radius, color, lflags, fade = 0, (0, 0, 0), 0, 1.0
                    for st, d in subrecords(data):
                        if st == b"DATA" and len(d) >= 16:
                            radius, color, lflags = u32(d, 4), tuple(d[8:11]), u32(d, 12)
                        elif st == b"FNAM" and len(d) >= 4:
                            fade = struct.unpack_from("<f", d, 0)[0]
                    lighs[form] = (radius, color, lflags, fade)
                elif typ == b"LGTM":
                    for st, d in subrecords(data):
                        if st == b"DATA" and len(d) >= 32:
                            templates[form] = (tuple(d[0:3]), tuple(d[4:7]), struct.unpack_from("<f", d, 28)[0])
                elif typ == b"FURN":
                    marker = 0
                    for st, d in subrecords(data):
                        if st == b"ENAM" and len(d) >= 4:
                            marker = u32(d)  # (r1032) the marker the next FNMK is of (0x14022AC40)
                        elif st == b"FNMK" and len(d) >= 4 and u32(d):
                            MARKER_KEYWORD[(form, marker)] = rid(u32(d))
                        if st == b"MNAM" and len(d) >= 4:
                            furn_mnam[form] = u32(d)
                        elif st == b"KNAM" and len(d) >= 4 and u32(d):
                            FURN_KEYWORD[form] = rid(u32(d))
                elif typ == b"LCTN":
                    for st, d in subrecords(data):
                        if st == b"PNAM":
                            locs[form] = rid(u32(d))
                elif typ == b"FLST":
                    lists[form] = [rid(u32(d)) for st, d in subrecords(data) if st == b"LNAM"]
                elif typ == b"GLOB":
                    for st, d in subrecords(data):
                        if st == b"FLTV":
                            globs[form] = struct.unpack_from("<f", d, 0)[0]
                elif typ == b"SCEN":
                    for st, d in subrecords(data):
                        if st == b"PNAM":
                            scenes[form] = rid(u32(d))
                elif typ == b"RELA":  # DATA: npc, npc, rank (u16: 0 lover .. 8 archnemesis), unknown, flags, association
                    for st, d in subrecords(data):
                        if st == b"DATA" and len(d) >= 16:
                            rels[form] = (rid(u32(d)), rid(u32(d, 4)), 4 - struct.unpack_from("<H", d, 8)[0], rid(u32(d, 12)))
                elif typ == b"ASTP":
                    edid, aflags = "-", 0
                    for st, d in subrecords(data):
                        if st == b"EDID":
                            edid = d.rstrip(b"\0").decode("latin1") or "-"
                        elif st == b"DATA" and len(d) >= 4:
                            aflags = u32(d)
                    assocs[form] = (aflags, edid)
                elif typ == b"FACT":  # XNAM: other faction, modifier, group combat reaction
                    xs = [(rid(u32(d)), u32(d, 8)) for st, d in subrecords(data) if st == b"XNAM" and len(d) >= 12]
                    if xs:
                        frels[form] = xs
                    venv = vend = venc = plvd = None
                    for st, d in subrecords(data):
                        if st == b"VENV" and len(d) >= 8:
                            venv = struct.unpack_from("<HHI", d, 0)
                        elif st == b"VEND" and len(d) >= 4:
                            vend = rid(u32(d))
                        elif st == b"VENC" and len(d) >= 4:
                            venc = rid(u32(d))
                        elif st == b"PLVD" and len(d) >= 8:
                            plvd = (u32(d), pl.runtime_param(u32(d, 4)) if u32(d) in (0, 1, 4, 6, 8, 9) else u32(d, 4))
                        elif st == b"CTDA":
                            vendor_conds.setdefault(form, []).append(remap_ctda(d, pl))
                    if venv is not None:
                        vendors[form] = (venv, vend or 0, venc or 0, plvd or (-1, 0))
                if typ in VALUE_AT:
                    sub, at = VALUE_AT[typ]
                    for st, d in subrecords(data):
                        if st == sub and len(d) >= at + 4:
                            values[form] = struct.unpack_from("<i", d, at)[0]
                            break
                if typ in KEYWORDED:
                    kws, level, race, crime, npcflags, voice, tmpl, tflags = [], 0, 0, 0, 0, 0, 0, 0
                    calc_min, calc_max, aidt = 0, 0, None
                    for st, d in subrecords(data):
                        if st == b"KWDA":
                            kws = [rid(u32(d, k)) for k in range(0, len(d) - 3, 4)]
                        elif typ == b"NPC_" and st == b"ACBS" and len(d) >= 10:
                            npcflags = u32(d)
                            level = struct.unpack_from("<h", d, 8)[0]
                            if len(d) >= 14:
                                calc_min, calc_max = struct.unpack_from("<HH", d, 10)
                            if len(d) >= 20:
                                tflags = struct.unpack_from("<H", d, 18)[0]
                        elif typ == b"NPC_" and st == b"AIDT" and len(d) >= 4:
                            aidt = tuple(d[:4])  # aggression, confidence, energy level, morality
                        elif typ == b"NPC_" and st == b"RNAM":
                            race = rid(u32(d))
                        elif typ == b"NPC_" and st == b"CRIF":
                            crime = rid(u32(d))
                        elif typ == b"NPC_" and st == b"VTCK":
                            voice = rid(u32(d))
                        elif typ == b"NPC_" and st == b"TPLT":
                            tmpl = rid(u32(d))
                        elif typ == b"NPC_" and st == b"SPLO":
                            spells.setdefault(form, []).append(rid(u32(d)))
                        elif typ == b"NPC_" and st == b"DNAM" and len(d) >= 36:
                            skills[form] = (tuple(d[0:18]), tuple(d[18:36]))
                        elif typ == b"NPC_" and st == b"SNAM" and len(d) >= 5:
                            factions.setdefault(form, []).append((rid(u32(d)), struct.unpack_from("<b", d, 4)[0]))
                        elif typ == b"RACE" and st == b"SPLO":
                            race_spells.setdefault(form, []).append(rid(u32(d)))
                        elif typ == b"RACE" and st == b"DATA" and len(d) >= 36:  # skill boosts, heights, weights, then flags
                            races[form] = u32(d, 32)
                            race_h[form] = struct.unpack_from("<ff", d, 16)
                        elif typ == b"NPC_" and st == b"OBND" and len(d) >= 12:
                            nb.setdefault(form, [0, 0, 0, 0, 0, 0, 1.0])[:6] = struct.unpack_from("<6h", d, 0)
                        elif typ == b"NPC_" and st == b"NAM6" and len(d) >= 4:
                            nb.setdefault(form, [0, 0, 0, 0, 0, 0, 1.0])[6] = struct.unpack_from("<f", d, 0)[0]
                    if kws:
                        keywords[form] = kws
                    if typ == b"NPC_":
                        npcs[form] = (level, race, crime, npcflags, voice, tmpl, tflags, calc_min, calc_max, aidt)

        walk(pl.records_off, len(pl.buf), 0, 0)
    return (types, refs, cells, keywords, npcs, lists, globs, scripts, locs, reftypes, factions, races, rels, assocs, frels, values,
            spells, scenes, owners, order, disabled, prims, (lighs, ref_light, cell_light, templates, skills, nb, race_h, furn_mnam), (vendors, vendor_conds, race_spells), act_parents, en_parents)


def write(exported, out):
    (types, refs, cells, keywords, npcs, lists, globs, scripts, locs, reftypes, factions, races, rels, assocs, frels, values,
     spells, scenes, owners, order, disabled, prims, lights, vend, act_parents, en_parents) = exported
    lighs, ref_light, cell_light, templates, skills, nb, race_h, furn_mnam = lights
    vendors, vendor_conds, race_spells = vend
    h = lambda v: f"{v:08X}"
    with open(out, "w") as f:
        for i, name in enumerate(order):
            f.write(f"O {i} {name}\n")
        for form, t in types.items():
            f.write(f"T {h(form)} {t}\n")
        for ref, (base, cell, links, pos) in refs.items():
            f.write(f"R {h(ref)} {h(base)} {h(cell)} " + " ".join(f"{v:.1f}" if k < 3 else f"{v:.4f}" for k, v in enumerate(pos))
                    + "".join(f" {h(k)}:{h(r)}" for k, r in links) + "\n")
        for cell, (loc, world, interior, grid) in cells.items():
            gx, gy = grid or (0, 0)
            f.write(f"C {h(cell)} {h(loc)} {h(world)} {interior} {gx} {gy} {int(not interior and grid is None)}\n")
        for loc, parent in locs.items():
            f.write(f"L {h(loc)} {h(parent)}\n")
        for ref in sorted(disabled):
            f.write(f"D {h(ref)}\n")
        for ref in sorted(act_parents):
            for parent in act_parents[ref]:
                f.write(f"XA {h(ref)} {h(parent)}\n")
        for ref in sorted(en_parents):
            f.write(f"XE {h(ref)} {h(en_parents[ref][0])} {en_parents[ref][1]}\n")
        for ref, (bx, by, bz, ptype, scale) in prims.items():
            f.write(f"XP {h(ref)} {bx:.2f} {by:.2f} {bz:.2f} {ptype} {scale:.4f}\n")
        for form, (radius, color, lflags, fade) in lighs.items():
            f.write(f"LG {h(form)} {radius} {color[0]} {color[1]} {color[2]} {lflags} {fade:.4f}\n")
        for ref, x in ref_light.items():
            if "xrds" in x:
                f.write(f"XR {h(ref)} {x['xrds']:.4f}\n")
            if "fade" in x:
                f.write(f"XL {h(ref)} {x['fade']:.4f}\n")
            if "scale" in x:
                f.write(f"XS {h(ref)} {x['scale']:.4f}\n")
        for npc, b in nb.items():
            f.write(f"NB {h(npc)} " + " ".join(str(v) for v in b[:6]) + f" {b[6]:.4f}\n")
        for furn, mn in furn_mnam.items():
            f.write(f"FM {h(furn)} {mn}\n")
        for race, (m, fe) in race_h.items():
            f.write(f"RH {h(race)} {m:.4f} {fe:.4f}\n")
        for cell, (amb, dif, fade, tmpl, inherit) in cell_light.items():
            f.write(f"CL {h(cell)} {amb[0]} {amb[1]} {amb[2]} {dif[0]} {dif[1]} {dif[2]} {fade:.4f} {h(tmpl)} {inherit}\n")
        for npc, (vals, offs) in skills.items():
            f.write(f"NS {h(npc)} " + " ".join(map(str, vals)) + " " + " ".join(map(str, offs)) + "\n")
        for form, (amb, dif, fade) in templates.items():
            f.write(f"LT {h(form)} {amb[0]} {amb[1]} {amb[2]} {dif[0]} {dif[1]} {dif[2]} {fade:.4f}\n")
        for ref, rts in reftypes.items():
            f.write(f"RT {h(ref)} {','.join(map(h, rts))}\n")
        for npc, fs in factions.items():
            f.write(f"NF {h(npc)} {','.join(f'{h(fa)}:{r}' for fa, r in fs)}\n")
        for form, kws in keywords.items():
            f.write(f"K {h(form)} {','.join(map(h, kws))}\n")
        for npc, (level, race, crime, flags, voice, tmpl, tflags, calc_min, calc_max, aidt) in npcs.items():
            f.write(f"N {h(npc)} {level} {h(race)} {h(crime)} {flags} {h(voice)} {h(tmpl)} {tflags}\n")
            if aidt is not None:
                f.write(f"NX {h(npc)} {calc_min} {calc_max} {aidt[0]} {aidt[1]} {aidt[2]} {aidt[3]}\n")
        for race, flags in races.items():
            f.write(f"RC {h(race)} {flags}\n")
        for a, b, rank, assoc in rels.values():
            f.write(f"RL {h(a)} {h(b)} {rank} {h(assoc)}\n")
        for assoc, (flags, edid) in assocs.items():
            f.write(f"AT {h(assoc)} {flags} {edid}\n")
        for fac, xs in frels.items():
            f.write(f"FR {h(fac)} {','.join(f'{h(o)}:{r}' for o, r in xs)}\n")
        for fac, ((start, end, radius), vend, venc, (lt, lv)) in vendors.items():
            f.write(f"FV {h(fac)} {start} {end} {radius} {h(vend)} {h(venc)} {lt} {h(lv)}\n")
            for c in vendor_conds.get(fac, []):
                f.write(f"FVC {h(fac)} {c}\n")
        for race, sps in race_spells.items():
            f.write(f"RS {h(race)} {','.join(map(h, sps))}\n")
        for form, v in values.items():
            f.write(f"V {h(form)} {v}\n")
        for npc, sps in spells.items():
            f.write(f"SP {h(npc)} {','.join(map(h, sps))}\n")
        for scene, quest in scenes.items():
            f.write(f"SQ {h(scene)} {h(quest)}\n")
        for form, owner in owners.items():
            f.write(f"OW {h(form)} {h(owner)}\n")
        for lst, forms in lists.items():
            f.write(f"F {h(lst)} {','.join(map(h, forms))}\n")
        for g, v in globs.items():
            f.write(f"G {h(g)} {v}\n")
        for form, scs in scripts.items():
            for sc in scs:
                f.write(f"S {h(form)} {sc['name']}\n")
                for name, p in sc["props"].items():
                    f.write(f"P {h(form)} {sc['name']} {name} {bind_value(p)}\n")
    print(f"{len(types)} forms, {len(refs)} placed refs, {len(cells)} cells, {len(keywords)} keyworded forms, "
          f"{len(npcs)} NPCs, {len(lists)} form lists, {len(globs)} globals, {len(scripts)} scripted forms, "
          f"{len(rels)} relationships, {len(frels)} factions with relations -> {out}")


# (mq-run round 369) reference -> its patrol idle time (REFR XPRD, seconds), filled by `export`; written as `PI <ref> <seconds>` lines
# (sk-sim worlddata.rs `patrol_idle`). A module table, not a new member of `export`'s tuple: its users index that by position.
# (r1007) furniture base -> its interaction keyword (KNAM), filled by `export`, written by --fm-only
FURN_KEYWORD = {}
# (r1032) (furniture base, marker) -> the keyword an actor must have to be given that marker (ENAM <marker>, FNMK <keyword>; the engine's
# 0x14022B880, read by its marker pick 0x1402BB3C0). A record of a form version under 37 keeps it in KNAM instead (0x14022AC40): not read here.
MARKER_KEYWORD = {}
PATROL_IDLE = {}


COLL = {}        # collision layer form -> (index, editor id, {the layers it collides with})
REF_LAYER = {}   # reference -> its primitive's collision layer index (XTRI)


def write_layers(f):
    """The `CL <index> <name> <collides with the character controller 0|1>` and `XT <ref> <index>` lines (barriers.py build's layer
    file, mq-run round 416): a CollisionMarker on a layer no body collides with (L_NAVCUT: its COLL lists nothing) is not a wall."""
    cc = {form for form, (_i, name, _c) in COLL.items() if name == "L_CHARCONTROLLER"}
    for form, (i, name, hits) in sorted(COLL.items(), key=lambda kv: kv[1][0]):
        f.write(f"CL {i} {name} {int(bool(hits & cc) or any(form in COLL[c][2] for c in cc))}\n")
    for ref in sorted(REF_LAYER):
        f.write(f"XT {ref:08X} {REF_LAYER[ref]}\n")


def write_furn_mnam(f, furn_mnam):
    """(r722) The `FM <furniture> <MNAM>` lines alone, as `write` puts them in world.txt: --fm-only's furn_mnam.txt, which the gym
    extracts beside each build's activate_parents.txt and the server's interiors read (r722; SK_FURN_MNAM productionized by r760).
    (r1007) Then each furniture's interaction keyword (KNAM: only an actor with it may use the furniture, docs/re/AI.md 1.3), after an
    `FKV 1` line that says this export read KNAM. In this file only: world.txt's bytes are the data guard's."""
    for furn in sorted(furn_mnam):
        f.write(f"FM {furn:08X} {furn_mnam[furn]}\n")
    f.write("FKV 1\n")
    for furn in sorted(FURN_KEYWORD):
        f.write(f"FK {furn:08X} {FURN_KEYWORD[furn]:08X}\n")
    f.write("MKV 1\n")  # (r1032) then each marker's keyword: MK <furniture> <marker> <keyword> (server-rs seatmarkers.rs)
    for furn, marker in sorted(MARKER_KEYWORD):
        f.write(f"MK {furn:08X} {marker} {MARKER_KEYWORD[(furn, marker)]:08X}\n")


def write_patrol_idle(f):
    """The `PI` lines, after a `PIK` line that says this export read XPRD (so a reference without a line has no idle time)."""
    f.write("PIK 1\n")
    for ref in sorted(PATROL_IDLE):
        f.write(f"PI {ref:08X} {PATROL_IDLE[ref]:.3f}\n")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("data")
    ap.add_argument("--out", required=True)
    ap.add_argument("--plugins", default="Skyrim.esm,Update.esm,Dawnguard.esm,HearthFires.esm,Dragonborn.esm,SkyrimVR.esm")
    ap.add_argument("--xa-only", action="store_true", help="write only the XA, XP, D, XE and linked R lines (the server's --activate-parents file, for a catalogue made "
                    "before them: activate parents, the trigger volumes' primitives, the references that start disabled, enable parents, linked references)")
    ap.add_argument("--pi-only", action="store_true", help="write only the PIK / PI lines (the patrol idle times, XPRD) and the linked R lines: the "
                    "server's SK_PATROL_IDLE file, for a catalogue made before them (mq-run round 369)")
    ap.add_argument("--layers-only", action="store_true", help="write only the CL / XT lines (the collision layers and each primitive's "
                    "layer, XTRI): tools/linux/barrier_layers.txt, for barriers.py build (mq-run round 416)")
    ap.add_argument("--fm-only", action="store_true", help="write only the FM lines (each furniture's MNAM: bits 0-23 its enabled markers, "
                    "the engine's 0x14022B1E0): furn_mnam.txt, which the server reads beside the activate-parents file "
                    "(r722: the shared world.txt of 2026-11-04 has none; gym.sh extracts it per build)")
    ap.add_argument("--dead-only", action="store_true", help="write starts_dead.txt (SD lines for placed actors flagged Starts Dead)")
    a = ap.parse_args()
    # Only plugins that exist get a load-order slot (see quest_catalog.py).
    order = [n for n in a.plugins.split(",") if (Path(a.data) / n).exists()]
    if a.dead_only:
        dead = set()
        export(order, a.data, starts_dead=dead)
        with open(a.out, "x") as f:
            for form in sorted(dead):
                f.write(f"SD {form:08X}\n")
        return
    exported = export(order, a.data)
    if a.layers_only:
        with open(a.out, "w") as f:
            write_layers(f)
        return
    if a.fm_only:
        with open(a.out, "x") as f:   # (never over an existing file)
            write_furn_mnam(f, exported[22][7])
        return
    if a.pi_only:
        with open(a.out, "x") as f:   # (never over an existing file)
            write_patrol_idle(f)
            for ref, (base, cell, links, pos) in exported[1].items():
                if links:
                    f.write(f"R {ref:08X} {base:08X} {cell:08X} " + " ".join(f"{v:.1f}" if k < 3 else f"{v:.4f}" for k, v in enumerate(pos))
                            + "".join(f" {k:08X}:{r:08X}" for k, r in links) + "\n")
        return
    if a.xa_only:
        act_parents, en_parents, prims = exported[-2], exported[-1], exported[21]
        with open(a.out, "w") as f:
            for ref in sorted(act_parents):
                for parent in act_parents[ref]:
                    f.write(f"XA {ref:08X} {parent:08X}\n")
            # (the trigger volumes' boxes: without them the server's story fires no trigger from the players' poses, storytrig.rs;
            # mq-run round 12: the gym's shared catalogue has none, and MQ106 20 / its ::playerInRoom_var came only from a game's report)
            for ref, (bx, by, bz, ptype, scale) in prims.items():
                f.write(f"XP {ref:08X} {bx:.2f} {by:.2f} {bz:.2f} {ptype} {scale:.4f}\n")
            # (the references that start disabled: without them every disabled trigger fired from the players' poses; mq-run round 16,
            # leg 6: MQ106's room trigger 0003FB03 at MQ106 5 set 20 and 25 before the room was rented)
            for ref in sorted(exported[20]):
                f.write(f"D {ref:08X}\n")
            # (the enable parents: without them the server never enabled what a parent's change enables in the engine; mq-run round 100,
            # MQ303SetStage160's disable enables Nahkriin, on whose 3D MQ303PortalScene's phase 0 waits)
            for ref in sorted(en_parents):
                f.write(f"XE {ref:08X} {en_parents[ref][0]:08X} {en_parents[ref][1]}\n")
            # (the linked references, as world.txt's R lines, only those that have links: the shared catalogue's world.txt predates the
            # XLKR read (2026-11-04), so every patrol on the gym's server was its start node alone; mq-run round 106, leg 11:
            # MQ206BattleScene 00044241 phase 29 waits for GetDistance(000CDA03) < 4000 on the vision's Alduin, whose Patrol 00044249 ends
            # at its start's link 000FAE85 (3684 off), and the route without the link ended at 00044246 (5664 off): six minutes stalled.
            # The server's story.rs add_links reads them from this file)
            for ref, (base, cell, links, pos) in exported[1].items():
                if links:
                    f.write(f"R {ref:08X} {base:08X} {cell:08X} " + " ".join(f"{v:.1f}" if k < 3 else f"{v:.4f}" for k, v in enumerate(pos))
                            + "".join(f" {k:08X}:{r:08X}" for k, r in links) + "\n")
        return
    write(exported, a.out)
    with open(a.out, "a") as f:
        write_patrol_idle(f)


if __name__ == "__main__":
    main()
