#!/usr/bin/env python3
"""The records the server's loadout loader reads (server-rs/sk-sim/src/combat/loadout.rs), as a compact text catalog,
so the Rust crate needs no JSON: ~/.cache/sk-allq/combat.json (tools/re/combat_export.py) -> ~/.cache/sk-allq/catalog/loadout.txt.

  loadout_export.py [--combat ~/.cache/sk-allq/combat.json] [--out ~/.cache/sk-allq/catalog/loadout.txt]

The first line is `# loadout v<N>`: the format version (a loader ignores `#` lines). The rule for every change: a new
field is optional (a missing one has a default, and a loader skips fields it doesn't know), and the version goes up.
v2: an attack's optional 8th field (knockDown). v3: `P` lines for every perk (the player's too, not only the NPCs'), and
`Q` lines (new: a v2 loader skips the kind) for the perks' combat entry points. v4 (r891): the W line's crit= and critmult= (WEAP CRDT).

One record a line, `<kind> <form> key=value ...` (form ids 8 hex digits; lists comma-separated; `-` for an empty list;
floats with 9 significant digits, enough to round-trip an f32). Kinds:
  W  weapon: class=<sk_sim Class 0..5> anim=<WEAP anim type> dmg reach speed stagger weight skill=<AV 6..23 | 0> kw=<keywords>
     [crit=<CRDT critical damage> critmult=<CRDT critical % mult>]  (v4, r891: the critical hit's data, docs/re/COMBAT.md)
  M  ammo: dmg
  A  armour: biped=<mask> rating kind=<L light | H heavy | C clothing or none>
  O  outfit: items
  I  leveled item list (LVLI): flags none=<chance none %> e=<level>:<ref>:<count>,...
  N  leveled character list (LVLN), as I
  C  combat style: off def astag pastag bash brecoil battack bpower pblock special circle fallback strafe smelee sranged
  P  perk entry point 35 (ModAttackDamage) multiply effects that the loader can evaluate:
     e=<value>/<cond>+<cond>,... with cond = <keyword>.<value>.<op>.<or 0|1> (a weapon HasKeyword test); `/-`: none
  Q  a perk's combat entry-point effect (every perk, one line per effect): ep=<entry point> fn=<function name or number>
     v=<value: a float, a pair a:b, or form / actor-value data as exported> rank=<perk rank> c=<cond>+<cond>,... with cond = <func>.<op>.<value>.<p1>.<run on>.<or 0|1> | - (as exported:
     not evaluated). Entry points: 0 CalculateWeaponDamage, 1 / 2 CalculateMyCriticalHitChance / Damage, 17
     ModEnemyCriticalHitChance, 18 ModSneakAttackMult, 26 ModBashingDamage, 27 ModPowerAttackStamina, 28 ModPowerAttackDamage,
     29 / 30 ModSpellMagnitude / Duration, 32 ModArmorWeight, 33 ModIncomingStagger, 34 ModTargetStagger, 35 ModAttackDamage,
     36 ModIncomingDamage, 37 ModTargetDamageResistance, 38 ModSpellCost, 39 ModPercentBlocked, 40
     ModShieldDeflectArrowChance, 41 ModIncomingSpellMagnitude, 84 ModArmorRating
  S  spell: kind=<ability|spell> cost charge res=<av>:<sum>,... (an ability's resistances; weakness negative)
     dmg=<magnitude>:<element 0..3>:<second AV weight>:<projectile speed>:<radius>:<school AV> | - (an aimed
     fire-and-forget single-target health damage spell)
  R  race: health magicka stamina mass udmg ureach sregen mregen hm hf (height) spells
     atk=<light>,<power>,<bash>,<power bash> each <damage>:<stamina>:<stagger>:<strike>:<attack angle>:<chance>:<recovery>[:<knockdown>]
     or -  (knockdown: the ATKD's knockDown, written only when nonzero; docs/re/RAGDOLL.md 2. In the game's data only the
     beast races' AttackStart{Left,Right}Sprinting have one, attacks these four kinds don't include)
     [area=<light>,<power>,<bash>,<power bash>]  (v2: each slot's spell knock-down: the attack's spell, when it has an
     area and an effect with an explosion, the explosion's force capped at 100, the magic area explosion's knock-down (the
     giants' power attacks); the key only on a race with one. A parser ignores keys and fields it doesn't know.)
     Each slot is the humanoid event (attackStart, attackPowerStartInPlace, bashStart, bashPowerStart); a race without that
     event (a creature: GiantRace's power slot is attackPowerStart_ForwardPowerAttack) takes the first other attack whose
     flags match the slot (power 0x4, bash 0x2), in the record's order.
  T  NPC: tpl flags (template flags) tplist (1 when the template is a leveled character) race female height bounds items=<ref>:<count>,...
     outfit csty attack_race perks spells
The output comes from the operator's own game files: it is never committed.
"""
import argparse, os, sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "train"))
from combat_rules import WEAPTYPE_KEYWORDS, SKILL_AV  # noqa: E402

