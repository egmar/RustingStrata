#!/usr/bin/env python3
"""RustingStrata UI icon generator.

Emits icon.svg plus the PNG/ICO rasters from one shared geometry definition,
so the vector master and the rasters always match. No external SVG rasterizer
is required: the same math drives both the SVG paths and the PIL polygons.

Usage (from this directory):  python generate_icons.py
Requires: Python 3 + Pillow (py -m pip install pillow)
"""

import math
import os

from PIL import Image, ImageDraw

HERE = os.path.dirname(os.path.abspath(__file__))

# --- design constants (512x512 design space) -------------------------------
SIZE = 512
SS = 4  # supersampling factor for raster rendering
CORNER_RADIUS = 112
BG_TOP = (0x1E, 0x2F, 0x45)  # dark slate
BG_BOTTOM = (0x0A, 0x10, 0x1C)

# Wavy layer boundaries: (base_y, amplitude, wavelength, phase_radians).
# Band i lies between boundary i and boundary i+1.
BOUNDARIES = [
    (96, 16, 300.0, 0.0),
    (176, 20, 380.0, 1.1),
    (256, 14, 340.0, 2.5),
    (336, 18, 420.0, 0.6),
    (416, 16, 360.0, 3.3),
]
# Strata bands, top to bottom: rust/amber/copper tones alternating
# light/dark so the layers stay distinct at 16x16.
BAND_COLORS = ["#F2A65E", "#8A5A00", "#E8C078", "#A8641A"]

SAMPLE_STEP = 8  # px between polyline samples along each boundary


def boundary_y(index, x):
    base, amp, wavelength, phase = BOUNDARIES[index]
    return base + amp * math.sin(2.0 * math.pi * x / wavelength + phase)


def boundary_points(index):
    pts = []
    x = 0.0
    while x < SIZE:
        pts.append((x, boundary_y(index, x)))
        x += SAMPLE_STEP
    pts.append((float(SIZE), boundary_y(index, SIZE)))
    return pts


def band_polygon(band):
    """Polygon for band `band`: top boundary left-to-right, bottom right-to-left."""
    top = boundary_points(band)
    bottom = boundary_points(band + 1)
    return top + bottom[::-1]


def hex_rgb(h):
    h = h.lstrip("#")
    return tuple(int(h[i:i + 2], 16) for i in (0, 2, 4))


# --- raster rendering -------------------------------------------------------

def render(size):
    """Render the icon at `size` px (supersampled, then LANCZOS-downscaled)."""
    big = SIZE * SS
    img = Image.new("RGBA", (big, big), (0, 0, 0, 0))

    # vertical slate gradient background
    strip = Image.new("RGBA", (1, big))
    for y in range(big):
        t = y / (big - 1)
        rgb = tuple(round(BG_TOP[c] + (BG_BOTTOM[c] - BG_TOP[c]) * t) for c in range(3))
        strip.putpixel((0, y), rgb + (255,))
    img.paste(strip.resize((big, big)), (0, 0))

    # strata bands
    draw = ImageDraw.Draw(img)
    for band, color in enumerate(BAND_COLORS):
        poly = [(x * SS, y * SS) for x, y in band_polygon(band)]
        draw.polygon(poly, fill=hex_rgb(color) + (255,))

    # rounded-square mask (transparent outside the tile)
    mask = Image.new("L", (big, big), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        [0, 0, big - 1, big - 1], radius=CORNER_RADIUS * SS, fill=255
    )
    img.putalpha(mask)

    return img.resize((size, size), Image.LANCZOS)


# --- SVG emission -----------------------------------------------------------

def fmt(v):
    s = f"{v:.1f}"
    return s[:-2] if s.endswith(".0") else s


def svg_path(points):
    cmds = [f"M{fmt(points[0][0])} {fmt(points[0][1])}"]
    cmds += [f"L{fmt(x)} {fmt(y)}" for x, y in points[1:]]
    cmds.append("Z")
    return "".join(cmds)


def write_svg(path):
    bg_top = "#%02X%02X%02X" % BG_TOP
    bg_bottom = "#%02X%02X%02X" % BG_BOTTOM
    parts = [
        '<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512" viewBox="0 0 512 512">',
        "  <defs>",
        '    <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">',
        f'      <stop offset="0" stop-color="{bg_top}"/>',
        f'      <stop offset="1" stop-color="{bg_bottom}"/>',
        "    </linearGradient>",
        f'    <clipPath id="tile"><rect width="512" height="512" rx="{CORNER_RADIUS}"/></clipPath>',
        "  </defs>",
        '  <g clip-path="url(#tile)">',
        '    <rect width="512" height="512" fill="url(#bg)"/>',
    ]
    for band, color in enumerate(BAND_COLORS):
        parts.append(f'    <path d="{svg_path(band_polygon(band))}" fill="{color}"/>')
    parts += ["  </g>", "</svg>", ""]
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(parts))


# --- main -------------------------------------------------------------------

def main():
    write_svg(os.path.join(HERE, "icon.svg"))

    for size in (512, 256, 64, 32, 16):
        render(size).save(os.path.join(HERE, f"icon-{size}.png"), "PNG")

    # Multi-resolution ICO: pre-rendered frames embedded as PNG entries.
    frames = {s: render(s) for s in (16, 32, 48, 64, 128, 256)}
    frames[256].save(
        os.path.join(HERE, "icon.ico"),
        format="ICO",
        sizes=[(s, s) for s in (16, 32, 48, 64, 128, 256)],
        append_images=[frames[s] for s in (16, 32, 48, 64, 128)],
    )

    for name in sorted(os.listdir(HERE)):
        p = os.path.join(HERE, name)
        if os.path.isfile(p):
            print(f"{name}: {os.path.getsize(p)} bytes")


if __name__ == "__main__":
    main()
