#!/usr/bin/env python3
"""Extract Skyrim's combat data (docs/design/combat-training.md, piece A): weapons, ammo, armour, enchantments,
spells and magic effects, projectiles, ingredients (INGR), crafting recipes (COBJ), soul gems (SLGM), misc items (MISC), keywords (KYWD),
furniture/workstations (FURN), books (BOOK), levelled spell lists (LVSP), perks (basics + entry points), actors (NPC_, CLAS, RACE, CSTY), levelled lists
(LVLN, LVLI, LVSP), game settings (GMST) and actor values (AVIF: skill use/improve rates, perk trees), with the load order's
overrides applied (a later plugin's record replaces an earlier one's, as the game does) and form ids resolved to
runtime ids (high byte = load-order index), exactly as quest_catalog.py and world_export.py do.

The output carries Bethesda's names and descriptions, so it is generated on the player's/server's machine from their
own game files and is never committed or redistributed (tools/train/combat_rules.py reads it).

  combat_export.py <Data dir> --out combat.json [--plugins Skyrim.esm,Update.esm,...] [--no-text]

JSON: {"meta": {...counts, load order, what wasn't parsed}, "gmst": {name: number}, "avif": {...}, "weap": {id: {...}},
       "ammo", "armo", "ench", "mgef", "spel", "proj", "perk", "npc", "clas", "race", "csty", "lvln", "lvli", "lvsp", "ingr", "cobj", "slgm", "misc", "kywd", "furn", "book", "expl"}.
MGEF_FLAGS is the older table (kept as flag_names); flag_set uses the UESP bits.
Ids are 8-digit upper-case hex strings (runtime ids).
"""
import argparse, json, struct, sys, zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from quest_catalog import Plugin, parse_ctda, subrecords  # noqa: E402

WANTED = (b"WEAP", b"AMMO", b"ARMO", b"ENCH", b"MGEF", b"SPEL", b"PROJ", b"PERK", b"NPC_", b"CLAS", b"RACE", b"CSTY",
          b"LVLN", b"LVLI", b"GMST", b"AVIF", b"OTFT", b"ALCH", b"SHOU",
          b"INGR", b"COBJ", b"SLGM", b"MISC", b"KYWD", b"FURN", b"BOOK", b"LVSP", b"EXPL")

# Actor value indices 0..23 are fixed by the engine; the rest of the table is taken from the AVIF records' file
# order at export time (see export()), which is how the game enumerates them.
SKILLS = ["OneHanded", "TwoHanded", "Marksman", "Block", "Smithing", "HeavyArmor", "LightArmor", "Pickpocket",
          "Lockpicking", "Sneak", "Alchemy", "Speechcraft", "Alteration", "Conjuration", "Destruction", "Illusion",
          "Restoration", "Enchanting"]  # NPC DNAM order; actor value indices 6..23
WEAPON_TYPES = {0: "hand_to_hand", 1: "sword", 2: "dagger", 3: "axe", 4: "mace", 5: "greatsword", 6: "battleaxe/warhammer",
                7: "bow", 8: "staff", 9: "crossbow"}
WEAPON_SKILL = {1: "OneHanded", 2: "OneHanded", 3: "OneHanded", 4: "OneHanded", 5: "TwoHanded", 6: "TwoHanded",
                7: "Marksman", 9: "Marksman", 0: "", 8: ""}
ARMOR_TYPES = {0: "light", 1: "heavy", 2: "clothing"}
BIPED = {0x1: "head", 0x2: "hair", 0x4: "body", 0x8: "hands", 0x10: "forearms", 0x20: "amulet", 0x40: "ring",
         0x80: "feet", 0x100: "calves", 0x200: "shield", 0x400: "tail", 0x800: "longhair", 0x1000: "circlet", 0x2000: "ears"}
DELIVERY = {0: "self", 1: "touch", 2: "aimed", 3: "target_actor", 4: "target_location"}
CASTING = {0: "constant", 1: "fire_and_forget", 2: "concentration", 3: "scroll"}
SPELL_TYPES = {0: "spell", 1: "disease", 2: "power", 3: "lesser_power", 4: "ability", 5: "poison", 10: "addiction",
               11: "voice"}
ARCHETYPES = {0: "value_modifier", 1: "script", 2: "dispel", 3: "cure_disease", 4: "absorb", 5: "dual_value_modifier",
              6: "calm", 7: "demoralize", 8: "frenzy", 9: "disarm", 10: "command_summoned", 11: "invisibility",
              12: "light", 15: "lock", 16: "open", 17: "bound_weapon", 18: "summon_creature", 19: "detect_life",
              20: "telekinesis", 21: "paralysis", 22: "reanimate", 23: "soul_trap", 24: "turn_undead", 25: "guide",
              26: "werewolf_feed", 27: "cure_paralysis", 28: "cure_addiction", 29: "cure_poison", 30: "concussion",
              31: "value_and_parts", 32: "accumulate_magnitude", 33: "stagger", 34: "peak_value_modifier",
              35: "cloak", 36: "werewolf", 37: "slow_time", 38: "rally", 39: "enhance_weapon", 40: "spawn_hazard",
              41: "etherealize", 42: "banish", 43: "spawn_scripted_ref", 44: "disguise", 45: "grab_actor",
              46: "vampire_lord"}
MGEF_FLAGS = {0x1: "hostile", 0x2: "recover", 0x4: "detrimental", 0x10: "self", 0x20: "target", 0x40: "no_duration",
              0x80: "no_magnitude", 0x100: "no_area", 0x200: "fx_persist", 0x800: "gory", 0x1000: "hide_in_ui",
              0x4000: "no_recast", 0x8000: "power_affects_magnitude", 0x10000: "power_affects_duration",
              0x40000: "painless", 0x80000: "no_hit_event", 0x100000: "no_death_dispel"}
