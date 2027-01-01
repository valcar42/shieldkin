#!/usr/bin/env python3
"""Compiled Papyrus (.pex, Skyrim: big-endian, version 3.x) reader, disassembler and native-call
inventory, written from the publicly documented file format. First step of porting Skyrim's quest
scripts to the server-side runtime (docs/design/world-model.md).

  pex.py dis <file.pex>                       disassemble one script
  pex.py natives <scripts dir> [--quests]     every native call the scripts make (porting surface)
"""
import struct, sys
from collections import Counter, defaultdict
from pathlib import Path

OPS = [  # (name, fixed args, varargs?)
    ("nop", 0, False), ("iadd", 3, False), ("fadd", 3, False), ("isub", 3, False), ("fsub", 3, False),
    ("imul", 3, False), ("fmul", 3, False), ("idiv", 3, False), ("fdiv", 3, False), ("imod", 3, False),
    ("not", 2, False), ("ineg", 2, False), ("fneg", 2, False), ("assign", 2, False), ("cast", 2, False),
    ("cmp_eq", 3, False), ("cmp_lt", 3, False), ("cmp_le", 3, False), ("cmp_gt", 3, False), ("cmp_ge", 3, False),
    ("jmp", 1, False), ("jmpt", 2, False), ("jmpf", 2, False), ("callmethod", 3, True), ("callparent", 2, True),
    ("callstatic", 3, True), ("return", 1, False), ("strcat", 3, False), ("propget", 3, False), ("propset", 3, False),
    ("array_create", 2, False), ("array_length", 2, False), ("array_getelement", 3, False),
    ("array_setelement", 3, False), ("array_findelement", 4, False), ("array_rfindelement", 4, False),
]


class Reader:
    def __init__(self, b): self.b, self.p = b, 0
    def u8(self): v = self.b[self.p]; self.p += 1; return v
    def u16(self): v = struct.unpack_from(">H", self.b, self.p)[0]; self.p += 2; return v
    def u32(self): v = struct.unpack_from(">I", self.b, self.p)[0]; self.p += 4; return v
    def i32(self): v = struct.unpack_from(">i", self.b, self.p)[0]; self.p += 4; return v
    def f32(self): v = struct.unpack_from(">f", self.b, self.p)[0]; self.p += 4; return v
    def u64(self): v = struct.unpack_from(">Q", self.b, self.p)[0]; self.p += 8; return v
    def wstr(self): n = self.u16(); v = self.b[self.p:self.p + n].decode("cp1252"); self.p += n; return v


class Pex:
    def __init__(self, data):
        r = Reader(data)
        assert r.u32() == 0xFA57C0DE, "not a Skyrim .pex"
        self.major, self.minor, self.game = r.u8(), r.u8(), r.u16()
        r.u64(); self.source, self.user, self.machine = r.wstr(), r.wstr(), r.wstr()
        self.strings = [r.wstr() for _ in range(r.u16())]
        s = self.strings
        if r.u8():  # debug info
            r.u64()
            for _ in range(r.u16()):
                r.u16(); r.u16(); r.u16(); r.u8(); n = r.u16(); r.p += 2 * n
        for _ in range(r.u16()):  # user flags
            r.u16(); r.u8()
        self.objects = []
        for _ in range(r.u16()):
            name = s[r.u16()]; r.u32()
            obj = {"name": name, "parent": s[r.u16()], "doc": s[r.u16()], "flags": r.u32(), "auto_state": s[r.u16()],
                   "variables": [], "properties": [], "states": {}}
            for _ in range(r.u16()):
                obj["variables"].append({"name": s[r.u16()], "type": s[r.u16()], "flags": r.u32(), "value": self.value(r)})
            for _ in range(r.u16()):
                prop = {"name": s[r.u16()], "type": s[r.u16()], "doc": s[r.u16()], "uflags": r.u32()}
                flags = r.u8()
                prop["flags"] = flags
                if flags & 4:
                    prop["auto_var"] = s[r.u16()]
                else:
                    if flags & 1: prop["get"] = self.function(r)
                    if flags & 2: prop["set"] = self.function(r)
                obj["properties"].append(prop)
            for _ in range(r.u16()):
                state = s[r.u16()]
                fns = {}
                for _ in range(r.u16()):
                    fname = s[r.u16()]
                    fns[fname] = self.function(r)
                obj["states"][state] = fns
            self.objects.append(obj)

    def value(self, r):
        t = r.u8()
        if t == 0: return None
        if t == 1: return ("id", self.strings[r.u16()])
        if t == 2: return ("str", self.strings[r.u16()])
        if t == 3: return ("int", r.i32())
        if t == 4: return ("float", r.f32())
        if t == 5: return ("bool", bool(r.u8()))
        raise ValueError(f"bad value type {t}")

    def function(self, r):
        s = self.strings
        fn = {"returns": s[r.u16()], "doc": s[r.u16()], "uflags": r.u32()}
        flags = r.u8()
        fn["global"], fn["native"] = bool(flags & 1), bool(flags & 2)
        fn["params"] = [(s[r.u16()], s[r.u16()]) for _ in range(r.u16())]
        fn["locals"] = [(s[r.u16()], s[r.u16()]) for _ in range(r.u16())]
        code = []
        for _ in range(r.u16()):
            op = r.u8()
            name, n, var = OPS[op]
            args = [self.value(r) for _ in range(n)]
            if var:
                cnt = self.value(r)
                args += [self.value(r) for _ in range(cnt[1])]
            code.append((name, args))
        fn["code"] = code
        return fn

    def functions(self):
        for obj in self.objects:
            for state, fns in obj["states"].items():
                for fname, fn in fns.items():
                    yield obj, state, fname, fn
            for prop in obj["properties"]:
                for k in ("get", "set"):
                    if k in prop:
                        yield obj, "", f"{prop['name']}.{k}", prop[k]


