#!/usr/bin/env python3
"""cell_inventory.py: every cell the game data defines, for the coverage of the cell bank (docs/design/world-stream.md).

    python3 cell_inventory.py DATA_DIR OUT.json

Writes {"worlds": {"<world form hex>": {"edid": ..., "cells": [[x, y, land, refs], ...]}}, "interiors": {"<cell form hex>": "<edid>"},
"cell_world": {"<exterior cell form hex>": "<world form hex>"}} (land: the cell has
terrain, refs: how many references it places; cell_world (r923): every outdoor cell's worldspace, its persistent cell included, which is
where a worldspace's load doors are placed: tools/install/collision.py finds each door's worldspace by it) over the official plugins in load
order (later plugins add cells; a cell is listed once). Form ids carry the load-order index of their plugin, as the rest of the pipeline's do.
Run on the machine that has the game data; it needs tools/nav/geometry.py beside it or in ../nav.
"""
import json
import os
import struct
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "nav"))
import geometry  # noqa: E402
from geometry import Plugin, _subrecords, _u32, _zstr  # noqa: E402


def walk(pl, off, end, out):
    """Top-level WRLD / CELL groups: world records with their exterior cells (XCLC grid), interior cells."""
    b = pl.buf
    world, cell, cur = None, None, None
    stack = [(off, end, None)]
    while stack:
        off, end, _ = stack.pop()
        while off < end:
            typ, size = b[off:off + 4], _u32(b, off + 4)
            if typ == b"GRUP":
                label, gtype = _u32(b, off + 8), struct.unpack_from("<i", b, off + 12)[0]
                if gtype == 1:
                    world = pl.rid(label)
                stack.append((off + size, end, None))
                off, end = off + 24, off + size
                continue
            rtyp, flags, fid, data, nxt = pl.record(off)
            off = nxt
            form = pl.rid(fid)
            if rtyp == b"WRLD":
                e = ""
                for st, d in _subrecords(data):
                    if st == b"EDID":
                        e = _zstr(d)
                out["worlds"].setdefault(f"{form:08X}", {"edid": e, "cells": {}})["edid"] = e
                world = None
            elif rtyp == b"CELL":
                cell, grid, edid, interior, cur = form, None, "", False, None
                for st, d in _subrecords(data):
                    if st == b"XCLC":
                        grid = struct.unpack_from("<ii", d, 0)
                    elif st == b"EDID":
                        edid = _zstr(d)
                    elif st == b"DATA" and len(d) >= 1:
                        interior = bool(d[0] & 1)
                if flags & 0x20:  # deleted
                    continue
                if interior:
                    out["interiors"][f"{form:08X}"] = edid
                elif world is not None:
                    out["cell_world"][f"{form:08X}"] = f"{world:08X}"
                if not interior and world is not None and grid is not None:
                    cur = out["worlds"].setdefault(f"{world:08X}", {"edid": "", "cells": {}})["cells"].setdefault(grid, [0, 0])
            elif rtyp == b"LAND" and cur is not None:
                cur[0] = 1
            elif rtyp in (b"REFR", b"ACHR", b"PGRE", b"PHZD") and cur is not None:
                cur[1] += 1


def main():
    data, dest = sys.argv[1], sys.argv[2]
    order = [p for p in geometry.PLUGINS if os.path.exists(os.path.join(data, p))]
    out = {"worlds": {}, "interiors": {}, "cell_world": {}}
    for name in order:
        pl = Plugin(os.path.join(data, name), order)
        for label, g0, g1 in pl.top_groups():
            if label in (b"WRLD", b"CELL"):
                walk(pl, g0 + 24, g1, out)
    for w in out["worlds"].values():
        w["cells"] = sorted([x, y, v[0], v[1]] for (x, y), v in w["cells"].items())
    json.dump(out, open(dest, "w"), separators=(",", ":"))
    n = sum(len(w["cells"]) for w in out["worlds"].values())
    print(f"{len(out['worlds'])} worldspaces, {n} exterior cells, {len(out['interiors'])} interior cells -> {dest}")


if __name__ == "__main__":
    main()
