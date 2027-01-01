#!/usr/bin/env python3
"""helgen.py: Helgen as a navigation test bench (engine-free). The game's own navmesh for the town (the server
cache's navmesh.bin, from the player's game files), the places MQ101 sends players, and the spots runs found hard.

    python3 tools/nav/helgen.py map [out.png]      top-down map: walkable surface by height, walls, the story's places

Bots got lost here in the game (the tower climb, the jump to the inn, the inn's upper floor the game has no navmesh
for); this is where their way through is worked out, hundreds of runs at a time, before the game sees it.
"""
import math
import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "linux"))
from navpath import Navmeshes, _height_at  # noqa: E402

NAVMESH = os.environ.get("SK_NAVMESH", "/tmp/claude-501/catalog/navmesh.bin")
WORLD = 0x3C  # Tamriel
BOUNDS = (13000.0, -85500.0, 18500.0, -77500.0)  # x0, y0, x1, y1: Helgen

# Where MQ101 sends players (marker positions from runs), and where bots struggled.
PLACES = {
    "line-up": (14548, -81376, 8224),
    "tower top (Ralof)": (15010, -83324, 9062),
    "inn landing": (15659, -83662, 8712),
    "Hadvar waits": (17347, -82417, 8341),
    "keep (Hadvar's door)": (16477, -78474, 8184),
}
TROUBLE = {
    "debris (blocked)": (16084, -83674, 8406),
    "tower base": (14878, -82798, 8298),
}


class Helgen:
    """The town's triangles, with walls (edges with nothing across) and neighbours."""

    def __init__(self, path=NAVMESH):
        self.nav = Navmeshes(path)
        x0, y0, x1, y1 = BOUNDS
        self.tris = []  # (mesh, tri, [(x,y,z) * 3])
        ks = set()
        for gx in range(math.floor(x0 / 4096), math.floor(x1 / 4096) + 1):
            for gy in range(math.floor(y0 / 4096), math.floor(y1 / 4096) + 1):
                ks.update(self.nav.by_grid.get((WORLD, gx, gy), []))
        for k in sorted(ks):
            m = self.nav._load(k)
            for ti in range(len(m.tris)):
                q = self.nav.points(k, ti)
                cx, cy = sum(v[0] for v in q) / 3, sum(v[1] for v in q) / 3
                if x0 <= cx <= x1 and y0 <= cy <= y1:
                    self.tris.append((k, ti, q))
        self.index = {(k, ti): i for i, (k, ti, _) in enumerate(self.tris)}
        # A 256-unit grid of triangles, so "what's under me" is a handful of checks, not thousands; the game's
        # navmesh object answers through it for everything in town (the brain's route planning included).
        self.grid = {}
        for i, (k, ti, q) in enumerate(self.tris):
            xs, ys = [v[0] for v in q], [v[1] for v in q]
            for gx in range(math.floor(min(xs) / 256), math.floor(max(xs) / 256) + 1):
                for gy in range(math.floor(min(ys) / 256), math.floor(max(ys) / 256) + 1):
                    self.grid.setdefault((gx, gy), []).append(i)
        slow_locate, slow_nearest = self.nav.locate, self.nav.nearest

        def locate(world, cell, p, max_dz=200.0):
            if world != WORLD or not (x0 <= p[0] <= x1 and y0 <= p[1] <= y1):
                return slow_locate(world, cell, p, max_dz)
            best = None
            for i in self.grid.get((math.floor(p[0] / 256), math.floor(p[1] / 256)), []):
                k, ti, q = self.tris[i]
                z = _height_at(q, p[0], p[1])
                if z is not None and abs(z - p[2]) <= max_dz and (best is None or abs(z - p[2]) < abs(best[2] - p[2])):
                    best = (k, ti, z)
            return best

        def nearest(world, cell, p, radius=400.0):
            if world != WORLD or not (x0 <= p[0] <= x1 and y0 <= p[1] <= y1):
                return slow_nearest(world, cell, p, radius)
            best, bd = None, 1e18
            r = math.ceil(radius / 256)
            gx0, gy0 = math.floor(p[0] / 256), math.floor(p[1] / 256)
            for gx in range(gx0 - r, gx0 + r + 1):
                for gy in range(gy0 - r, gy0 + r + 1):
                    for i in self.grid.get((gx, gy), []):
                        k, ti, q = self.tris[i]
                        c = tuple(sum(v[j] for v in q) / 3 for j in range(3))
                        if abs(c[0] - p[0]) > radius or abs(c[1] - p[1]) > radius or abs(c[2] - p[2]) > 150:
                            continue
                        d = math.dist(c, p)
                        if d < bd:
                            best, bd = (k, ti, c[2]), d
            return best

        self.nav.locate, self.nav.nearest = locate, nearest

    def walls(self):
        """Edges with no neighbour: walls, ledges, holes."""
        out = []
        for k, ti, q in self.tris:
            t = self.nav._load(k).tris[ti]
            for e in range(3):
                if t[3 + e] < 0:
                    out.append((q[e], q[(e + 1) % 3]))
        return out


def draw_map(h, out, trails=(), extra=None, labels=True):
    from PIL import Image, ImageDraw

    x0, y0, x1, y1 = BOUNDS
    s = 8.0  # game units per pixel
    W, H = int((x1 - x0) / s), int((y1 - y0) / s)
    img = Image.new("RGB", (W, H), (20, 20, 24))
    d = ImageDraw.Draw(img)
    px = lambda p: ((p[0] - x0) / s, (y1 - p[1]) / s)  # north up
    zs = [v[2] for _, _, q in h.tris for v in q]
    zlo, zhi = min(zs), max(zs)
    for k, ti, q in h.tris:
        z = sum(v[2] for v in q) / 3
        f = (z - zlo) / max(1.0, zhi - zlo)
        col = (int(40 + 200 * f), int(90 + 120 * (1 - abs(f - 0.5) * 2)), int(220 - 180 * f))
        d.polygon([px(v) for v in q], fill=col)
    for a, b in h.walls():
        d.line([px(a), px(b)], fill=(0, 0, 0), width=1)
    for trail, col in trails:
        if len(trail) > 1:
            d.line([px(p) for p in trail], fill=col, width=2)
    for name, p in ({**PLACES, **(extra or {})} if labels else {}).items():
        x, y = px(p)
        d.ellipse([x - 5, y - 5, x + 5, y + 5], outline=(255, 255, 255), width=2)
        d.text((x + 7, y - 6), name, fill=(255, 255, 255))
    for name, p in (TROUBLE if labels else {}).items():
        x, y = px(p)
        d.line([x - 6, y - 6, x + 6, y + 6], fill=(255, 60, 60), width=3)
        d.line([x - 6, y + 6, x + 6, y - 6], fill=(255, 60, 60), width=3)
        d.text((x + 7, y - 6), name, fill=(255, 120, 120))
    labels and d.text((6, 6), f"Helgen navmesh: {len(h.tris)} triangles, height {zlo:.0f}-{zhi:.0f} (blue low, red high); black: walls/edges", fill=(255, 255, 255))
    img.save(out)
    return out


if __name__ == "__main__":
    cmd = sys.argv[1] if len(sys.argv) > 1 else "map"
    h = Helgen()
    if cmd == "map":
        print(draw_map(h, sys.argv[2] if len(sys.argv) > 2 else "/tmp/claude-501/helgen.png"), len(h.tris), "triangles")
