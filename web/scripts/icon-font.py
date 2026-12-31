# /// script
# dependencies = ["fonttools==4.69.1", "brotli", "skia-pathops"]
# ///
"""Builds web/src/assets/icons.woff2 from icons.json.

The icons are drawn in the Figma file "Busbar brand and dashboard", page Icons,
on a 24 unit grid. Each name is a ligature, so markup writes the name as text.
The font is committed; run this only after changing icons.json:

    uv run web/scripts/icon-font.py
"""

import json
from pathlib import Path

import pathops
from fontTools.feaLib.builder import addOpenTypeFeaturesFromString
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.cu2quPen import Cu2QuPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.svgLib.path import parse_path

UNITS = 960
SCALE = UNITS / 24
WEB = Path(__file__).resolve().parent.parent

data = json.loads((WEB / "scripts/icons.json").read_text())
names = data["icons"]
ligatures = {name: name for name in names} | data["aliases"]


def outline(icon):
    path = pathops.Path()
    if icon["stroke"]:
        parse_path(icon["stroke"], path.getPen(glyphSet=None))
        path.stroke(2, pathops.LineCap.BUTT_CAP, pathops.LineJoin.MITER_JOIN, 8)
    if icon["fill"]:
        solid = pathops.Path()
        parse_path(icon["fill"], solid.getPen(glyphSet=None))
        path.addPath(solid)
    path.simplify(fix_winding=True)
    pen = TTGlyphPen(None)
    # SVG grows downwards, a font upwards.
    path.draw(TransformPen(Cu2QuPen(pen, 1.0), (SCALE, 0, 0, -SCALE, 0, UNITS)))
    return pen.glyph()


letters = sorted({c for name in ligatures for c in name})
char = {c: f"char_{ord(c):x}" for c in letters}
empty = TTGlyphPen(None).glyph()
glyphs = {".notdef": empty, "space": empty}
glyphs |= {char[c]: empty for c in letters}
glyphs |= {f"icon_{name}": outline(icon) for name, icon in names.items()}

font = FontBuilder(UNITS, isTTF=True)
font.setupGlyphOrder(list(glyphs))
font.setupCharacterMap({32: "space"} | {ord(c): char[c] for c in letters})
font.setupGlyf(glyphs)
# The left side bearing must match the outline's xMin. With 0, rasterizers
# translate each glyph left by its xMin, so icons whose ink does not start at
# the left edge of the 24-unit grid render off-centre (the ellipsis glyphs
# were the visible case).
metrics = {}
for name, glyph in glyphs.items():
    if name.startswith("icon_") and glyph.numberOfContours != 0:
        glyph.recalcBounds(font["glyf"])
        metrics[name] = (UNITS, glyph.xMin)
    else:
        metrics[name] = (UNITS if name.startswith("icon_") else 0, 0)
font.setupHorizontalMetrics(metrics)
font.setupHorizontalHeader(ascent=UNITS, descent=0)
font.setupOS2(sTypoAscender=UNITS, sTypoDescender=0, usWinAscent=UNITS, usWinDescent=0)
font.setupNameTable({"familyName": "Dashboard Icons", "styleName": "Regular"})
font.setupPost(keepGlyphNames=False)
rules = "\n".join(
    f"  sub {' '.join(char[c] for c in lig)} by icon_{target};"
    for lig, target in sorted(ligatures.items(), key=lambda kv: -len(kv[0]))
)
addOpenTypeFeaturesFromString(font.font, f"feature liga {{\n{rules}\n}} liga;")
font.font["head"].created = font.font["head"].modified = 0
font.font.recalcTimestamp = False
font.font.flavor = "woff2"
out = WEB / "src/assets/icons.woff2"
font.save(out)
print(f"{out.name}: {len(names)} icons, {len(ligatures)} names, {out.stat().st_size} bytes")
