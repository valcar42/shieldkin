#!/usr/bin/env python3
"""Which clip an animation event plays, from the game's behaviour graphs (Havok 2010.2 64-bit packfiles): the join an
idle's event needs to get a length (docs/re/IDLES.md "Event to clip").

The packfile's __data__ section holds the objects (virtual fixups: offset and class name), and their pointers: local
fixups (a field to data in the same section: strings, array storage) and global fixups (a field to another object).
Each object owns the bytes up to the next object (its arrays and strings are written after it). We read only:
  hkbBehaviorGraphStringData   eventNames (hkArray of hkStringPtr at +0x10)
  hkbStateMachine              its states (hkArray at +0x90 of pointers to hkbStateMachineStateInfo) and its wildcard
                               transitions (a hkbStateMachineTransitionInfoArray it points to)
  hkbStateMachineStateInfo     transitions (+0x50, a hkbStateMachineTransitionInfoArray), generator (+0x58),
                               name (+0x60), stateId (+0x68)
  hkbStateMachineTransitionInfoArray  transitions (hkArray at +0x10 of 0x48-byte hkbStateMachineTransitionInfo:
                               eventId +0x30, toStateId +0x34)
  hkbClipGenerator             animationName (+0x48)
  hkbBehaviorReferenceGenerator behaviorName (+0x48): another behaviour file
Every offset is checked against the fixups (a string or object pointer must be where it is read), so a layout mistake
shows as no result, not a wrong one. An event leads to the clips reachable (through any generator: selectors, blenders,
modifier generators, nested state machines, referenced behaviours) from each state a transition on that event enters.

    behavior_export.py <out events.txt> <Skyrim - Animations.bsa> <behaviour glob>...

Lines:  E <behaviour file> <event> first=<clip path> all=<clip path>,<clip path>,...   (clip paths as anims.txt has them;
        first = the clip the entered state starts with; all = every clip reachable from it; `ref:<behaviour file>` = a
        referenced behaviour, whose own start clip is its S line)
        S <behaviour file> <clip path or ref:...>     (the clip the graph starts in: its root generator's start state)
"""
import fnmatch
import importlib.util
import struct
import sys
from bisect import bisect_right
from pathlib import Path


