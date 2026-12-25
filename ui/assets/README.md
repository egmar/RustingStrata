# RustingStrata UI icon assets

The icon is a rounded dark-slate tile (vertical gradient `#1E2F45` → `#0A101C`, matching the web UI's dark theme) crossed by four wavy sedimentary strata bands in rust/amber/copper tones (`#F2A65E`, `#8A5A00`, `#E8C078`, `#A8641A`) — the "strata" of RustingStrata. The bands alternate light/dark so the layers stay distinguishable down to 16x16, and there is no text. `icon.svg` is the 512x512 vector master; the PNGs and the multi-resolution `icon.ico` (16/32/48/64/128/256 px frames) are rasters of the same geometry.

## Regenerating

All assets are produced by `generate_icons.py` in this directory, using only Python 3 + Pillow — no SVG rasterizer is needed because the script emits `icon.svg` and draws the rasters from the same shared geometry (boundary sine waves, colors, corner radius are constants at the top of the script). To regenerate, run from this directory:

```
python generate_icons.py
```

(If Pillow is missing: `py -m pip install pillow`.) Edit the constants at the top of the script to tweak colors or wave shapes, then re-run; it rewrites `icon.svg`, `icon-512.png`, `icon-256.png`, `icon-64.png`, `icon-32.png`, `icon-16.png`, and `icon.ico`.
