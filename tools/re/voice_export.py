#!/usr/bin/env python3
"""voice_export.py: how long the engine takes to say each dialogue line (INFO), for the server's scene player (sk-papyrus scenes.rs).

The rule (decompiled, SkyrimVR.exe 0x1405F1980, the actor's speech timer at actor +0x108): a response with a voice file lasts the
sound's length (ms / 1000) plus fGameplayVoiceFilePadding; one with no voice file lasts its text's length in characters times
fAIDefaultSpeechMult plus the padding (20 characters when there is no text). The two settings are the plugins' GMSTs where they set
them (Skyrim.esm: 0.5 and 0.15; the executable's own defaults, 0.25 and 0.05, apply only when no plugin does). An info's responses are said one after another
and its End fragment runs after the last (AI.md 14.7): its time is the sum over its responses.

The voice file is per voice type (sound\\voice\\<plugin>\\<voice type>\\<quest>_<topic>_<info>_<n>.fuz). `voice=` is the longest voice
type's sum among those that have every response (for a speaker whose voice type is unknown); the `T` line gives each voice type's own
sum by the VTYP record's form id, which the server matches against the speaker's NPC record (VTCK, through its traits template).

    voice_export.py <Data dir> --out line_secs.txt [--plugins Skyrim.esm,Update.esm,...]

Line format (form ids are load-order ids, 8 hex digits):
    L <info> <seconds> voice=<s|-> text=<s> responses=<n> types=<n>     <seconds>: voice when any voice type has it, else text
    T <info> <voice type form>=<seconds> ...                           each voice type that has every response
Generated from the player's own game files; never committed.
"""
import argparse, re, struct, sys, zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from quest_catalog import Plugin, subrecords  # noqa: E402
from bsa import BSA  # noqa: E402

DEFAULT_PLUGINS = "Skyrim.esm,Update.esm,Dawnguard.esm,HearthFires.esm,Dragonborn.esm,SkyrimVR.esm"
PADDING = 0.25        # fGameplayVoiceFilePadding: SkyrimVR.exe's default; a plugin's GMST overrides it
PER_CHAR = 0.05       # fAIDefaultSpeechMult: the executable's default; a plugin's GMST overrides it
NO_TEXT_CHARS = 20    # 0x14: the length when the response has no text
FUZ_RE = re.compile(r"^sound\\voice\\([^\\]+)\\([^\\]+)\\.*_([0-9a-f]{8})_(\d+)\.(fuz|xwm|wav)$")


def strings_from_bytes(b, length_prefixed):
    out = {}
    if len(b) < 8:
        return out
    count, _ = struct.unpack_from("<II", b, 0)
    base = 8 + count * 8
    for i in range(count):
        sid, off = struct.unpack_from("<II", b, 8 + i * 8)
        p = base + off
        if length_prefixed:
            n = struct.unpack_from("<I", b, p)[0]
            raw = bytes(b[p + 4:p + 4 + n])
        else:
            e = b.find(b"\0", p)
            raw = bytes(b[p:e])
        out[sid] = raw.rstrip(b"\0")
    return out


def riff_seconds(b):
    """A RIFF WAVE or XWMA's length in seconds (XWMA: the last `dpds` entry is the decoded PCM bytes), or None."""
    if len(b) < 12 or b[:4] != b"RIFF":
        return None
    p, fmt, dpds, data = 12, None, None, None
    while p + 8 <= len(b):
        cid, n = b[p:p + 4], struct.unpack_from("<I", b, p + 4)[0]
        body = b[p + 8:p + 8 + n]
        if cid == b"fmt " and len(body) >= 16:
            fmt = struct.unpack_from("<HHIIHH", body, 0)
        elif cid == b"dpds" and len(body) >= 4:
            dpds = struct.unpack_from("<I", body, len(body) - 4)[0]
        elif cid == b"data":
            data = n
        p += 8 + n + (n & 1)
    if not fmt:
        return None
    _, channels, rate, avg, _, bits = fmt
    if dpds and rate and channels:
        return dpds / (rate * channels * 2)
    if data is not None and avg:
        return data / avg
    return None


def fuz_seconds(b):
    if b[:4] == b"FUZE" and len(b) >= 12:
        lip = struct.unpack_from("<I", b, 8)[0]
        return riff_seconds(b[12 + lip:])
    return riff_seconds(b)


def plugin_settings(order, data_dir):
    """(the GMST float overrides the plugins set, last plugin wins: {edid: value}, {voice type EDID (lower case): runtime form id})."""
    gmst, vtyp = {}, {}
    for i, name in enumerate(order):
        path = Path(data_dir) / name
        if not path.exists():
            continue
        pl = Plugin(path, i, order)
        rid, b = pl.runtime_id, pl.buf
        u32 = lambda d, o=0: struct.unpack_from("<I", d, o)[0]

        def walk(off, end):
            while off < end:
                typ, size = b[off:off + 4], u32(b, off + 4)
                if typ == b"GRUP":
                    if b[off + 8:off + 12] in (b"GMST", b"VTYP") or u32(b, off + 12) != 0:
                        walk(off + 24, off + size)
                    off += size
                    continue
                flags, fid = u32(b, off + 8), u32(b, off + 12)
                data = b[off + 24:off + 24 + size]
                off += 24 + size
                if typ not in (b"GMST", b"VTYP"):
                    continue
                if flags & 0x40000:
                    data = zlib.decompress(data[4:])
                edid = None
                for st, d in subrecords(data):
                    if st == b"EDID":
                        edid = d.rstrip(b"\0").decode("latin1")
                        if typ == b"VTYP":
                            vtyp[edid.lower()] = rid(fid)
                    elif st == b"DATA" and typ == b"GMST" and edid and edid[:1] == "f" and len(d) >= 4:
                        gmst[edid] = struct.unpack_from("<f", d)[0]

        walk(pl.records_off, len(b))
    return gmst, vtyp


