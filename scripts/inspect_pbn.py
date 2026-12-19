#!/usr/bin/env python3
"""Automated QA inspector for converted Tap Color Paint-by-Number artworks.

Checks converted _pbn_color.jpg, _pbn_lines.png, and _pbn.json for:
  1. Missed/dashed dark ink lines (suggests --ink-mode=standard)
  2. Missed colored/warm ink lines (suggests --ink-mode=colored-ink)
  3. Hollow/speckled pastel-stroke artifacts (suggests --ink-mode=thick-ink)
  4. Exterior white-bleed leaks or giant unstripped background regions (--bg-mode)
  5. Region/color counts vs optional --tier target and palette ceiling saturation

Usage:
  python3 scripts/inspect_pbn.py <key> [key2 ...] [--tier easy|medium|hard] [--json] [--strict]
  python3 scripts/inspect_pbn.py --recent 10
"""

import argparse
import json
import sys
from pathlib import Path

from PIL import Image, ImageFilter

REPO_ROOT = Path(__file__).resolve().parents[1]
CONVERTED_DIR = REPO_ROOT / "public" / "assets" / "converted"
MANIFEST_PATH = CONVERTED_DIR / "manifest.json"
ANALYSIS_SIZE = 400
WORLD_AREA = 800.0 * 800.0

TIER_TARGETS = {
    "easy": {"regions": (80, 150), "colors": (10, 14)},
    "medium": {"regions": (150, 300), "colors": (14, 20)},
    "hard": {"regions": (300, 500), "colors": (18, 26)},
}


def _shoelace_area(pts: list[dict]) -> float:
    n = len(pts)
    if n < 3:
        return 0.0
    s = 0.0
    for i in range(n):
        p1 = pts[i]
        p2 = pts[(i + 1) % n]
        s += p1["x"] * p2["y"] - p2["x"] * p1["y"]
    return abs(s) * 0.5


def _flat_pixels(im: Image.Image):
    return im.get_flattened_data() if hasattr(im, "get_flattened_data") else im.getdata()


def load_manifest_index() -> dict[str, dict]:
    if not MANIFEST_PATH.exists():
        return {}
    entries = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
    return {e["key"]: e for e in entries if "key" in e}