# The real Skyrim MGEF DATA flag bits (UESP "Mod File Format/MGEF"). MGEF_FLAGS above is an older, differently-numbered
# table that is kept unchanged because other code compares flag_names; new consumers should read "flag_set".
MGEF_FLAGS_UESP = {0x1: "hostile", 0x2: "recover", 0x4: "detrimental", 0x8: "snap_to_navmesh", 0x10: "no_hit_event",
                   0x100: "dispel_with_keywords", 0x200: "no_duration", 0x400: "no_magnitude", 0x800: "no_area",
                   0x1000: "fx_persist", 0x4000: "gory_visuals", 0x8000: "hide_in_ui", 0x20000: "no_recast",
                   0x200000: "power_affects_magnitude", 0x400000: "power_affects_duration", 0x4000000: "painless",
                   0x8000000: "no_hit_effect", 0x10000000: "no_death_dispel"}
NPC_FLAGS = {0x1: "female", 0x2: "essential", 0x8: "respawn", 0x10: "auto_calc", 0x20: "unique", 0x80: "pc_level_mult",
             0x200: "calc_each_template", 0x800: "protected", 0x2000: "summonable", 0x4000: "no_bleed",
             0x10000: "bleedout_override", 0x40000: "simple_actor", 0x20000000: "ghost", 0x80000000: "invulnerable"}
TEMPLATE_FLAGS = {0x1: "traits", 0x2: "stats", 0x4: "factions", 0x8: "spells", 0x10: "ai_data", 0x20: "ai_packages",
                  0x40: "model", 0x80: "base_data", 0x100: "inventory", 0x200: "script", 0x400: "def_pack_list",
                  0x800: "attack_data", 0x1000: "keywords"}
RACE_SIZES = {0: "small", 1: "medium", 2: "large", 3: "extra_large"}
PERK_FUNCTIONS = {1: "set", 2: "add", 3: "multiply", 4: "add_range", 5: "add_av_mult", 6: "absolute", 7: "neg_absolute",
                  8: "add_leveled_list", 9: "add_activate_choice", 10: "select_spell", 11: "select_text",
                  12: "set_to_av_mult", 13: "multiply_av_mult", 14: "multiply_1_plus_av_mult", 15: "set_text"}


def flagnames(v, table):
    return [n for b, n in sorted(table.items()) if v & b]


def hid(v):
    return f"{v:08X}"


def efid_list(rid, subs):
    """Effects of an ENCH/SPEL/ALCH: EFID (mgef) then EFIT (magnitude, area, duration) and its conditions."""
    out = []
    for st, d in subs:
        if st == b"EFID" and len(d) >= 4:
            out.append({"mgef": hid(rid(struct.unpack_from("<I", d, 0)[0])), "magnitude": 0.0, "area": 0, "duration": 0})
        elif st == b"EFIT" and len(d) >= 12 and out:
            out[-1]["magnitude"], out[-1]["area"], out[-1]["duration"] = struct.unpack_from("<fII", d, 0)
    return out


def ctda_json(pl, d):
    c = parse_ctda(pl, d)
    return {"func": c["func"], "op": c["op"], "value": c["value"], "p1": c["p1"] if not isinstance(c["p1"], int) else f"{c['p1']:08X}",
            "p2": f"{c['p2']:08X}" if isinstance(c["p2"], int) else c["p2"], "run_on": c["run_on"], "or": c["or"]}