# WEAP DNAM animation type -> sk_sim::combat::Class (Unarmed 0, OneHand 1, Dagger 2, TwoHand 3, Bow 4, Staff 5);
# the crossbow is a Bow
CLASS_OF_ANIM = {0: 0, 1: 1, 2: 2, 3: 1, 4: 1, 5: 3, 6: 3, 7: 4, 8: 5, 9: 4}
# the resisted actor values: 41 fire, 42 shock, 43 frost, 44 magic (the AVIF indices)
ELEMENT_OF_RESIST = {41: 1, 43: 2, 42: 3}
# the order of a race's attack data entries the loader reads: light, power, bash, power bash
ATTACK_EVENTS = ("attackStart", "attackPowerStartInPlace", "bashStart", "bashPowerStart")


# the format version written on the first line (see the module comment)
VERSION = 4


def f(v):
    return "%.9g" % float(v)


def hexs(v):
    return v if isinstance(v, str) and v else "00000000"


def lst(items):
    items = list(items)
    return ",".join(items) if items else "-"


def weapon_skill(w):
    av = SKILL_AV.get(w.get("skill") or "", 0)
    if not av and 6 <= w.get("skill_raw", -1) <= 23:
        av = w["skill_raw"]
    return av


def perk_line(pid, perk):
    """The entry-35 multiply effects whose conditions are all weapon-keyword tests (combat_rules.attack_damage_perk_mult)."""
    effects = []
    for e in perk.get("effects", []):
        if e.get("type") != 2 or e.get("entry_point") != 35 or e.get("function_name") != "multiply":
            continue
        conds = e.get("conditions") or []
        if any(c.get("func") != 560 or c.get("p1") not in WEAPTYPE_KEYWORDS for c in conds):
            continue
        cs = "+".join(f"{c['p1']}.{f(c.get('value', 1.0))}.{int(c.get('op', 0))}.{1 if c.get('or') else 0}" for c in conds)
        effects.append(f"{f(e.get('value', 1.0))}/{cs or '-'}")
    return f"P {pid} e={','.join(effects)}" if effects else None


# the combat entry points the Q lines carry (see the module comment)
COMBAT_ENTRY_POINTS = (0, 1, 2, 17, 18, 26, 27, 28, 29, 30, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 84)


def entry_lines(pid, perk):
    """A perk's combat entry-point effects, as exported (conditions kept raw, not evaluated)."""
    out = []
    for e in perk.get("effects", []):
        if e.get("type") != 2 or e.get("entry_point") not in COMBAT_ENTRY_POINTS:
            continue
        conds = e.get("conditions") or []
        cs = "+".join(f"{int(c.get('func', 0))}.{int(c.get('op', 0))}.{f(c.get('value', 0.0))}.{c.get('p1') or '0'}.{int(c.get('run_on', 0))}.{1 if c.get('or') else 0}" for c in conds)
        fn = e.get("function_name") or e.get("function", 0)
        v = e.get("value", 0.0)
        # a float, a float pair (`a:b`), or form / actor-value data (kept as exported); none: `-`
        vs = ":".join(f(x) if isinstance(x, (int, float)) else str(x) for x in v) if isinstance(v, list) else (f(v) if isinstance(v, (int, float)) else (str(v) if v not in (None, "") else "-"))
        out.append(f"Q {pid} ep={e['entry_point']} fn={fn} v={vs} rank={int(e.get('rank', 0))} c={cs or '-'}")
    return out