def load(path):
    return Pex(Path(path).read_bytes())


def fmt(v):
    if v is None: return "none"
    k, x = v
    return f'"{x}"' if k == "str" else str(x)


def dis(path):
    p = load(path)
    for obj in p.objects:
        print(f"scriptname {obj['name']} extends {obj['parent']}")
        for prop in obj["properties"]:
            print(f"  property {prop['type']} {prop['name']}" + (" auto" if prop['flags'] & 4 else ""))
        for o, state, fname, fn in p.functions():
            sig = ", ".join(f"{t} {n}" for n, t in fn["params"])
            print(f"\n  {fn['returns'] or 'void'} {fname}({sig}){' native' if fn['native'] else ''}{' global' if fn['global'] else ''}"
                  + (f"  [state {state}]" if state else ""))
            for i, (op, args) in enumerate(fn["code"]):
                print(f"    {i:3} {op:18} {' '.join(fmt(a) for a in args)}")


class Classes:
    """Script hierarchy, to resolve which calls end in an engine-native function."""
    def __init__(self, folder):
        self.folder, self.cache = Path(folder), {}

    def get(self, name):
        key = name.lower()
        if key not in self.cache:
            f = self.folder / f"{key}.pex"
            self.cache[key] = load(f) if f.exists() else None
        return self.cache[key]

    def resolve(self, cls, method, static=False):
        """-> (defining class, function) walking up the parents, or (None, None)."""
        seen = 0
        while cls and seen < 32:
            seen += 1
            p = self.get(cls)
            if not p:
                return None, None
            obj = p.objects[0]
            for fname, fn in obj["states"].get("", {}).items():
                if fname.lower() == method.lower():
                    fn["_name"] = fname  # canonical spelling (Papyrus is case-insensitive)
                    return obj["name"], fn
            cls = obj["parent"]
        return None, None


def var_types(obj, fn):
    t = {n.lower(): ty for n, ty in fn["params"] + fn["locals"]}
    t.update({v["name"].lower(): v["type"] for v in obj["variables"]})
    t["self"] = obj["name"]
    return t


def calls(p):
    """Every call site: (caller object, call kind, target class or None, method)."""
    for obj, state, fname, fn in p.functions():
        types = var_types(obj, fn)
        for op, args in fn["code"]:
            if op == "callmethod":
                method, target = args[0][1], args[1]
                cls = types.get(target[1].lower()) if target and target[0] == "id" else None
                yield obj, "method", cls, method
            elif op == "callstatic":
                yield obj, "static", args[0][1], args[1][1]
            elif op == "callparent":
                yield obj, "parent", obj["parent"], args[0][1]


def natives(folder, quests_only=False):
    folder = Path(folder)
    classes = Classes(folder)
    files = sorted(folder.glob("*.pex"))
    if quests_only:
        files = [f for f in files if f.name.lower().startswith(("qf_", "tif_", "sf_"))]
    native_calls, by_scripts, unresolved, ops = Counter(), defaultdict(set), Counter(), Counter()
    bad = 0
    for f in files:
        try:
            p = load(f)
        except Exception as e:
            bad += 1
            continue
        for obj, state, fname, fn in p.functions():
            for op, _ in fn["code"]:
                ops[op] += 1
        for obj, kind, cls, method in calls(p):
            if not cls:
                unresolved[method] += 1
                continue
            owner, fn = classes.resolve(cls, method)
            if fn is None:
                unresolved[f"{cls}.{method}"] += 1
            elif fn["native"]:
                key = f"{owner}.{fn['_name']}"
                native_calls[key] += 1
                by_scripts[key].add(f.stem)
    print(f"{len(files)} scripts ({bad} unreadable); {sum(ops.values())} instructions; "
          f"{len(native_calls)} distinct natives called {sum(native_calls.values())} times; {sum(unresolved.values())} unresolved call sites")
    total = sum(len(v) for v in by_scripts.values())
    print("\nnative                                         call sites  scripts")
    for key, n in sorted(native_calls.items(), key=lambda kv: -len(by_scripts[kv[0]])):
        print(f"{key:46} {n:10}  {len(by_scripts[key]):7}")
    print("\nopcodes:", ", ".join(f"{k} {v}" for k, v in ops.most_common()))
    if unresolved:
        print("\nunresolved (top 15):", ", ".join(f"{k} {v}" for k, v in unresolved.most_common(15)))


if __name__ == "__main__":
    if sys.argv[1] == "dis":
        dis(sys.argv[2])
    elif sys.argv[1] == "natives":
        natives(sys.argv[2], "--quests" in sys.argv)