def parse_record(pl, typ, fid, data, with_text):
    rid = lambda v: pl.runtime_id(v)
    u32 = lambda d, o=0: struct.unpack_from("<I", d, o)[0]
    subs = list(subrecords(data))
    r = {"edid": ""}
    for st, d in subs:
        if st == b"EDID":
            r["edid"] = d.rstrip(b"\0").decode("latin1")
        elif st == b"FULL" and with_text and typ not in (b"GMST", b"AVIF"):
            r["name"] = pl.lstring(d)
    if typ == b"WEAP":
        for st, d in subs:
            if st == b"DATA" and len(d) >= 10:
                r["value"], r["weight"], r["damage"] = struct.unpack_from("<IfH", d, 0)
            elif st == b"DNAM" and len(d) >= 100:
                r["anim_type"] = d[0]
                r["type"] = WEAPON_TYPES.get(d[0], str(d[0]))
                r["skill"] = WEAPON_SKILL.get(d[0], "")
                r["speed"], r["reach"] = struct.unpack_from("<ff", d, 4)
                r["flags"] = struct.unpack_from("<H", d, 12)[0]
                r["min_range"], r["max_range"] = struct.unpack_from("<ff", d, 28)
                r["flags2"] = u32(d, 40)
                r["attack_anim_mult"] = struct.unpack_from("<f", d, 44)[0]
                r["skill_raw"] = struct.unpack_from("<i", d, 76)[0]
                r["resist_raw"] = struct.unpack_from("<i", d, 88)[0]
                r["stagger"] = struct.unpack_from("<f", d, 96)[0]
            elif st == b"CRDT" and len(d) >= 16:
                r["crit_damage"] = struct.unpack_from("<H", d, 0)[0]
                r["crit_mult"] = struct.unpack_from("<f", d, 4)[0]
                r["crit_flags"] = d[8]
                # (r891) Special Edition's CRDT is 24 bytes, the effect's form at +16 (+8..+15 pad); the 16-byte Legendary layout's at +12
                eo = 16 if len(d) >= 24 else 12
                r["crit_effect"] = hid(rid(u32(d, eo))) if u32(d, eo) else ""
            elif st == b"EITM" and len(d) >= 4:
                r["enchant"] = hid(rid(u32(d)))
            elif st == b"EAMT" and len(d) >= 2:
                r["enchant_amount"] = struct.unpack_from("<H", d, 0)[0]
            elif st == b"KWDA":
                r["keywords"] = [hid(rid(u32(d, k))) for k in range(0, len(d) - 3, 4)]
            elif st == b"ETYP" and len(d) >= 4:
                r["equip_type"] = hid(rid(u32(d)))
            elif st == b"CNAM" and len(d) >= 4:
                r["template"] = hid(rid(u32(d)))
    elif typ == b"AMMO":
        for st, d in subs:
            if st == b"DATA" and len(d) >= 16:
                p, fl, dmg, val = struct.unpack_from("<IIfI", d, 0)
                r.update(projectile=hid(rid(p)) if p else "", flags=fl, damage=dmg, value=val)
            elif st == b"KWDA":
                r["keywords"] = [hid(rid(u32(d, k))) for k in range(0, len(d) - 3, 4)]
    elif typ == b"ARMO":
        for st, d in subs:
            if st == b"DATA" and len(d) >= 8:
                r["value"], r["weight"] = struct.unpack_from("<if", d, 0)
            elif st == b"DNAM" and len(d) >= 4:
                r["rating"] = struct.unpack_from("<i", d, 0)[0] / 100.0
            elif st == b"BOD2" and len(d) >= 8:
                bf, at = struct.unpack_from("<II", d, 0)
                r["biped"] = bf
                r["slots"] = flagnames(bf, BIPED)
                r["armor_type"] = ARMOR_TYPES.get(at, str(at))
            elif st == b"BODT" and len(d) >= 12 and "biped" not in r:  # older form
                bf, _, at = struct.unpack_from("<III", d, 0)
                r["biped"] = bf
                r["slots"] = flagnames(bf, BIPED)
                r["armor_type"] = ARMOR_TYPES.get(at, str(at))
            elif st == b"EITM" and len(d) >= 4:
                r["enchant"] = hid(rid(u32(d)))
            elif st == b"KWDA":
                r["keywords"] = [hid(rid(u32(d, k))) for k in range(0, len(d) - 3, 4)]
            elif st == b"RNAM" and len(d) >= 4:
                r["race"] = hid(rid(u32(d)))
            elif st == b"TNAM" and len(d) >= 4:
                r["template"] = hid(rid(u32(d)))
    elif typ == b"ENCH":
        for st, d in subs:
            if st == b"ENIT" and len(d) >= 36:
                cost, fl, cast, amount, delivery, etype = struct.unpack_from("<iIIiII", d, 0)
                r.update(cost=cost, flags=fl, cast=CASTING.get(cast, str(cast)), amount=amount,
                         delivery=DELIVERY.get(delivery, str(delivery)), ench_type=etype,
                         charge_time=struct.unpack_from("<f", d, 24)[0], base=hid(rid(u32(d, 28))) if u32(d, 28) else "")
        r["effects"] = efid_list(rid, subs)
    elif typ == b"SPEL":
        for st, d in subs:
            if st == b"SPIT" and len(d) >= 36:
                cost, fl, sty, charge, cast, delivery, cdur, rng, perk = struct.unpack_from("<IIIfIIffI", d, 0)
                r.update(cost=cost, flags=fl, spell_type=SPELL_TYPES.get(sty, str(sty)), charge_time=charge,
                         cast=CASTING.get(cast, str(cast)), delivery=DELIVERY.get(delivery, str(delivery)),
                         cast_duration=cdur, range=rng, perk=hid(rid(perk)) if perk else "")
        r["effects"] = efid_list(rid, subs)
    elif typ == b"MGEF":
        for st, d in subs:
            if st == b"DATA" and len(d) >= 152:
                fl = u32(d, 0)
                r["flags"] = fl
                r["flag_names"] = flagnames(fl, MGEF_FLAGS)
                r["base_cost"] = struct.unpack_from("<f", d, 4)[0]
                r["assoc"] = hid(rid(u32(d, 8))) if u32(d, 8) else ""
                r["school_av"], r["resist_av"] = struct.unpack_from("<ii", d, 12)
                r["min_skill"] = u32(d, 40)
                r["archetype_id"] = u32(d, 64)
                r["archetype"] = ARCHETYPES.get(u32(d, 64), str(u32(d, 64)))
                r["av"] = struct.unpack_from("<i", d, 68)[0]
                r["projectile"] = hid(rid(u32(d, 72))) if u32(d, 72) else ""
                r["explosion"] = hid(rid(u32(d, 76))) if u32(d, 76) else ""
                r["cast"] = CASTING.get(u32(d, 80), str(u32(d, 80)))
                r["delivery"] = DELIVERY.get(u32(d, 84), str(u32(d, 84)))
                r["second_av"] = struct.unpack_from("<i", d, 88)[0]
                r["skill_usage_mult"] = struct.unpack_from("<f", d, 104)[0]
                r["taper_weight"], r["taper_curve"], r["taper_duration"] = (struct.unpack_from("<f", d, 28)[0],
                                                                            struct.unpack_from("<f", d, 52)[0],
                                                                            struct.unpack_from("<f", d, 56)[0])
                r["flag_set"] = flagnames(fl, MGEF_FLAGS_UESP)
                if len(d) >= 24:
                    r["counter_count"] = struct.unpack_from("<H", d, 20)[0]
                if len(d) >= 52:
                    r["spellmaking_area"] = u32(d, 44)
                    r["spellmaking_cast_time"] = struct.unpack_from("<f", d, 48)[0]
                if len(d) >= 64:
                    r["second_av_weight"] = struct.unpack_from("<f", d, 60)[0]
                if len(d) >= 116:
                    r["dual_cast_scale"] = struct.unpack_from("<f", d, 112)[0]
                if len(d) >= 128:
                    r["equip_ability"] = hid(rid(u32(d, 124))) if u32(d, 124) else ""
                if len(d) >= 136:
                    r["perk"] = hid(rid(u32(d, 132))) if u32(d, 132) else ""
                if len(d) >= 140:
                    r["casting_sound_level"] = u32(d, 136)
                if len(d) >= 148:
                    r["ai_score"], r["ai_delay"] = struct.unpack_from("<ff", d, 140)
            elif st == b"ESCE":
                r.setdefault("counters", []).extend(hid(rid(u32(d, k))) for k in range(0, len(d) - 3, 4))
            elif st == b"KWDA":
                r["keywords"] = [hid(rid(u32(d, k))) for k in range(0, len(d) - 3, 4)]
        r.setdefault("counters", [])
    elif typ == b"PROJ":
        for st, d in subs:
            if st == b"DATA" and len(d) >= 84:
                fl, ptype = struct.unpack_from("<HH", d, 0)
                r.update(flags=fl, proj_type=ptype, gravity=struct.unpack_from("<f", d, 4)[0],
                         speed=struct.unpack_from("<f", d, 8)[0], range=struct.unpack_from("<f", d, 12)[0],
                         explosion=hid(rid(u32(d, 36))) if u32(d, 36) else "",
                         impact_force=struct.unpack_from("<f", d, 52)[0],
                         collision_radius=struct.unpack_from("<f", d, 72)[0], lifetime=struct.unpack_from("<f", d, 76)[0])
                if len(d) >= 72:
                    r["cone_spread"] = struct.unpack_from("<f", d, 68)[0]
                if len(d) >= 84:
                    r["relaunch_interval"] = struct.unpack_from("<f", d, 80)[0]
    elif typ == b"EXPL":
        # DATA: light, sound 1, sound 2, impact data set, placed object, spawn projectile (form ids), force, damage, radius,
        # image space radius, vertical offset mult (floats), flags, sound level (u32), [placed object fade delay (f32),
        # stagger level (u32)]. EITM: the explosion's enchantment (its effects on what it reaches). Force is what the
        # magic area explosion hands KnockExplosion (docs/re/RAGDOLL.md 2, clamped to fMagicExplosionPowerMax).
        for st, d in subs:
            if st == b"DATA" and len(d) >= 52:
                ids = struct.unpack_from("<6I", d, 0)
                force, dmg, radius, isr, vmul = struct.unpack_from("<5f", d, 24)
                fl, lvl = struct.unpack_from("<II", d, 44)
                r.update(light=hid(rid(ids[0])) if ids[0] else "", impact_data_set=hid(rid(ids[3])) if ids[3] else "",
                         placed_object=hid(rid(ids[4])) if ids[4] else "", spawn_projectile=hid(rid(ids[5])) if ids[5] else "",
                         force=force, damage=dmg, radius=radius, is_radius=isr, vertical_offset_mult=vmul, flags=fl, sound_level=lvl)
                if len(d) >= 60:
                    r["stagger"] = u32(d, 56)
            elif st == b"EITM" and len(d) >= 4:
                r["enchantment"] = hid(rid(u32(d, 0))) if u32(d, 0) else ""
    elif typ == b"PERK":
        r.update(parse_perk(pl, subs, rid))
    elif typ == b"NPC_":
        r.update(parse_npc(pl, subs, rid))
    elif typ == b"OTFT":
        r["items"] = [hid(rid(u32(d, k))) for st, d in subs if st == b"INAM" for k in range(0, len(d) - 3, 4)]
    elif typ == b"ALCH":
        for st, d in subs:
            if st == b"DATA" and len(d) >= 4:
                r["weight"] = struct.unpack_from("<f", d, 0)[0]
            elif st == b"ENIT" and len(d) >= 8:
                r["value"], r["flags"] = struct.unpack_from("<iI", d, 0)
                r["food"] = bool(r["flags"] & 0x2)
                r["poison"] = bool(r["flags"] & 0x20000)
        r["effects"] = efid_list(rid, subs)
    elif typ == b"INGR":
        r["keywords"] = []
        for st, d in subs:
            if st == b"DATA" and len(d) >= 8:
                r["value"], r["weight"] = struct.unpack_from("<if", d, 0)
            elif st == b"ENIT" and len(d) >= 8:
                r["ingredient_value"], r["flags"] = struct.unpack_from("<iI", d, 0)
            elif st == b"KWDA":
                r["keywords"] = [hid(rid(u32(d, k))) for k in range(0, len(d) - 3, 4)]
        r["effects"] = efid_list(rid, subs)
    elif typ == b"COBJ":
        r.update(created="", count=1, workbench="", items=[], conditions=[])
        for st, d in subs:
            if st == b"CNAM" and len(d) >= 4:
                r["created"] = hid(rid(u32(d)))
            elif st == b"NAM1" and len(d) >= 2:
                r["count"] = struct.unpack_from("<H", d, 0)[0]
            elif st == b"BNAM" and len(d) >= 4:
                r["workbench"] = hid(rid(u32(d)))
            elif st == b"CNTO" and len(d) >= 8:
                r["items"].append({"item": hid(rid(u32(d))), "count": struct.unpack_from("<i", d, 4)[0]})
            elif st == b"CTDA" and len(d) >= 32:
                r["conditions"].append(ctda_json(pl, d))
    elif typ == b"SLGM":
        r.update(keywords=[], soul=0, capacity=0, linked="")
        for st, d in subs:
            if st == b"DATA" and len(d) >= 8:
                r["value"], r["weight"] = struct.unpack_from("<if", d, 0)
            elif st == b"SOUL" and d:
                r["soul"] = d[0]
            elif st == b"SLCP" and d:
                r["capacity"] = d[0]
            elif st == b"NAM0" and len(d) >= 4:
                r["linked"] = hid(rid(u32(d))) if u32(d) else ""
            elif st == b"KWDA":
                r["keywords"] = [hid(rid(u32(d, k))) for k in range(0, len(d) - 3, 4)]
    elif typ == b"MISC":
        r["keywords"] = []
        for st, d in subs:
            if st == b"DATA" and len(d) >= 8:
                r["value"], r["weight"] = struct.unpack_from("<if", d, 0)
            elif st == b"KWDA":
                r["keywords"] = [hid(rid(u32(d, k))) for k in range(0, len(d) - 3, 4)]
    elif typ == b"KYWD":
        pass  # edid only
    elif typ == b"FURN":
        r["keywords"] = []
        for st, d in subs:
            if st == b"WBDT" and len(d) >= 2:
                r["bench_type"], r["uses_skill"] = d[0], struct.unpack_from("<b", d, 1)[0]
            elif st == b"KWDA":
                r["keywords"] = [hid(rid(u32(d, k))) for k in range(0, len(d) - 3, 4)]
    elif typ == b"BOOK":
        r["keywords"] = []
        for st, d in subs:
            if st == b"DATA" and len(d) >= 16:
                fl, btype = d[0], d[1]
                tgt = u32(d, 4)
                r.update(flags=fl, book_type=btype, value=struct.unpack_from("<i", d, 8)[0],
                         weight=struct.unpack_from("<f", d, 12)[0], teaches_skill=None, teaches_spell="")
                if fl & 0x1:
                    r["teaches_skill"] = struct.unpack_from("<i", d, 4)[0]
                if fl & 0x4:
                    r["teaches_spell"] = hid(rid(tgt)) if tgt else ""
            elif st == b"KWDA":
                r["keywords"] = [hid(rid(u32(d, k))) for k in range(0, len(d) - 3, 4)]
    elif typ == b"SHOU":
        r["words"] = []
        for st, d in subs:
            if st == b"SNAM" and len(d) >= 12:
                r["words"].append({"word": hid(rid(u32(d))), "spell": hid(rid(u32(d, 4))) if u32(d, 4) else "",
                                   "recovery": struct.unpack_from("<f", d, 8)[0]})
            elif st == b"MDOB" and len(d) >= 4:
                r["menu_object"] = hid(rid(u32(d)))
    elif typ == b"CLAS":
        for st, d in subs:
            if st == b"DATA" and len(d) >= 36:
                r["teaches"] = d[4]
                r["max_training"] = d[5]
                r["skill_weights"] = dict(zip(SKILLS, d[6:24]))
                r["bleedout_default"] = struct.unpack_from("<f", d, 24)[0]
                r["voice_points"] = u32(d, 28)
                r["health_weight"], r["magicka_weight"], r["stamina_weight"], r["flags"] = d[32], d[33], d[34], d[35]
    elif typ == b"RACE":
        r.update(parse_race(pl, subs, rid))
    elif typ == b"CSTY":
        r.update(parse_csty(subs))
    elif typ in (b"LVLN", b"LVLI", b"LVSP"):
        r["entries"] = []
        for st, d in subs:
            if st == b"LVLD" and d:
                r["chance_none"] = d[0]
            elif st == b"LVLF" and d:
                r["flags"] = d[0]
            elif st == b"LVLG" and len(d) >= 4:
                r["global"] = hid(rid(u32(d)))
            elif st == b"LVLM" and d:
                r["max_count"] = d[0]
            elif st == b"LVLO" and len(d) >= 12:
                lv, ref, cnt = struct.unpack_from("<HxxIH", d, 0)
                r["entries"].append({"level": lv, "ref": hid(rid(ref)), "count": cnt})
            elif st == b"LVLO" and len(d) == 8:
                lv, cnt, ref = struct.unpack_from("<hhI", d, 0)
                r["entries"].append({"level": lv, "ref": hid(rid(ref)), "count": cnt})
    return r