def bsa_module():
    spec = importlib.util.spec_from_file_location("bsa", Path(__file__).with_name("bsa.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


class Pack:
    def __init__(self, b):
        self.b = b
        n = struct.unpack_from("<i", b, 0x14)[0]
        sec = {}
        for i in range(n):
            o = 0x40 + i * 0x30
            name = b[o:o + 20].split(b"\0")[0].decode()
            sec[name] = struct.unpack_from("<7I", b, o + 20)
        cs, ds = sec["__classnames__"][0], sec["__data__"]
        self.base = ds[0]
        start, local, glob, virt, exports = ds[0], ds[1], ds[2], ds[3], ds[4]
        self.local, self.glob, self.cls = {}, {}, {}
        lim = len(b)
        for p in range(start + local, min(start + glob, lim - 7), 8):
            s, d = struct.unpack_from("<II", b, p)
            if s != 0xFFFFFFFF:
                self.local[s] = d
        for p in range(start + glob, min(start + virt, lim - 11), 12):
            s, _, d = struct.unpack_from("<III", b, p)
            if s != 0xFFFFFFFF:
                self.glob[s] = d
        for p in range(start + virt, min(start + exports, lim - 11), 12):
            o, _, nm = struct.unpack_from("<III", b, p)
            if o != 0xFFFFFFFF:
                self.cls[o] = self.cstr(cs + nm).decode()
        self.starts = sorted(self.cls)
        # each object's outgoing pointers (its own fields and the storage it owns), in field order
        self.out = {}
        for src in sorted(self.glob):
            i = bisect_right(self.starts, src) - 1
            if i >= 0:
                self.out.setdefault(self.starts[i], []).append((src, self.glob[src]))

    def cstr(self, at):
        return self.b[at:self.b.index(b"\0", at)]

    def owner_end(self, obj):
        i = bisect_right(self.starts, obj)
        return self.starts[i] if i < len(self.starts) else 1 << 62

    def i32(self, off):
        return struct.unpack_from("<i", self.b, self.base + off)[0]

    def string(self, field):
        d = self.local.get(field)
        return None if d is None else self.cstr(self.base + d).decode("latin-1")

    def array(self, field):
        """(data offset, size) of an hkArray at `field` (the data pointer is a local fixup)."""
        d = self.local.get(field)
        return (d, self.i32(field + 8)) if d is not None else (None, 0)

    def edges(self, obj):
        """Every object this object (and the storage it owns) points to."""
        return [d for _, d in self.out.get(obj, [])]

    def of(self, name):
        return [o for o, c in self.cls.items() if c == name]


GENERATORS_STOP = {"hkbClipGenerator", "hkbBehaviorReferenceGenerator"}


def events_to_clips(p):
    """{event name: set of clip names or ('ref', behaviour)}"""
    names = []
    for o in p.of("hkbBehaviorGraphStringData"):
        d, n = p.array(o + 0x10)
        if d is not None:
            names = [p.string(d + 8 * k) for k in range(n)]
    states = {}  # stateInfo obj -> (stateId, generator)
    for o in p.of("hkbStateMachineStateInfo"):
        gen = p.glob.get(o + 0x58)
        states[o] = (p.i32(o + 0x68), gen)

    def transitions(arr_obj):
        out = []
        if arr_obj is None or p.cls.get(arr_obj) != "hkbStateMachineTransitionInfoArray":
            return out
        d, n = p.array(arr_obj + 0x10)
        for k in range(n if d is not None else 0):
            t = d + 0x48 * k
            out.append((p.i32(t + 0x30), p.i32(t + 0x34)))
        return out

    def clips_from(gen, seen):
        out = set()
        stack = [gen]
        while stack:
            g = stack.pop()
            if g is None or g in seen:
                continue
            seen.add(g)
            c = p.cls.get(g)
            if c == "hkbClipGenerator":
                s = p.string(g + 0x48)
                if s:
                    out.add(s)
                continue
            if c == "hkbBehaviorReferenceGenerator":
                s = p.string(g + 0x48)
                if s:
                    out.add(("ref", s))
                continue
            stack.extend(e for e in p.edges(g) if p.cls.get(e, "").startswith("hkb") and "Generator" in p.cls.get(e, "") or p.cls.get(e) in ("hkbStateMachineStateInfo", "hkbStateMachine"))
        return out

    def first_clip(gen, seen):
        """The clip the generator starts with: a state machine's start state (startStateId +0x68, else its first state),
        else the first generator it points to, depth first."""
        if gen is None or gen in seen:
            return None
        seen.add(gen)
        c = p.cls.get(gen)
        if c == "hkbClipGenerator":
            return p.string(gen + 0x48)
        if c == "hkbBehaviorReferenceGenerator":
            s = p.string(gen + 0x48)
            return ("ref", s) if s else None
        kids = p.out.get(gen, [])
        if c == "hkbStateMachine":
            mine = [d for _, d in kids if d in states]
            start = p.i32(gen + 0x68)
            pick = [d for d in mine if states[d][0] == start] or mine[:1]
            for st in pick:
                r = first_clip(states[st][1], seen)
                if r:
                    return r
            return None
        for _, d in kids:
            dc = p.cls.get(d, "")
            if dc in ("hkbStateMachineStateInfo",):
                r = first_clip(states[d][1], seen)
            elif "Generator" in dc or dc == "hkbStateMachine":
                r = first_clip(d, seen)
            else:
                continue
            if r:
                return r
        return None

    result, firsts = {}, {}
    for sm in p.of("hkbStateMachine"):
        # its states: the StateInfo objects its storage points to
        mine = {e: states[e] for e in p.edges(sm) if e in states}
        by_id = {sid: gen for _, (sid, gen) in mine.items()}
        trans = []
        for e in p.edges(sm):
            trans += transitions(e)  # the wildcard transitions
        for st in mine:
            trans += transitions(p.glob.get(st + 0x50))
        for ev, to in trans:
            if 0 <= ev < len(names) and to in by_id and names[ev]:
                result.setdefault(names[ev], set()).update(clips_from(by_id[to], set()))
                f = first_clip(by_id[to], set())
                if f and names[ev] not in firsts:
                    firsts[names[ev]] = f
    # the graph's own start clip (its root generator's), for a behaviour another graph references
    start = None
    for g in p.of("hkbBehaviorGraph"):
        for d in p.edges(g):
            if "Generator" in p.cls.get(d, "") or p.cls.get(d) == "hkbStateMachine":
                start = first_clip(d, set())
                if start:
                    break
    return result, firsts, start


def main():
    out, arc_path, globs = sys.argv[1], sys.argv[2], sys.argv[3:]
    arc = bsa_module().BSA(arc_path)
    keys = sorted({k for g in globs for k in arc.glob(g) if k.lower().endswith(".hkx")})
    lines, bad = [], 0
    for k in keys:
        try:
            p = Pack(arc.read(k))
            if not p.of("hkbBehaviorGraph"):
                continue
            ev, firsts, start = events_to_clips(p)
        except Exception:
            bad += 1
            continue
        kk = k.lower().replace("\\", "/")
        root = kk.split("/behaviors/")[0] + "/"

        def path(c):
            if isinstance(c, tuple):
                return "ref:" + root + c[1].lower().replace("\\", "/")
            return root + c.lower().replace("\\", "/")

        if start:
            lines.append(f"S {kk} {path(start)}")
        for name in sorted(ev):
            parts = []
            for c in sorted(ev[name], key=str):
                parts.append(path(c))
            first = path(firsts[name]) if firsts.get(name) else "-"
            if parts:
                lines.append(f"E {kk} {name} first={first} all={','.join(parts)}")
    Path(out).write_text("# events.txt: tools/re/behavior_export.py\n" + "\n".join(lines) + "\n")
    print(f"{len(lines)} event joins from {len(keys)} files ({bad} unreadable) -> {out}")


if __name__ == "__main__":
    main()