def spell_line(sid, d):
    sp = d["spel"].get(sid)
    if not sp:
        return None
    res = {}
    if sp.get("spell_type") == "ability":
        for e in sp.get("effects", []):
            m = d["mgef"].get(e["mgef"], {})
            if m.get("archetype") == "value_modifier" and m.get("av") in range(39, 46):
                sign = -1.0 if "detrimental" in m.get("flag_names", []) else 1.0
                res[m["av"]] = res.get(m["av"], 0.0) + sign * e["magnitude"]
    dmg = "-"
    if sp.get("spell_type") == "spell" and sp.get("cast") == "fire_and_forget" and sp.get("delivery") == "aimed":
        for e in sp.get("effects", []):
            m = d["mgef"].get(e["mgef"], {})
            if (m.get("archetype") in ("value_modifier", "dual_value_modifier") and m.get("av") == 24
                    and "detrimental" in m.get("flag_names", []) and m.get("cast") == "fire_and_forget"
                    and m.get("delivery") == "aimed" and not e.get("area")):
                pj = d["proj"].get(m.get("projectile") or "", {})
                if pj:
                    el = ELEMENT_OF_RESIST.get(m.get("resist_av"), 0)
                    second = m.get("second_av_weight", 0.0) if m.get("second_av", -1) >= 0 else 0.0
                    dmg = ":".join([f(e["magnitude"]), str(el), f(second), f(pj.get("speed", 0)), f(pj.get("collision_radius", 0)),
                                    str(m.get("school_av", 0))])
                break  # the first damage effect is the spell's (a later one is a perk's rider)
    r = ",".join(f"{av}:{f(v)}" for av, v in sorted(res.items())) or "-"
    return f"S {sid} kind={sp.get('spell_type')} cost={f(sp.get('cost', 0))} charge={f(sp.get('charge_time', 0))} res={r} dmg={dmg}"


# the slots' flags (ATKD flags: 0x2 bash, 0x4 power), for a race without the humanoid events
SLOT_FLAGS = ((False, False), (True, False), (False, True), (True, True))


def area_knock(d, spell_id):
    """The magic area explosion's knock-down of an attack's spell (docs/re/RAGDOLL.md 2, se33636): an area spell with an
    effect whose magic effect has an explosion: that explosion's force, capped at fMagicExplosionPowerMax 100; else 0."""
    sp = (d.get("spel") or {}).get(spell_id) if spell_id else None
    if not sp or not any(e.get("area", 0) > 0 for e in sp.get("effects", [])):
        return 0.0
    best = 0.0
    for e in sp.get("effects", []):
        m = (d.get("mgef") or {}).get(e.get("mgef"), {})
        x = (d.get("expl") or {}).get(m.get("explosion") or "", {})
        best = max(best, min(float(x.get("force", 0.0)), 100.0))
    return best


def race_line(rid, r, d=None):
    atk, areas = [], []
    data = r.get("attack_data", [])
    for ev, (power, bash) in zip(ATTACK_EVENTS, SLOT_FLAGS):
        a = next((a for a in data if a.get("event") == ev), None)
        if a is None:
            a = next((x for x in data if x.get("event") not in ATTACK_EVENTS and bool(x.get("power")) == power and bool(x.get("bash")) == bash), None)
        if a is None:
            atk.append("-")
            areas.append(0.0)
            continue
        fields = [f(a[k]) for k in ("damage_mult", "stamina_mult", "stagger", "strike_angle", "attack_angle", "chance", "recovery")]
        if a.get("knockdown"):
            fields.append(f(a["knockdown"]))
        atk.append(":".join(fields))
        areas.append(area_knock(d or {}, a.get("spell")))
    h = r.get("height") or [1.0, 1.0]
    return (f"R {rid} health={f(r.get('health', 0))} magicka={f(r.get('magicka', 0))} stamina={f(r.get('stamina', 0))} mass={f(r.get('mass', 1))} "
            f"udmg={f(r.get('unarmed_damage', 0))} ureach={f(r.get('unarmed_reach', 0))} sregen={f(r.get('stamina_regen', 0))} "
            f"mregen={f(r.get('magicka_regen', 0))} hm={f(h[0] or 1.0)} hf={f(h[1] or 1.0)} spells={lst(r.get('spells', []))} atk={','.join(atk)}"
            + (f" area={','.join(f(x) for x in areas)}" if any(areas) else ""))