def infos_of(order, data_dir, strings):
    """{info runtime id: ([[response number, text length]], the info whose responses they are: the shared-info chain's end)}."""
    out = {}
    for i, name in enumerate(order):
        path = Path(data_dir) / name
        if not path.exists():
            continue
        pl = Plugin(path, i, order)
        rid, b = pl.runtime_id, pl.buf
        u32 = lambda d, o=0: struct.unpack_from("<I", d, o)[0]
        own = strings.get(path.stem.lower(), {})

        def walk(off, end):
            while off < end:
                typ, size = b[off:off + 4], u32(b, off + 4)
                if typ == b"GRUP":
                    walk(off + 24, off + size)
                    off += size
                    continue
                flags, fid = u32(b, off + 8), u32(b, off + 12)
                data = b[off + 24:off + 24 + size]
                off += 24 + size
                if typ != b"INFO":
                    continue
                if flags & 0x40000:
                    data = zlib.decompress(data[4:])
                resp, shared = [], 0
                for st, d in subrecords(data):
                    if st == b"TRDT" and len(d) >= 13:
                        resp.append([d[12], NO_TEXT_CHARS])
                    elif st == b"NAM1" and resp:
                        if pl.localized and len(d) >= 4:
                            t = own.get(u32(d))
                            resp[-1][1] = len(t) if t else NO_TEXT_CHARS
                        else:
                            t = d.rstrip(b"\0")
                            resp[-1][1] = len(t) if t else NO_TEXT_CHARS
                    elif st == b"DNAM" and len(d) >= 4:
                        shared = rid(u32(d))
                out[rid(fid)] = (resp, shared)

        walk(pl.records_off, len(b))
    # GetResponseList follows the shared-info chain to its end (dialogue_export.py): that record's responses are said
    res = {}
    for info in out:
        src, seen = info, set()
        while out[src][1] and out[src][1] in out and out[src][1] not in seen:
            seen.add(out[src][1])
            src = out[src][1]
        res[info] = (out[src][0], src)
    return res


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("data")
    ap.add_argument("--out", required=True)
    ap.add_argument("--plugins", default=DEFAULT_PLUGINS)
    a = ap.parse_args()
    data = Path(a.data)
    order = [n for n in a.plugins.split(",") if (data / n).exists()]
    index = {n.lower(): i for i, n in enumerate(order)}
    # the plugins' strings: loose Strings\ first, else the archives (Skyrim - Interface.bsa)
    strings = {}
    archives = sorted(data.glob("*.bsa"))
    for n in order:
        stem = Path(n).stem.lower()
        tab = {}
        for ext, lp in (("strings", False), ("dlstrings", True), ("ilstrings", True)):
            loose = data / "Strings" / f"{Path(n).stem}_English.{ext.upper()}"
            if loose.exists():
                tab.update(strings_from_bytes(loose.read_bytes(), lp))
                continue
            for arc in archives:
                if "interface" not in arc.name.lower() and "patch" not in arc.name.lower():
                    continue
                bsa = BSA(arc)
                key = f"strings\\{stem}_english.{ext}"
                if key in bsa.files:
                    tab.update(strings_from_bytes(bsa.read(key), lp))
        strings[stem] = tab
    infos = infos_of(order, data, strings)
    gmst, vtyp = plugin_settings(order, data)
    padding, per_char = gmst.get("fGameplayVoiceFilePadding", PADDING), gmst.get("fAIDefaultSpeechMult", PER_CHAR)
    # voice files: (info runtime id, response n) -> {voice type: seconds}
    voice = {}
    files = 0
    for arc in archives:
        if "voices" not in arc.name.lower():
            continue
        bsa = BSA(arc)
        for key in bsa.files:
            m = FUZ_RE.match(key)
            if not m or m.group(1) not in index:
                continue
            secs = fuz_seconds(bytes(bsa.read(key)))
            if secs is None:
                continue
            files += 1
            info = (index[m.group(1)] << 24) | (int(m.group(3), 16) & 0xFFFFFF)
            voice.setdefault((info, int(m.group(4))), {})[m.group(2)] = secs
    n = 0
    with open(a.out, "w") as f:
        f.write(f"# voice_export.py: {len(infos)} infos, {files} voice files; padding {padding:g}, {per_char:g} s a character\n")
        for info in sorted(infos):
            resp, src = infos[info]
            if not resp:
                continue
            text = sum(c * per_char + padding for _, c in resp)
            # a voice file is named by the info that holds the responses (a shared info's chain end) or by the info itself
            per_type = {}
            for num, _ in resp:
                got = voice.get((info, num)) or voice.get((src, num)) or {}
                for vt, s in got.items():
                    per_type.setdefault(vt, []).append(s)
            full = {vt: sum(v) + padding * len(v) for vt, v in per_type.items() if len(v) == len(resp)}
            vs = max(full.values()) if full else None
            f.write(f"L {info:08X} {vs if vs is not None else text:.3f} voice={'-' if vs is None else f'{vs:.3f}'} text={text:.3f} responses={len(resp)} types={len(full)}\n")
            typed = sorted((vtyp[vt.lower()], s) for vt, s in full.items() if vt.lower() in vtyp)
            if typed:
                f.write(f"T {info:08X} " + " ".join(f"{v:08X}={s:.3f}" for v, s in typed) + "\n")
            n += 1
    print(f"voice_export: {n} infos, {files} voice files -> {a.out}")


if __name__ == "__main__":
    main()