def parse_atkd(subs, rid):
    """The attack data (ATKD + its ATKE event name) of a RACE or an NPC_: what the engine's melee reads per attack (docs/re/COMBAT.md):
    damage_mult (HitData x), chance (the NPC AI's pick weight), flags (1 ignore weapon, 2 bash, 4 power, 8 left hand, 0x10 rotating),
    attack_angle and strike_angle (degrees: the hit cone is |heading + attack_angle - bearing| <= strike_angle), stagger (x the weapon's),
    recovery (s before the AI may pick it again), stamina_mult (x the stamina cost)."""
    out, cur = [], None
    for st, d in subs:
        if st == b"ATKD" and len(d) >= 44:
            dm, ch, sp, fl, aa, sa, stg, at, kd, rt, sm = struct.unpack_from("<ffIIfffIfff", d, 0)
            cur = {"damage_mult": dm, "chance": ch, "spell": hid(rid(sp)) if sp else "", "flags": fl, "power": bool(fl & 4), "bash": bool(fl & 2),
                   "left": bool(fl & 8), "rotating": bool(fl & 0x10), "attack_angle": aa, "strike_angle": sa, "stagger": stg,
                   "attack_type": hid(rid(at)) if at else "", "knockdown": kd, "recovery": rt, "stamina_mult": sm, "event": ""}
            out.append(cur)
        elif st == b"ATKE" and cur is not None:
            cur["event"] = d.rstrip(b"\0").decode("latin1")
    return out


