#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Give the existing Twemoji COLR glyphs monochrome software fallbacks.

Run with fonttools 4.69.1 and skia-pathops 0.9.2, passing the source and
destination TTF paths. The original colour layers, shaping and advances stay
intact. The outline renderer sees contrasting cutouts for overlapping layers.
"""
import sys

import pathops
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont


def outline(layers, glyphs):
    ink = pathops.Path()
    for layer in layers:
        shape = pathops.Path()
        glyphs[layer.name].draw(shape.getPen())
        ink = pathops.op(ink, shape, pathops.PathOp.XOR)
    pen = TTGlyphPen(None)
    ink.draw(pen)
    return pen.glyph()


def main(source, destination):
    font = TTFont(source, recalcTimestamp=False)
    glyphs = font.getGlyphSet()
    colors = font['COLR'].ColorLayers
    if any(layer.name in colors for layers in colors.values() for layer in layers):
        raise ValueError('color bases must be separate from layer glyphs')
    for name, layers in colors.items():
        glyph = outline(layers, glyphs)
        if not glyph.numberOfContours:
            raise ValueError(f'empty fallback for {name}')
        glyph.recalcBounds(font['glyf'])
        advance, _ = font['hmtx'][name]
        font['hmtx'][name] = advance, glyph.xMin
        font['glyf'][name] = glyph
    font.save(destination)


if __name__ == '__main__':
    main(*sys.argv[1:])