def lines(d):
    out = []
    for fid, w in sorted(d["weap"].items()):
        out.append(f"W {fid} class={CLASS_OF_ANIM.get(w.get('anim_type', 1), 1)} anim={w.get('anim_type', 1)} dmg={f(w.get('damage', 0))} "
                   f"reach={f(w.get('reach', 1))} speed={f(w.get('speed', 1))} stagger={f(w.get('stagger', 0))} weight={f(w.get('weight', 0))} "
                   f"skill={weapon_skill(w)} kw={lst(w.get('keywords', []))}"
                   # (r891, v4) the WEAP CRDT: its critical damage and its critical % mult (written when the record has a CRDT)
                   + (f" crit={f(w['crit_damage'])} critmult={f(w.get('crit_mult', 1.0))}" if 'crit_damage' in w else ""))
    for fid, a in sorted(d["ammo"].items()):
        out.append(f"M {fid} dmg={f(a.get('damage', 0))}")
    for fid, a in sorted(d["armo"].items()):
        kind = {"light": "L", "heavy": "H"}.get(a.get("armor_type"), "C")
        out.append(f"A {fid} biped={int(a.get('biped', 0))} rating={f(a.get('rating', 0))} kind={kind}")
    for fid, o in sorted(d["otft"].items()):
        out.append(f"O {fid} items={lst(o.get('items', []))}")
    for table, k in (("lvli", "I"), ("lvln", "N")):
        for fid, l in sorted(d[table].items()):
            es = ",".join(f"{e['level']}:{e['ref']}:{e['count']}" for e in l.get("entries", []))
            out.append(f"{k} {fid} flags={int(l.get('flags', 0))} none={int(l.get('chance_none', 0))} e={es or '-'}")
    styles = {n.get("combat_style") for n in d["npc_"].values() if n.get("combat_style")} | {"0000003D"}
    for fid in sorted(styles):
        c = d["csty"].get(fid)
        if not c:
            continue
        g, m, cl, lr = c.get("general", {}), c.get("melee", {}), c.get("close_range", {}), c.get("long_range", {})
        out.append(f"C {fid} off={f(g.get('offensive_mult', 0.5))} def={f(g.get('defensive_mult', 0.5))} astag={f(m.get('attack_staggered_mult', 0.5))} "
                   f"pastag={f(m.get('power_attack_staggered_mult', 0.5))} bash={f(m.get('bash_mult', 0.5))} brecoil={f(m.get('bash_recoil_mult', 0.5))} "
                   f"battack={f(m.get('bash_attack_mult', 0.5))} bpower={f(m.get('bash_power_attack_mult', 0.5))} "
                   f"pblock={f(m.get('power_attack_blocking_mult', 0.5))} special={f(m.get('special_attack_mult', 0.0))} "
                   f"circle={f(cl.get('circle_mult', 0.5))} fallback={f(cl.get('fallback_mult', 0.5))} "
                   f"strafe={f(lr.get('strafe_mult', 0.5))} "
                   f"smelee={f(g.get('score_melee', 1.0))} sranged={f(g.get('score_ranged', 1.0))}")
    # every perk (v3: the player's are what a player's loadout reads; v2 wrote only the NPCs')
    for pid in sorted(d["perk"]):
        ln = perk_line(pid, d["perk"][pid])
        if ln:
            out.append(ln)
    for pid in sorted(d["perk"]):
        out.extend(entry_lines(pid, d["perk"][pid]))
    spells = sorted({s for n in d["npc_"].values() for s in n.get("spells", [])} | {s for r in d["race"].values() for s in r.get("spells", [])})
    for sid in spells:
        ln = spell_line(sid, d)
        if ln:
            out.append(ln)
    for rid, r in sorted(d["race"].items()):
        out.append(race_line(rid, r, d))
    for nid, n in sorted(d["npc_"].items()):
        tpl = n.get("template") or "00000000"
        items = ",".join(f"{i[0]}:{max(1, int(i[1]))}" for i in n.get("items", [])) or "-"
        out.append(f"T {nid} tpl={tpl} flags={int(n.get('template_flags', 0))} tplist={1 if tpl in d['lvln'] else 0} race={hexs(n.get('race'))} "
                   f"female={1 if 'female' in n.get('flag_names', []) else 0} height={f(n.get('height') or 1.0)} "
                   f"bounds={','.join(str(int(b)) for b in (n.get('bounds') or [0] * 6))} items={items} outfit={hexs(n.get('outfit'))} "
                   f"csty={hexs(n.get('combat_style'))} attack_race={hexs(n.get('attack_race'))} perks={lst(p[0] for p in n.get('perks', []))} "
                   f"spells={lst(n.get('spells', []))}")
    return out


def main():
    import json
    home = os.path.expanduser("~/.cache/sk-allq")
    ap = argparse.ArgumentParser()
    ap.add_argument("--combat", default=f"{home}/combat.json")
    ap.add_argument("--out", default=f"{home}/catalog/loadout.txt")
    a = ap.parse_args()
    with open(a.combat) as fh:
        d = json.load(fh)
    out = [f"# loadout v{VERSION}"] + lines(d)
    Path(a.out).parent.mkdir(parents=True, exist_ok=True)
    # the format's version first (a parser skips the line: its form is not hex); v2 adds R's optional area= key
    Path(a.out).write_text(f"# loadout.txt v{VERSION} (tools/re/loadout_export.py)\n" + "\n".join(out) + "\n")
    print(f"{len(out)} lines -> {a.out}")


if __name__ == "__main__":
    main()