def parse_npc(pl, subs, rid):
    u32 = lambda d, o=0: struct.unpack_from("<I", d, o)[0]
    r = {"spells": [], "items": [], "perks": [], "factions": [], "keywords": []}
    atk = parse_atkd(subs, rid)
    if atk:
        r["attack_data"] = atk
    for st, d in subs:
        if st == b"OBND" and len(d) >= 12:
            r["bounds"] = list(struct.unpack_from("<6h", d, 0))   # x1 y1 z1 x2 y2 z2: the engine's actor radius is the max y x scale (docs/re/COMBAT.md)
        elif st == b"NAM6" and len(d) >= 4:
            r["height"] = struct.unpack_from("<f", d, 0)[0]       # x the race's height x the reference's scale = the actor's scale
        elif st == b"NAM7" and len(d) >= 4:
            r["weight_npc"] = struct.unpack_from("<f", d, 0)[0]
        elif st == b"ACBS" and len(d) >= 24:
            fl, mag, sta, lvl, cmin, cmax, spd, disp, tfl, hp, bleed = struct.unpack_from("<IhhHHHHhHhH", d, 0)
            pcmult = bool(fl & 0x80)
            r.update(flags=fl, flag_names=flagnames(fl, NPC_FLAGS), magicka_offset=mag, stamina_offset=sta,
                     level=(lvl / 1000.0 if pcmult else lvl), level_is_mult=pcmult, calc_min=cmin, calc_max=cmax,
                     speed_mult=spd, template_flags=tfl, template_flag_names=flagnames(tfl, TEMPLATE_FLAGS),
                     health_offset=hp, bleedout=bleed)
        elif st == b"RNAM" and len(d) >= 4:
            r["race"] = hid(rid(u32(d)))
        elif st == b"CNAM" and len(d) >= 4:
            r["class"] = hid(rid(u32(d)))
        elif st == b"TPLT" and len(d) >= 4:
            r["template"] = hid(rid(u32(d)))
        elif st == b"ZNAM" and len(d) >= 4:
            r["combat_style"] = hid(rid(u32(d)))
        elif st == b"DOFT" and len(d) >= 4:
            r["outfit"] = hid(rid(u32(d)))
        elif st == b"INAM" and len(d) >= 4:
            r["death_item"] = hid(rid(u32(d)))
        elif st == b"DNAM" and len(d) >= 44:
            r["skills"] = dict(zip(SKILLS, d[0:18]))
            r["skill_offsets"] = dict(zip(SKILLS, d[18:36]))
            r["dnam_health"], r["dnam_magicka"], r["dnam_stamina"] = struct.unpack_from("<hhh", d, 36)
        elif st == b"AIDT" and len(d) >= 8:
            r["ai"] = {"aggression": d[0], "confidence": d[1], "energy": d[2], "responsibility": d[3], "mood": d[4],
                       "assistance": d[5], "aggro_radius_behavior": d[6]}
            if len(d) >= 20:
                r["ai"]["warn_distance"], r["ai"]["warn_attack_distance"], r["ai"]["attack_distance"] = \
                    struct.unpack_from("<III", d, 8)
        elif st == b"SOFT" and len(d) >= 4:
            r["sleep_outfit"] = hid(rid(u32(d)))
        elif st == b"SPLO" and len(d) >= 4:
            r["spells"].append(hid(rid(u32(d))))
        elif st == b"CNTO" and len(d) >= 8:
            r["items"].append([hid(rid(u32(d))), struct.unpack_from("<i", d, 4)[0]])
        elif st == b"PRKR" and len(d) >= 5:
            r["perks"].append([hid(rid(u32(d))), d[4]])
        elif st == b"SNAM" and len(d) >= 5:
            r["factions"].append([hid(rid(u32(d))), struct.unpack_from("<b", d, 4)[0]])
        elif st == b"KWDA":
            r["keywords"] = [hid(rid(u32(d, k))) for k in range(0, len(d) - 3, 4)]
        elif st == b"ATKR" and len(d) >= 4:
            r["attack_race"] = hid(rid(u32(d)))
    return r


