#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Write emoji of the bundled Twemoji font as SVG files for icons.slint.

usage: scripts/twemoji-svg.py OUT_DIR CODEPOINT...   (hex, e.g. 1f44d)
"""
import struct
import sys
from pathlib import Path

FONT = Path(__file__).parent.parent / "crates/molt-ui-window/ui/assets/fonts/Twemoji.Mozilla.ttf"
D = FONT.read_bytes()
T = {}
for i in range(struct.unpack_from(">H", D, 4)[0]):
    tag, _, off, _ = struct.unpack_from(">4sIII", D, 12 + 16 * i)
    T[tag.decode()] = off


def u16(o): return struct.unpack_from(">H", D, o)[0]
def i16(o): return struct.unpack_from(">h", D, o)[0]
def u32(o): return struct.unpack_from(">I", D, o)[0]


EM = u16(T["head"] + 18)
LONG = i16(T["head"] + 50)
ASCENT, DESCENT = i16(T["hhea"] + 4), i16(T["hhea"] + 6)
METRICS = u16(T["hhea"] + 34)


def glyph_of(code):
    for i in range(u16(T["cmap"] + 2)):
        sub = T["cmap"] + u32(T["cmap"] + 8 + 8 * i)
        if u16(sub) != 12:
            continue
        for g in range(u32(sub + 12)):
            first, last, start = struct.unpack_from(">III", D, sub + 16 + 12 * g)
            if first <= code <= last:
                return start + code - first
    sys.exit(f"{code:x}: not in the font")


def outline(gid):
    """The contours as lists of (x, y, on-curve)."""
    loca = T["loca"]
    a, b = (u32(loca + 4 * gid), u32(loca + 4 * gid + 4)) if LONG else (2 * u16(loca + 2 * gid), 2 * u16(loca + 2 * gid + 2))
    if a == b:
        return []
    o = T["glyf"] + a
    n = i16(o)
    if n < 0:
        sys.exit("a composite glyph")
    ends = [u16(o + 10 + 2 * i) for i in range(n)]
    p = o + 10 + 2 * n
    p += 2 + u16(p)
    flags = []
    while len(flags) <= ends[-1]:
        f = D[p]
        p += 1
        flags.append(f)
        if f & 8:
            flags += [f] * D[p]
            p += 1
    axes = []
    for short, same in ((2, 16), (4, 32)):
        v, out = 0, []
        for f in flags:
            if f & short:
                v += D[p] if f & same else -D[p]
                p += 1
            elif not f & same:
                v += i16(p)
                p += 2
            out.append(v)
        axes.append(out)
    pts = [(x, y, f & 1) for x, y, f in zip(*axes, flags)]
    return [pts[s:e + 1] for s, e in zip([0] + [e + 1 for e in ends], ends)]


def path(gid, dx):
    def at(q): return f"{q[0] + dx:g} {ASCENT - q[1]:g}"
    def mid(q, r): return ((q[0] + r[0]) / 2, (q[1] + r[1]) / 2, 1)
    d = ""
    for c in outline(gid):
        k = next((i for i, q in enumerate(c) if q[2]), None)
        c = [mid(c[-1], c[0])] + c if k is None else c[k:] + c[:k]
        d += "M" + at(c[0])
        for i, q in enumerate(c[1:], 1):
            nxt = c[(i + 1) % len(c)]
            if q[2]:
                d += "L" + at(q)
            else:
                d += "Q" + at(q) + " " + at(nxt if nxt[2] else mid(q, nxt))
        d += "Z"
    return d


def svg(code):
    gid, colr, cpal = glyph_of(code), T["COLR"], T["CPAL"]
    bases, layers = colr + u32(colr + 4), colr + u32(colr + 8)
    first, count = next(((u16(b + 2), u16(b + 4)) for b in (bases + 6 * i for i in range(u16(colr + 2))) if u16(b) == gid), (0, 0))
    if not count:
        sys.exit(f"{code:x}: no colour layers")
    top = (ASCENT - DESCENT - EM) // 2
    out = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 {top} {EM} {EM}">'
    for i in range(first, first + count):
        layer = u16(layers + 4 * i)
        b, g, r, a = D[cpal + u32(cpal + 8) + 4 * (u16(cpal + 12) + u16(layers + 4 * i + 2)):][:4]
        lsb = i16(T["hmtx"] + 4 * layer + 2) if layer < METRICS else 0
        xs = [q[0] for c in outline(layer) for q in c]
        dx = lsb - min(xs) if xs and layer < METRICS else 0
        see = f' fill-opacity="{a / 255:.3g}"' if a < 255 else ""
        out += f'<path fill="#{r:02x}{g:02x}{b:02x}"{see} d="{path(layer, dx)}"/>'
    return out + "</svg>\n"


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    for arg in sys.argv[2:]:
        (Path(sys.argv[1]) / f"{arg}.svg").write_text(svg(int(arg, 16)))
