#!/usr/bin/env python3
"""What the server's assault / aggression / flee rules read from the data (server-rs/sk-sim/src/ai/assault.rs,
docs/re/AI.md section 19): faction reactions, relationships, every NPC's AI data and the game settings involved.

  assault_export.py <Data dir> --out <assault.txt> [--plugins Skyrim.esm,...]

Writes (form ids in load order; the last plugin to define a record wins):
  GM <name> <value>                       a game setting the rules read (the ESM's value wins over the exe default)
  FA <faction> flags=<DATA hex> crva=<CRVA hex|->     (FACT; flag 0x40 track crime, 0x80 ignore murder, 0x100 ignore assault ...)
  FR <faction> <other faction> <modifier> <reaction>  (FACT XNAM: reaction 0 neutral, 1 enemy, 2 ally, 3 friend)
  RL <npc> <npc> <rank>                   (REL: rank 0 lover, 1 ally, 2 confidant, 3 friend, 4 acquaintance, 5 rival,
                                           6 foe, 7 enemy, 8 archnemesis; the engine looks the pair up either way round)
  AI <npc> agg=<> conf=<> energy=<> moral=<> mood=<> assist=<> radius=<0|1> warn=<> warnattack=<> attack=<>
     tplt=<form|00000000> tflags=<ACBS template flags hex>
     (NPC_ AIDT: aggression, confidence, energy level, responsibility (the "morality" value), mood, assistance,
      aggro radius behaviour flag, the three aggro radii; TESAIForm +8 packs them as bits 0-1 aggression, 2-4 confidence,
      5-12 energy, 13-14 morality, 15-17 mood, 18-19 assistance, 20 radius behaviour, SE 14330)
  NF <npc> crime=<form|00000000> factions=<faction>:<rank>,...    (NPC_ SNAM list and CRIF)
The output comes from the operator's own game files: it is never committed.
"""
import argparse, re, struct, sys, zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from quest_catalog import Plugin, subrecords  # noqa: E402

DEFAULT_PLUGINS = "Skyrim.esm,Update.esm,Dawnguard.esm,HearthFires.esm,Dragonborn.esm,SkyrimVR.esm"
WANT = {b"NPC_", b"FACT", b"RELA", b"GMST"}
GM_RX = re.compile(r"^(iFriendHit|fFriendHit|iAllyHit|iRelationship|fConfidence|fCombatConfidence|iCrimeAlarm|fCrimeAlarm|"
                   r"iNumberGuards|iCrimeComment|fArmorScaling|iAttackOnSight|fResistArrest|iCrimeEnemyCoolDown|"
                   r"iCrimeValueAttack|iCrimeGold(Attack|Murder)|fCombatStrength|fCombatGroupCombatStrength|"
                   r"fCombatThreatRatio|iGuardWarnings|fAIFlee|iAIFlee|fFleeIs|fFleeDistance|fFleeDone|fCombatFlee|"
                   r"fCombatLowFleeing|fCombatYield|fCombatDetectionFleeing|fAICombatFlee)")


def walk(pl, off, end, out):
    b = pl.buf
    while off < end:
        typ, size = b[off:off + 4], struct.unpack_from("<I", b, off + 4)[0]
        if typ == b"GRUP":
            walk(pl, off + 24, off + size, out)
            off += size
            continue
        flags, fid = struct.unpack_from("<II", b, off + 8)
        if typ in WANT:
            data = b[off + 24:off + 24 + size]
            if flags & 0x40000:
                data = zlib.decompress(data[4:])
            out[(typ, pl.runtime_id(fid))] = (pl, data)
        off += 24 + size


def lines(records):
    out = []
    for (typ, form), (pl, data) in sorted(records.items(), key=lambda kv: (kv[0][0], kv[0][1])):
        f = f"{form:08X}"
        rid = lambda v: f"{pl.runtime_id(v):08X}"
        subs = {}
        for st, d in subrecords(data):
            subs.setdefault(st, d)
        if typ == b"GMST":
            ed = subs.get(b"EDID", b"").rstrip(b"\0").decode("latin1")
            d = subs.get(b"DATA")
            if not GM_RX.search(ed) or not d or len(d) < 4:
                continue
            if ed[0] == "f":
                out.append(f"GM {ed} {struct.unpack_from('<f', d)[0]:g}")
            elif ed[0] in "iu":
                out.append(f"GM {ed} {struct.unpack_from('<i', d)[0]}")
        elif typ == b"FACT":
            flags = subs.get(b"DATA", b"\0\0\0\0")[:4].hex()
            out.append(f"FA {f} flags={flags} crva={subs[b'CRVA'].hex() if b'CRVA' in subs else '-'}")
            for st, d in subrecords(data):
                if st == b"XNAM" and len(d) >= 12:
                    other, mod, react = struct.unpack_from("<IiI", d, 0)
                    out.append(f"FR {f} {rid(other)} {mod} {react}")
        elif typ == b"RELA":
            d = subs.get(b"DATA")
            if d and len(d) >= 9:
                p, c = struct.unpack_from("<II", d, 0)
                out.append(f"RL {rid(p)} {rid(c)} {d[8]}")
        elif typ == b"NPC_":
            d = subs.get(b"AIDT")
            acbs = subs.get(b"ACBS", b"")
            tplt = rid(struct.unpack_from("<I", subs[b"TPLT"])[0]) if b"TPLT" in subs and len(subs[b"TPLT"]) >= 4 else "00000000"
            tflags = f"{struct.unpack_from('<H', acbs, 18)[0]:04x}" if len(acbs) >= 20 else "0000"
            if d and len(d) >= 20:
                agg, conf, en, mor, mood, assist, radius = d[0], d[1], d[2], d[3], d[4], d[5], d[6]
                warn, wa, at = struct.unpack_from("<III", d, 8)
                out.append(f"AI {f} agg={agg} conf={conf} energy={en} moral={mor} mood={mood} assist={assist} radius={radius & 1} "
                           f"warn={warn} warnattack={wa} attack={at} tplt={tplt} tflags={tflags}")
            facs = []
            for st, dd in subrecords(data):
                if st == b"SNAM" and len(dd) >= 5:
                    facs.append(f"{rid(struct.unpack_from('<I', dd)[0])}:{struct.unpack_from('<b', dd, 4)[0]}")
            crime = rid(struct.unpack_from("<I", subs[b"CRIF"])[0]) if b"CRIF" in subs and len(subs[b"CRIF"]) >= 4 else "00000000"
            if facs or crime != "00000000":
                out.append(f"NF {f} crime={crime} factions={','.join(facs)}")
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("data")
    ap.add_argument("--out", required=True)
    ap.add_argument("--plugins", default=DEFAULT_PLUGINS)
    a = ap.parse_args()
    order = [n for n in a.plugins.split(",") if (Path(a.data) / n).exists()]
    records = {}
    for i, name in enumerate(order):
        pl = Plugin(Path(a.data) / name, i, order)
        walk(pl, pl.records_off, len(pl.buf), records)
    out = lines(records)
    Path(a.out).write_text("\n".join(out) + "\n")
    print(f"{len(out)} lines -> {a.out}")


if __name__ == "__main__":
    main()