def inspect_key(key: str, manifest_idx: dict[str, dict], tier: str | None = None) -> dict:
    color_path = CONVERTED_DIR / f"{key}_pbn_color.jpg"
    lines_path = CONVERTED_DIR / f"{key}_pbn_lines.png"
    json_path = CONVERTED_DIR / f"{key}_pbn.json"

    for p in (color_path, lines_path, json_path):
        if not p.exists():
            return {
                "key": key,
                "status": "ERROR",
                "warnings": [f"Missing converted file: {p.name}"],
                "metrics": {},
            }

    entry = manifest_idx.get(key, {})
    ink_mode = entry.get("inkMode", "standard")
    bg_mode = entry.get("bgMode", "white")
    preprocess = entry.get("preprocess", "none")

    color_im = Image.open(color_path).convert("RGB").resize(
        (ANALYSIS_SIZE, ANALYSIS_SIZE), Image.Resampling.BILINEAR
    )
    lines_im = Image.open(lines_path).convert("RGBA").resize(
        (ANALYSIS_SIZE, ANALYSIS_SIZE), Image.Resampling.BILINEAR
    )
    lum_im = color_im.convert("L")
    blur_im = lum_im.filter(ImageFilter.BoxBlur(4))

    c_px = _flat_pixels(color_im)
    l_px = _flat_pixels(lines_im)
    lum_px = _flat_pixels(lum_im)
    blur_px = _flat_pixels(blur_im)

    dark_ridge_total = 0
    missed_dark = 0
    missed_colored = 0
    solid_ink_total = 0
    pastel_hollow = 0
    center_total = 0
    center_white = 0

    c_lo = ANALYSIS_SIZE // 4
    c_hi = (ANALYSIS_SIZE * 3) // 4

    for idx in range(ANALYSIS_SIZE * ANALYSIS_SIZE):
        r, g, b = c_px[idx]
        la = l_px[idx][3]
        lv = lum_px[idx]
        loc_mean = blur_px[idx]
        drop = loc_mean - lv
        ch = max(r, g, b) - min(r, g, b)

        if lv < 105 and ch < 65 and drop > 24:
            dark_ridge_total += 1
            if la < 40:
                missed_dark += 1
        elif lv < 130 and 65 <= ch < 140 and drop > 28 and la < 40:
            missed_colored += 1

        if la > 200:
            solid_ink_total += 1
            if lv > 95 and ch > 45:
                pastel_hollow += 1

        y = idx // ANALYSIS_SIZE
        x = idx % ANALYSIS_SIZE
        if c_lo <= x < c_hi and c_lo <= y < c_hi:
            center_total += 1
            if r > 235 and g > 235 and b > 235:
                center_white += 1

    missed_dark_pct = (100.0 * missed_dark / dark_ridge_total) if dark_ridge_total > 0 else 0.0
    pastel_hollow_pct = (100.0 * pastel_hollow / solid_ink_total) if solid_ink_total > 0 else 0.0
    center_white_pct = (100.0 * center_white / center_total) if center_total > 0 else 0.0

    # Inspect region areas & color count from JSON
    art = json.loads(json_path.read_text(encoding="utf-8"))
    regions = art.get("regions", [])
    palette = art.get("palette", [])
    num_regions = len(regions)
    num_colors = len(palette)

    world_area = float(art.get("width", 800)) * float(art.get("height", 800))
    max_region_area = 0.0
    total_area = 0.0
    for reg in regions:
        poly = reg.get("polygon") or []
        area = _shoelace_area(poly)
        for hole in reg.get("holes") or []:
            area -= _shoelace_area(hole)
        area = max(0.0, area)
        total_area += area
        if area > max_region_area:
            max_region_area = area

    max_region_pct = 100.0 * max_region_area / world_area
    total_painted_pct = 100.0 * total_area / world_area

    warnings = []
    if ink_mode != "none" and preprocess != "painterly":
        if dark_ridge_total >= 50 and missed_dark_pct > 18.0:
            warnings.append(
                f"Missed dark ink: {missed_dark_pct:.1f}% ({missed_dark}/{dark_ridge_total} ridge px) — try --ink-mode=standard"
            )
        if ink_mode != "colored-ink" and missed_colored > 600:
            warnings.append(
                f"Missed colored ink: {missed_colored} px — try --ink-mode=colored-ink"
            )
        if ink_mode == "standard" and solid_ink_total >= 100 and pastel_hollow_pct > 2.5:
            warnings.append(
                f"Pastel hollow artifacts: {pastel_hollow_pct:.1f}% of solid ink px — try --ink-mode=thick-ink"
            )

    if max_region_pct > 45.0:
        warnings.append(
            f"Giant region ({max_region_pct:.1f}% of canvas) — exterior background may be paintable; check white margin or --bg-mode"
        )
    if total_painted_pct < 15.0 and center_white_pct < 80.0:
        warnings.append(
            f"Low painted coverage ({total_painted_pct:.1f}% of canvas, center white={center_white_pct:.1f}%) — possible white-bleed leak; try --bg-mode=none or close outer outline"
        )

    if num_colors >= 42:
        warnings.append(f"Palette ceiling saturated ({num_colors} colors)")
    if tier and tier in TIER_TARGETS:
        r_lo, r_hi = TIER_TARGETS[tier]["regions"]
        c_lo_t, c_hi_t = TIER_TARGETS[tier]["colors"]
        if num_regions > r_hi:
            warnings.append(f"Regions {num_regions} above {tier} target ({r_lo}-{r_hi})")
        elif num_regions < r_lo:
            warnings.append(f"Regions {num_regions} below {tier} target ({r_lo}-{r_hi})")
        if num_colors > c_hi_t:
            warnings.append(f"Colors {num_colors} above {tier} target ({c_lo_t}-{c_hi_t})")
    elif num_regions > 550:
        warnings.append(
            f"High region count ({num_regions}) — consider --preprocess=painterly for shaded/painterly art or simpler shapes"
        )

    return {
        "key": key,
        "status": "OK" if not warnings else "WARN",
        "mode": {"inkMode": ink_mode, "bgMode": bg_mode, "preprocess": preprocess},
        "metrics": {
            "regions": num_regions,
            "colors": num_colors,
            "missed_dark_pct": round(missed_dark_pct, 1),
            "missed_colored_px": missed_colored,
            "pastel_hollow_pct": round(pastel_hollow_pct, 1),
            "max_region_pct": round(max_region_pct, 1),
            "total_painted_pct": round(total_painted_pct, 1),
        },
        "warnings": warnings,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description="Automated QA check for converted PBN artworks.")
    parser.add_argument("keys", nargs="*", help="Artwork key(s) to inspect")
    parser.add_argument("--recent", type=int, default=0, help="Inspect the N most recent PBN entries in manifest.json")
    parser.add_argument("--tier", choices=list(TIER_TARGETS.keys()), help="Optional difficulty tier for region/color checks")
    parser.add_argument("--json", action="store_true", help="Output JSON report")
    parser.add_argument("--strict", action="store_true", help="Exit non-zero if any artwork has warnings or errors")
    args = parser.parse_args()

    manifest_idx = load_manifest_index()
    keys = list(args.keys)
    if args.recent > 0 and MANIFEST_PATH.exists():
        entries = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        for e in entries:
            if e.get("pbnVariants") and e["key"] not in keys:
                keys.append(e["key"])
                if len(keys) >= args.recent:
                    break

    if not keys:
        parser.error("Provide at least one artwork key or --recent N.")

    results = [inspect_key(k, manifest_idx, tier=args.tier) for k in keys]
    has_issue = any(r["status"] != "OK" for r in results)

    if args.json:
        print(json.dumps(results, indent=2))
    else:
        for r in results:
            m = r["metrics"]
            if r["status"] == "ERROR":
                print(f"[ERROR] {r['key']}: {'; '.join(r['warnings'])}")
                continue
            md = r["mode"]
            print(
                f"[{r['status']}] {r['key']} "
                f"(ink={md['inkMode']}, bg={md['bgMode']}, pre={md['preprocess']}): "
                f"{m['regions']} regions, {m['colors']} colors, "
                f"missed_dark={m['missed_dark_pct']}%, missed_col={m['missed_colored_px']}px, "
                f"pastel_hollow={m['pastel_hollow_pct']}%, max_reg={m['max_region_pct']}%"
            )
            for w in r["warnings"]:
                print(f"  - {w}")

    if args.strict and has_issue:
        sys.exit(1)


if __name__ == "__main__":
    main()
