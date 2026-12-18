#!/usr/bin/env python3
"""Give the CI Companion build a flat app icon when Xcode cannot compile AppIcon.icon.

AppIcon.icon is authored with Xcode 27's Icon Composer (design generation 27).
Older actool versions exit with status 255 exporting it, which fails the
archive. On those runners this script renders the icon's layers with resvg into
one 1024 px PNG, writes it as CIAppIcon.xcassets/AppIcon.appiconset and points
project.yml at that catalog before XcodeGen runs. The flat image approximates
the glass rendering; with Xcode 27 or newer the script changes nothing.

Usage: companion_flat_app_icon.py [--force]
"""

import argparse
import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
COMPANION = ROOT / "apps/companion"
APPLE = COMPANION / "apple"
ICON = APPLE / "AppIcon.icon"
CATALOG = APPLE / "CIAppIcon.xcassets"
SIZE = 1024
MINIMUM_XCODE = 27


def xcode_major() -> int:
    version = subprocess.check_output(["xcodebuild", "-version"], text=True)
    match = re.search(r"^Xcode (\d+)", version, re.MULTILINE)
    if not match:
        raise SystemExit(f"Cannot read the Xcode version from: {version!r}")
    return int(match.group(1))


def color(value: str) -> tuple[str, float]:
    """An extended-srgb:r,g,b,a string as an SVG color and opacity."""
    space, _, numbers = value.partition(":")
    if space not in ("extended-srgb", "srgb"):
        raise SystemExit(f"Unsupported color space in icon.json: {value}")
    r, g, b, a = (float(n) for n in numbers.split(","))
    channel = lambda c: max(0, min(255, round(c * 255)))
    return f"#{channel(r):02x}{channel(g):02x}{channel(b):02x}", a


def default(specializations: list[dict]):
    """The value without an appearance (the light rendering)."""
    for item in specializations or []:
        if "appearance" not in item:
            return item["value"]
    return None


def gradient(element_id: str, fill: dict) -> str:
    stops = fill["linear-gradient"]
    parts = []
    for index, value in enumerate(stops):
        rgb, alpha = color(value)
        offset = index / (len(stops) - 1) if len(stops) > 1 else 0
        parts.append(f'<stop offset="{offset:g}" stop-color="{rgb}" stop-opacity="{alpha:g}"/>')
    return f'<linearGradient id="{element_id}" x1="0" y1="0" x2="0" y2="1">{"".join(parts)}</linearGradient>'


def composite(manifest: dict) -> str:
    """One SVG stacking the icon's groups back to front (icon.json lists the front first)."""
    defs, body = [], []
    background = default(manifest.get("fill-specializations"))
    if background and "linear-gradient" in background:
        defs.append(gradient("background", background))
        body.append(f'<rect width="{SIZE}" height="{SIZE}" fill="url(#background)"/>')
    else:
        body.append(f'<rect width="{SIZE}" height="{SIZE}" fill="#000000"/>')
    count = 0
    for group in reversed(manifest["groups"]):
        group_opacity = group.get("opacity", 1)
        layers = []
        for layer in reversed(group["layers"]):
            name = layer.get("image-name") or default(layer.get("image-name-specializations"))
            if not name:
                continue
            if not (ICON / "Assets" / name).is_file():
                raise SystemExit(f"icon.json names a missing layer: {name}")
            opacity = layer.get("opacity", 1)
            href = f'href="{name}" width="{SIZE}" height="{SIZE}"'
            fill = default(layer.get("fill-specializations"))
            if fill and "linear-gradient" in fill:
                count += 1
                defs.append(gradient(f"fill{count}", fill))
                defs.append(f'<mask id="mask{count}" mask-type="alpha"><image {href}/></mask>')
                layers.append(f'<rect width="{SIZE}" height="{SIZE}" fill="url(#fill{count})" '
                              f'mask="url(#mask{count})" opacity="{opacity:g}"/>')
            else:
                layers.append(f'<image {href} opacity="{opacity:g}"/>')
        body.append(f'<g opacity="{group_opacity:g}">{"".join(layers)}</g>')
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{SIZE}" height="{SIZE}" '
            f'viewBox="0 0 {SIZE} {SIZE}"><defs>{"".join(defs)}</defs>{"".join(body)}</svg>')


def render(svg: str, png: Path) -> None:
    with tempfile.TemporaryDirectory() as scratch:
        source = Path(scratch) / "AppIcon.svg"
        source.write_text(svg)
        subprocess.run(["mise", "exec", "--", "resvg", "--resources-dir", str(ICON / "Assets"),
                        "-w", str(SIZE), "-h", str(SIZE), str(source), str(png)],
                       cwd=COMPANION, check=True)


def write_catalog() -> None:
    icon_set = CATALOG / "AppIcon.appiconset"
    icon_set.mkdir(parents=True, exist_ok=True)
    info = {"author": "xcode", "version": 1}
    (CATALOG / "Contents.json").write_text(json.dumps({"info": info}, indent=2) + "\n")
    render(composite(json.loads((ICON / "icon.json").read_text())), icon_set / "AppIcon-1024.png")
    images = [{"filename": "AppIcon-1024.png", "idiom": "universal", "platform": "ios",
               "size": f"{SIZE}x{SIZE}"}]
    (icon_set / "Contents.json").write_text(json.dumps({"images": images, "info": info}, indent=2) + "\n")


def use_catalog() -> None:
    project = APPLE / "project.yml"
    text = project.read_text()
    reference = "      - path: AppIcon.icon\n"
    if text.count(reference) != 1:
        raise SystemExit("project.yml no longer references AppIcon.icon exactly once; update this script")
    project.write_text(text.replace(reference, f"      - path: {CATALOG.name}\n"))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--force", action="store_true", help="write the flat icon whatever the Xcode version")
    args = parser.parse_args()
    if not args.force:
        major = xcode_major()
        if major >= MINIMUM_XCODE:
            print(f"Xcode {major} compiles AppIcon.icon; keeping it")
            return
        print(f"Xcode {major} cannot compile AppIcon.icon (needs {MINIMUM_XCODE}); using a flat icon")
    write_catalog()
    use_catalog()
    print(f"Wrote {CATALOG.relative_to(ROOT)} and pointed project.yml at it")


if __name__ == "__main__":
    sys.exit(main())
