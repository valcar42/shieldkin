#!/usr/bin/env python3
"""notices.py (r1128): writes THIRD_PARTY_NOTICES.md, the licences of what is linked into the two programs, from what is on this machine:
server-rs/Cargo.lock and the crates' own packages in ~/.cargo/registry, ENet's and CommonLibSSE-NG's own licence files (submodules).

    python3 tools/install/notices.py [--submodules <a checkout with client/lib/commonlibsse-ng and third_party/enet filled>]

Every line is copied from a package, none is from memory; what is not on this machine is listed under "Not verified". The vcpkg
libraries' texts are added to the game archive by client/scripts/package.sh from the build that linked them. test_pack.py fails when
Cargo.lock names a crate that the file does not.
"""
import argparse, glob, os, re, tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
OUT = os.path.join(ROOT, "THIRD_PARTY_NOTICES.md")
LIC = re.compile(r"(?i)^(licen[sc]e|copying|notice|unlicense)")
COPY = re.compile(r"^\W*(?:Copyright|COPYRIGHT)\s+(?:\([cC]\)|©|\d|(?!License|Notice|Owner)[A-Z]).*")


def crates():
    with open(os.path.join(ROOT, "server-rs", "Cargo.lock"), "rb") as f:
        return [(p["name"], p["version"]) for p in tomllib.load(f)["package"] if "source" in p]


def text(p):
    with open(p, encoding="utf-8", errors="replace") as f:
        return f.read().strip()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--submodules", default=ROOT)
    sub = ap.parse_args().submodules
    reg = glob.glob(os.path.expanduser("~/.cargo/registry/src/*"))
    rows, unsure, full = [], [], {}
    for n, v in crates():
        d = next((x for r in reg if os.path.isdir(x := os.path.join(r, f"{n}-{v}"))), None)
        if not d:
            rows.append(f"- {n} {v}: licence NOT VERIFIED")
            unsure.append(f"{n} {v}: its package is not on the machine that wrote this file")
            continue
        with open(os.path.join(d, "Cargo.toml"), "rb") as f:
            p = tomllib.load(f)["package"]
        files = sorted(f for f in os.listdir(d) if LIC.match(f) and os.path.isfile(os.path.join(d, f)))
        notes = []
        for f in files:
            t = text(os.path.join(d, f))
            for l in t.splitlines():
                l = l.strip()
                if COPY.match(l) and "[yyyy]" not in l and "{yyyy}" not in l and l not in notes and len(l) < 200:
                    notes.append(l)
            for key, mark in (("Apache License 2.0", "Version 2.0, January 2004"), ("MIT License", "Permission is hereby granted, free of charge"), ("zlib License", "This software is provided 'as-is'"),
                              ("Boost Software License 1.0", "Boost Software License - Version 1.0"), ("Unicode License v3", "UNICODE LICENSE V3")):
                if mark in t and (key not in full or len(t) < len(full[key][1])):
                    full[key] = (f"as in {n} {v}, {f}", t)
        rows.append(f"- {n} {v}: {p.get('license', 'not stated')}" + "".join(f"\n  - {x}" for x in notes))
        if not files:
            unsure.append(f"{n} {v}: its package has no licence file; the licence is the one its Cargo.toml states")
    out = ["# Third-party notices", "", "Shield-Kin is GPL-3.0-or-later (see LICENSE). Its programs also contain the works below, each under its own licence.",
           "Written by tools/install/notices.py from the packages themselves.", "", "## In the server and in the game plugin: Rust crates", "",
           "Every crate of server-rs/Cargo.lock. Some are only used while building, or by our own tools.", "", *rows, "", "## C and C++ libraries", ""]
    enet = os.path.join(sub, "third_party", "enet", "LICENSE")
    clib = os.path.join(sub, "client", "lib", "commonlibsse-ng")
    blocks = [("ENet (both programs)", enet), ("CommonLibSSE-NG (the game plugin): GPL-3.0-or-later with the exceptions below; the GPL's text is in LICENSE", os.path.join(clib, "EXCEPTIONS.md")),
              ("CommonLibSSE, the earlier work CommonLibSSE-NG is based on", os.path.join(clib, "licenses", "LICENSE-MIT.txt")),
              ("Hacker Disassembler Engine 64, a file in CommonLibSSE-NG", os.path.join(clib, "licenses", "LICENSE-hde64.txt"))]
    for title, p in blocks:
        out += [f"### {title}", "", "```", text(p), "```", ""]
    out += ["## Not verified", "", *(f"- {u}" for u in unsure),
            "- spdlog, fmt, DirectXTK, rapidcsv and the other vcpkg packages of the game plugin: their texts are not on the machine that wrote this file.",
            "  client/scripts/package.sh adds each one's own copyright file from the build that linked it.",
            "- OpenVR's headers (a submodule of CommonLibSSE-NG), the Rust standard library and Microsoft's C and C++ runtime (linked in statically):",
            "  used, their texts not collected here.", "", "## Licence texts", ""]
    for k in sorted(full):
        out += [f"### {k} ({full[k][0]})", "", "```", full[k][1], "```", ""]
    with open(OUT, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(out))
    print(f"{OUT}: {len(rows)} crates, {len(unsure)} not verified, texts: {', '.join(sorted(full))}")


if __name__ == "__main__":
    main()