def parse_race(pl, subs, rid):
    u32 = lambda d, o=0: struct.unpack_from("<I", d, o)[0]
    r = {"spells": [], "keywords": []}
    atk = parse_atkd(subs, rid)
    if atk:
        r["attack_data"] = atk
    for st, d in subs:
        if st == b"DATA" and len(d) >= 104:
            r["skill_boosts"] = [[d[i], struct.unpack_from("<b", d, i + 1)[0]] for i in range(0, 14, 2) if d[i] != 0xFF]
            r["height"] = list(struct.unpack_from("<ff", d, 16))
            r["weight"] = list(struct.unpack_from("<ff", d, 24))
            r["flags"] = u32(d, 32)
            r["health"], r["magicka"], r["stamina"], r["carry_weight"], r["mass"] = struct.unpack_from("<fffff", d, 36)
            r["size"] = RACE_SIZES.get(u32(d, 64), str(u32(d, 64)))
            r["health_regen"], r["magicka_regen"], r["stamina_regen"] = struct.unpack_from("<fff", d, 84)
            r["unarmed_damage"], r["unarmed_reach"] = struct.unpack_from("<ff", d, 96)
        elif st == b"SPLO" and len(d) >= 4:
            r["spells"].append(hid(rid(u32(d))))
        elif st == b"KWDA":
            r["keywords"] = [hid(rid(u32(d, k))) for k in range(0, len(d) - 3, 4)]
    return r


def parse_csty(subs):
    def floats(d, names):
        n = min(len(names), len(d) // 4)
        return dict(zip(names[:n], struct.unpack_from(f"<{n}f", d, 0)))
    r = {}
    for st, d in subs:
        if st == b"CSGD":
            r["general"] = floats(d, ["offensive_mult", "defensive_mult", "group_offensive_mult", "score_melee",
                                      "score_magic", "score_ranged", "score_shout", "score_unarmed", "score_staff",
                                      "avoid_threat_chance"])
        elif st == b"CSME":
            r["melee"] = floats(d, ["attack_staggered_mult", "power_attack_staggered_mult", "power_attack_blocking_mult",
                                    "bash_mult", "bash_recoil_mult", "bash_attack_mult", "bash_power_attack_mult",
                                    "special_attack_mult"])
        elif st == b"CSCR":
            r["close_range"] = floats(d, ["circle_mult", "fallback_mult", "flank_distance", "stalk_time"])
        elif st == b"CSLR":
            r["long_range"] = floats(d, ["strafe_mult"])
        elif st == b"CSFL":
            r["flight"] = floats(d, ["hover_chance", "dive_bomb_chance", "ground_attack_chance", "hover_time",
                                     "ground_attack_time", "perch_attack_chance", "perch_attack_time",
                                     "flying_attack_chance"])
        elif st == b"DATA" and len(d) >= 4:
            r["flags"] = struct.unpack_from("<I", d, 0)[0]
        elif st == b"CSMD" and len(d) >= 8:
            r["csmd"] = list(struct.unpack_from("<2f", d, 0))
    return r


def parse_perk(pl, subs, rid):
    """Perk basics and entry points. Perk-level conditions come before the first PRKE; each effect (PRKE) has its
    type (0 quest stage, 1 ability, 2 entry point), rank, priority, its own conditions (PRKC groups) and the
    function data (EPFT/EPFD). What isn't understood is kept raw in "raw" so a later phase can parse it."""
    u32 = lambda d, o=0: struct.unpack_from("<I", d, o)[0]
    r = {"conditions": [], "effects": []}
    cur = None
    for st, d in subs:
        if st == b"DATA" and cur is None and len(d) >= 5:
            r.update(trait=d[0], level=d[1], ranks=d[2], playable=d[3], hidden=d[4])
        elif st == b"NNAM" and len(d) >= 4 and cur is None:
            r["next_perk"] = hid(rid(u32(d)))
        elif st == b"CTDA" and len(d) >= 32:
            c = parse_ctda(pl, d)
            (cur["conditions"] if cur is not None else r["conditions"]).append(
                {"func": c["func"], "op": c["op"], "value": c["value"], "p1": c["p1"] if not isinstance(c["p1"], int) else f"{c['p1']:08X}",
                 "p2": f"{c['p2']:08X}" if isinstance(c["p2"], int) else c["p2"], "run_on": c["run_on"], "or": c["or"]})
        elif st == b"PRKE" and len(d) >= 3:
            cur = {"type": d[0], "rank": d[1], "priority": d[2], "conditions": []}
            r["effects"].append(cur)
        elif cur is not None:
            if st == b"DATA" and cur["type"] == 2 and len(d) >= 3:
                cur["entry_point"], cur["function"] = d[0], d[1]
                cur["function_name"] = PERK_FUNCTIONS.get(d[1], str(d[1]))
            elif st == b"DATA" and cur["type"] == 0 and len(d) >= 8:
                cur["quest"], cur["stage"] = hid(rid(u32(d))), struct.unpack_from("<H", d, 4)[0]
            elif st == b"DATA" and cur["type"] == 1 and len(d) >= 4:
                cur["ability"] = hid(rid(u32(d)))
            elif st == b"EPFT" and d:
                cur["epft"] = d[0]
            elif st == b"EPFD":
                t = cur.get("epft")
                if t == 1 and len(d) >= 4:
                    cur["value"] = struct.unpack_from("<f", d, 0)[0]
                elif t == 2 and len(d) >= 8:
                    cur["value"] = list(struct.unpack_from("<ff", d, 0))
                elif t in (3, 4) and len(d) >= 4:
                    cur["form"] = hid(rid(u32(d)))
                elif t == 7 and len(d) >= 8:  # actor value + float (Skyrim: the multiplier's AV)
                    cur["av"], cur["value"] = u32(d, 0), struct.unpack_from("<f", d, 4)[0]
                else:
                    cur["raw"] = d.hex()
            elif st == b"PRKF":
                cur = None
    return r


def parse_avif(subs, rid):
    """Skill use/improve rates (AVSK) and the perk tree (PNAM nodes: perk, grid position, connections, index)."""
    u32 = lambda d, o=0: struct.unpack_from("<I", d, o)[0]
    r = {"nodes": []}
    node = None
    for st, d in subs:
        if st == b"ANAM":
            r["abbr"] = d.rstrip(b"\0").decode("latin1")
        elif st == b"AVSK" and len(d) >= 16:
            r["use_mult"], r["use_offset"], r["improve_mult"], r["improve_offset"] = struct.unpack_from("<ffff", d, 0)
        elif st == b"PNAM" and len(d) >= 4:
            node = {"perk": hid(rid(u32(d))), "connections": []}
            r["nodes"].append(node)
        elif node is not None:
            if st == b"XNAM" and len(d) >= 4:
                node["x"] = u32(d)
            elif st == b"YNAM" and len(d) >= 4:
                node["y"] = u32(d)
            elif st == b"HNAM" and len(d) >= 4:
                node["h"] = struct.unpack_from("<f", d, 0)[0]
            elif st == b"VNAM" and len(d) >= 4:
                node["v"] = struct.unpack_from("<f", d, 0)[0]
            elif st == b"SNAM" and len(d) >= 4:
                node["skill"] = hid(rid(u32(d)))
            elif st == b"CNAM" and len(d) >= 4:
                node["connections"].append(u32(d))
            elif st == b"INAM" and len(d) >= 4:
                node["index"] = u32(d)
    return r


def walk(pl, off, end, found, with_text):
    b = pl.buf
    while off < end:
        typ, size = b[off:off + 4], struct.unpack_from("<I", b, off + 4)[0]
        if typ == b"GRUP":
            walk(pl, off + 24, off + size, found, with_text)
            off += size
            continue
        flags, fid = struct.unpack_from("<II", b, off + 8)
        if typ in WANTED and not flags & 0x20:  # 0x20 = deleted
            data = b[off + 24:off + 24 + size]
            if flags & 0x40000:
                data = zlib.decompress(data[4:])
            found.append((typ, pl.runtime_id(fid), data))
        off += 24 + size


def export(order, data_dir, with_text=True):
    tables = {t.decode(): {} for t in WANTED}
    errors = {}
    for i, name in enumerate(order):
        path = Path(data_dir) / name
        if not path.exists():
            continue
        pl = Plugin(path, i, order)
        found = []
        walk(pl, pl.records_off, len(pl.buf), found, with_text)
        for typ, form, data in found:
            t = typ.decode()
            try:
                if typ == b"GMST":
                    subs = dict(subrecords(data))
                    name_ = subs.get(b"EDID", b"").rstrip(b"\0").decode("latin1")
                    d = subs.get(b"DATA", b"")
                    if len(d) == 4 and name_[:1] in "fib":
                        tables[t][name_] = (struct.unpack_from("<f", d, 0)[0] if name_[0] == "f" else
                                            struct.unpack_from("<i", d, 0)[0] if name_[0] == "i" else
                                            struct.unpack_from("<I", d, 0)[0])
                elif typ == b"AVIF":
                    subs = list(subrecords(data))
                    rec = parse_avif(subs, pl.runtime_id)
                    for st, d in subs:
                        if st == b"EDID":
                            rec["edid"] = d.rstrip(b"\0").decode("latin1")
                    tables[t][hid(form)] = rec
                else:
                    tables[t][hid(form)] = parse_record(pl, typ, form, data, with_text)
            except Exception as e:  # keep going; the count of failures per type goes in meta
                errors.setdefault(t, []).append(f"{form:08X}: {type(e).__name__}: {e}")
    # AVIF file order = the engine's actor value index
    av_index = {}
    seen = []
    for fid in tables["AVIF"]:
        seen.append(fid)
    for idx, fid in enumerate(seen):
        tables["AVIF"][fid]["index"] = idx
        av_index[idx] = tables["AVIF"][fid].get("edid", "")
    return tables, errors, av_index


NOT_PARSED = [
    "PERK: entry-point semantics (entry point numbers are kept numeric; function and value are parsed for float, "
    "float pair, form and actor-value data, anything else is kept as raw hex in effects[].raw); perk conditions are "
    "kept as condition tuples, not evaluated",
    "WEAP: the unnamed DNAM fields (VATS, rumble, sight FOV), alternate-material and impact data, VMAD scripts",
    "ARMO: models, armature (ARMA) records and the race-specific biped slots",
    "MGEF: art/sound/shader fields, condition lists (counter effects are kept: counters); ENCH/SPEL: effect conditions",
    "NPC_: head parts, face data, packages, voice and animation sets (attack data ATKD is kept: attack_data); gear is the CNTO list "
    "plus the default outfit (OTFT) resolved in combat_rules, not what the engine's equip AI would end up wielding",
    "RACE: movement types, body part data, head data (attack data ATKD is kept: attack_data); resistances are not a RACE field: they come "
    "from the race's spell/ability list (spells) and its MGEF value-modifier effects",
    "CSTY: the field order of CSGD/CSME/CSCR/CSLR/CSFL is taken from the community record layout; CSMD kept raw",
    "ACTI/hazards, DOBJ and perk-effect evaluation are not extracted (later phase); shouts are recorded as words with their spell and recovery time, not as per-word cooldown scaling",
]


def write(tables, errors, av_index, order, out, with_text):
    meta = {"plugins": order, "counts": {k.lower(): len(v) for k, v in tables.items()}, "text": with_text,
            "errors": {k: {"count": len(v), "first": v[:5]} for k, v in errors.items()},
            "not_parsed": NOT_PARSED, "av_names": {str(k): v for k, v in av_index.items()}}
    obj = {"meta": meta}
    for k, v in tables.items():
        obj[k.lower()] = v
    Path(out).write_text(json.dumps(obj, separators=(",", ":")))
    print(f"wrote {out}: " + ", ".join(f"{k} {n}" for k, n in meta["counts"].items()) +
          (f"; errors: {sum(x['count'] for x in meta['errors'].values())}" if errors else ""))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("data")
    ap.add_argument("--out", required=True)
    ap.add_argument("--plugins", default="Skyrim.esm,Update.esm,Dawnguard.esm,HearthFires.esm,Dragonborn.esm,SkyrimVR.esm")
    ap.add_argument("--no-text", action="store_true", help="leave out names (FULL)")
    a = ap.parse_args()
    # Only plugins that exist get a load-order slot (see quest_catalog.py).
    order = [n for n in a.plugins.split(",") if (Path(a.data) / n).exists()]
    tables, errors, av_index = export(order, a.data, not a.no_text)
    write(tables, errors, av_index, order, a.out, not a.no_text)


if __name__ == "__main__":
    main()
