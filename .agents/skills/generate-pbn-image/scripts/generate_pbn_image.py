#!/usr/bin/env python3
"""Generate Paint-by-Number source images via OpenRouter (/api/v1/images/generations)."""

import argparse
import base64
import concurrent.futures
import json
import os
import re
import subprocess
import sys
import urllib.error
import urllib.request
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[4]
DEFAULT_OUT_DIR = REPO_ROOT / "public" / "assets" / "paint_by_number"
MANIFEST_PATH = REPO_ROOT / "public" / "assets" / "converted" / "manifest.json"
CONVERT_SCRIPT = REPO_ROOT / "scripts" / "convert_artworks.py"
INSPECT_SCRIPT = REPO_ROOT / "scripts" / "inspect_pbn.py"
ENV_PATH = REPO_ROOT / ".env"
DEFAULT_MODEL = "meta/muse-image-2"
IMAGE_EXTS = (".png", ".jpg", ".jpeg", ".webp")
SNAKE_CASE_RE = re.compile(r"^[a-z0-9]+(?:_[a-z0-9]+)*$")

TIER_TARGETS = {
    "easy": {"regions": (80, 150), "colors": (10, 14)},
    "medium": {"regions": (150, 300), "colors": (14, 20)},
    "hard": {"regions": (300, 500), "colors": (18, 26)},
}

STYLE_PRESETS = ("default", "heirloom-quilt")
INK_MODES = ("auto", "standard", "thick-ink", "colored-ink", "none")
BG_MODES = ("white", "none")
PREPROCESS_MODES = ("none", "painterly")


def resolve_ink_mode(ink_mode: str, style: str, preprocess: str = "none") -> str:
    if ink_mode != "auto":
        return ink_mode
    if preprocess == "painterly":
        return "none"
    return "thick-ink" if style == "heirloom-quilt" else "standard"

# Positive-framed modifiers (avoids pink-elephant negative keywords on endpoints without negative_prompt).
DIFFICULTY_MODIFIERS = {
    "easy": (
        "minimalist children's coloring-book style, large chunky bold shapes, "
        "10 to 14 distinct flat solid colors, minimal simple background, "
        "thick uniform solid black ink outlines (#000000) completely enclosing every shape"
    ),
    "medium": (
        "clean storybook vector illustration, balanced composition with broad "
        "easy-to-tap enclosed shapes, 14 to 20 vibrant flat solid colors, layered foreground and "
        "background with simple crisp ink-bordered 2-tone cel-shaded color blocks, simplified "
        "foliage and textures with zero tiny speckles"
    ),
    "hard": (
        "intricate stained-glass mosaic vector illustration, full-scene composition with "
        "multi-layered foliage, architectural or natural facets, and crisp ink-bordered cel-shaded "
        "color-blocking in 18 to 26 vibrant flat solid colors, every enclosed shape clearly "
        "separated and large enough to tap"
    ),
}


def validate_key(key: str) -> str:
    if not SNAKE_CASE_RE.match(key):
        raise ValueError(
            f"Invalid key {key!r}: must be lowercase snake_case (a-z, 0-9, single underscores)."
        )
    if key.endswith("_pbn"):
        raise ValueError(
            f"Invalid key {key!r}: omit trailing '_pbn' (scripts/convert_artworks.py strips it automatically)."
        )
    return key


def load_api_key() -> str:
    key = os.environ.get("OPENROUTER_API_KEY", "").strip()
    if key:
        return key
    if ENV_PATH.exists():
        for line in ENV_PATH.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, v = line.split("=", 1)
            if k.strip() == "OPENROUTER_API_KEY":
                return v.strip().strip('"').strip("'")
    raise RuntimeError("OPENROUTER_API_KEY not found in environment or .env")


def build_prompt(subject: str, tier: str, extra: str = "", raw_prompt: str = "", style: str = "default") -> str:
    if raw_prompt.strip():
        return raw_prompt.strip()
    if style == "heirloom-quilt":
        parts = [
            subject.strip(),
            "heirloom quilt and Scandinavian folk-art appliqué flat vector coloring-book illustration",
            "thick uniform deep warm espresso-charcoal ink outlines (#241D1A) instead of pure black with every single shape and outer silhouette completely closed and continuous",
            "curated muted-warm heirloom textile palette of 14 to 18 flat solid colors anchored in sage green, dusty rose, warm ochre, French blue, terracotta, warm cream, soft linen beige, and muted slate blue",
            "generous broad easy-to-tap shapes with comfortable breathing room, strictly flat solid color fills with zero fabric weave texture, zero stitch marks, zero gradients, zero soft shading, and zero tiny speckles",
            "completely unnumbered and text-free illustration with no printed numbers, no labels, and no color legend",
            "unframed floating composition centered with generous pure solid white (#FFFFFF) margin on all four edges and corners",
        ]
        if extra.strip():
            parts.append(extra.strip())
        return ", ".join(parts) + "."
    modifier = DIFFICULTY_MODIFIERS[tier]
    parts = [
        subject.strip(),
        "fully colored unnumbered flat vector coloring-book illustration",
        "uniform solid black ink outlines (#000000) with every shape completely closed",
        modifier,
        "strictly flat solid color fills with zero gradients, zero soft shading, and zero texture or noise",
        "completely unnumbered and text-free illustration with no printed numbers, no labels, and no color legend",
        "unframed floating composition centered with generous pure solid white (#FFFFFF) margin on all four edges and corners",
    ]
    if extra.strip():
        parts.append(extra.strip())
    return ", ".join(parts) + "."


def detect_image_ext(img_bytes: bytes, fallback: str = "png") -> str:
    if img_bytes.startswith(b"\x89PNG\r\n\x1a\n"):
        return "png"
    if img_bytes.startswith(b"\xff\xd8\xff"):
        return "jpg"
    if len(img_bytes) >= 12 and img_bytes[:4] == b"RIFF" and img_bytes[8:12] == b"WEBP":
        return "webp"
    return fallback


def extract_image_bytes(data: dict) -> tuple[bytes, str]:
    items = data.get("data") or []
    if items:
        item = items[0]
        if item.get("b64_json"):
            raw = base64.b64decode(item["b64_json"])
            return raw, detect_image_ext(raw, "png")
        url = item.get("url") or ""
        if url.startswith("data:"):
            header, b64 = url.split(",", 1)
            hint = "jpg" if ("jpeg" in header or "jpg" in header) else ("webp" if "webp" in header else "png")
            raw = base64.b64decode(b64)
            return raw, detect_image_ext(raw, hint)
        if url.startswith("http"):
            with urllib.request.urlopen(url, timeout=60) as r:
                ct = r.headers.get("Content-Type", "")
                hint = "jpg" if "jpeg" in ct else ("webp" if "webp" in ct else "png")
                raw = r.read()
                return raw, detect_image_ext(raw, hint)
    raise RuntimeError(f"Could not find image in OpenRouter response: {json.dumps(data)[:600]}")


def remove_sibling_extensions(out_dir: Path, key: str, keep_path: Path) -> list[Path]:
    removed = []
    for ext in IMAGE_EXTS:
        candidate = out_dir / f"{key}{ext}"
        if candidate != keep_path and candidate.exists():
            candidate.unlink()
            removed.append(candidate)
    return removed


def generate_image(
    subject: str,
    key: str,
    tier: str = "medium",
    model: str = DEFAULT_MODEL,
    out_dir: Path = DEFAULT_OUT_DIR,
    extra: str = "",
    raw_prompt: str = "",
    style: str = "default",
    dry_run: bool = False,
) -> Path | None:
    validate_key(key)
    prompt = build_prompt(subject, tier, extra=extra, raw_prompt=raw_prompt, style=style)
    if dry_run:
        print(f"[DRY RUN] key={key} tier={tier} style={style} model={model}")
        print(f"  out_dir: {out_dir}")
        print(f"  prompt:  {prompt}")
        return None

    api_key = load_api_key()
    out_dir.mkdir(parents=True, exist_ok=True)
    payload = {
        "model": model,
        "prompt": prompt,
        "n": 1,
        "size": "1024x1024",
    }
    req = urllib.request.Request(
        "https://openrouter.ai/api/v1/images/generations",
        data=json.dumps(payload).encode("utf-8"),
        headers={
            "Authorization": f"Bearer {api_key}",
            "Content-Type": "application/json",
            "HTTP-Referer": "https://tap-color.local",
            "X-Title": "Tap Color Artwork Generator",
        },
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=120) as resp:
            data = json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        body = e.read().decode("utf-8", errors="replace")
        hint = ""
        if model != DEFAULT_MODEL:
            hint = (
                " (Note: /api/v1/images/generations only supports dedicated image models like "
                f"{DEFAULT_MODEL}, not chat-modality image models.)"
            )
        raise RuntimeError(f"HTTP {e.code} for {key}: {body[:600]}{hint}") from e

    img_bytes, ext = extract_image_bytes(data)
    out_path = out_dir / f"{key}.{ext}"
    out_path.write_bytes(img_bytes)
    removed = remove_sibling_extensions(out_dir, key, out_path)
    for stale in removed:
        print(f"Removed conflicting sibling asset: {stale}")
    return out_path


def verify_key(
    key: str,
    tier: str,
    pbn_only: bool = False,
    tags: str = "",
    ink_mode: str = "standard",
    bg_mode: str = "white",
    preprocess: str = "none",
) -> None:
    cmd = [
        sys.executable,
        str(CONVERT_SCRIPT),
        key,
        f"--ink-mode={ink_mode}",
        f"--bg-mode={bg_mode}",
        f"--preprocess={preprocess}",
    ]
    if pbn_only:
        cmd.append("--pbn-only")
    if tags.strip():
        cmd.append(f"--tags={tags.strip()}")
    subprocess.run(cmd, check=True, cwd=str(REPO_ROOT))

    if not MANIFEST_PATH.exists():
        print(f"[WARN] {MANIFEST_PATH} not found after conversion.")
        return

    manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
    entry = next((e for e in manifest if e.get("key") == key), None)
    if not entry or not entry.get("pbnVariants"):
        print(f"[WARN] No PBN variant found in manifest for {key}.")
        return

    v = entry["pbnVariants"][0]
    pieces = v["pieces"]
    colors = v["colors"]
    r_lo, r_hi = TIER_TARGETS[tier]["regions"]
    c_lo, c_hi = TIER_TARGETS[tier]["colors"]

    warnings = []
    if pieces < r_lo:
        warnings.append(f"regions={pieces} below {tier} target ({r_lo}-{r_hi})")
    elif pieces > r_hi:
        warnings.append(f"regions={pieces} above {tier} target ({r_lo}-{r_hi})")
    if colors < c_lo:
        warnings.append(f"colors={colors} below {tier} target ({c_lo}-{c_hi})")
    elif colors > c_hi:
        warnings.append(f"colors={colors} above {tier} target ({c_lo}-{c_hi})")
    if tier in ("easy", "medium") and colors >= 26:
        warnings.append("hit MAX_COLORS=26 ceiling (likely gradients or color noise)")

    status = "OK" if not warnings else "WARN"
    print(f"[{status}] {key} ({tier}): {pieces} regions, {colors} colors")
    for w in warnings:
        print(f"  - {w}")

    if INSPECT_SCRIPT.exists():
        subprocess.run(
            [sys.executable, str(INSPECT_SCRIPT), key, "--tier", tier],
            check=False,
            cwd=str(REPO_ROOT),
        )


def load_batch_items(
    batch_path: Path,
    default_tier: str,
    default_model: str,
    default_style: str = "default",
    default_ink_mode: str = "auto",
    default_bg_mode: str = "white",
    default_preprocess: str = "none",
) -> list[dict]:
    text = batch_path.read_text(encoding="utf-8").strip()
    if not text:
        raise ValueError(f"Batch file {batch_path} is empty.")
    if text.startswith("["):
        raw_items = json.loads(text)
    else:
        raw_items = [json.loads(line) for line in text.splitlines() if line.strip()]

    items = []
    for idx, item in enumerate(raw_items):
        if "key" not in item or ("subject" not in item and "raw_prompt" not in item):
            raise ValueError(f"Batch item #{idx} must include 'key' and 'subject' (or 'raw_prompt').")
        tier = item.get("tier", default_tier)
        if tier not in DIFFICULTY_MODIFIERS:
            raise ValueError(f"Batch item #{idx} has invalid tier {tier!r}.")
        style = item.get("style", default_style)
        if style not in STYLE_PRESETS:
            raise ValueError(f"Batch item #{idx} has invalid style {style!r}.")
        ink_mode = item.get("ink_mode", default_ink_mode)
        if ink_mode not in INK_MODES:
            raise ValueError(f"Batch item #{idx} has invalid ink_mode {ink_mode!r}.")
        bg_mode = item.get("bg_mode", default_bg_mode)
        if bg_mode not in BG_MODES:
            raise ValueError(f"Batch item #{idx} has invalid bg_mode {bg_mode!r}.")
        preprocess = item.get("preprocess", default_preprocess)
        if preprocess not in PREPROCESS_MODES:
            raise ValueError(f"Batch item #{idx} has invalid preprocess {preprocess!r}.")
        raw_tags = item.get("tags", "")
        if isinstance(raw_tags, list):
            raw_tags = ",".join(str(t).strip() for t in raw_tags if str(t).strip())
        items.append({
            "key": validate_key(item["key"]),
            "subject": item.get("subject", ""),
            "tier": tier,
            "style": style,
            "ink_mode": ink_mode,
            "bg_mode": bg_mode,
            "preprocess": preprocess,
            "model": item.get("model", default_model),
            "extra": item.get("extra", ""),
            "raw_prompt": item.get("raw_prompt", ""),
            "tags": str(raw_tags or ""),
        })
    return items


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Generate Paint-by-Number source images via OpenRouter."
    )
    parser.add_argument("key", nargs="?", help="Lowercase snake_case output key (e.g., winter_penguin)")
    parser.add_argument("subject", nargs="?", help="Subject description to insert into the PBN prompt template")
    parser.add_argument(
        "--tier",
        choices=["easy", "medium", "hard"],
        default="medium",
        help="Difficulty tier (default: medium)",
    )
    parser.add_argument(
        "--style",
        choices=list(STYLE_PRESETS),
        default="default",
        help="Style preset (default: default; 'heirloom-quilt' uses warm espresso-charcoal outlines and muted-warm palettes)",
    )
    parser.add_argument(
        "--ink-mode",
        choices=list(INK_MODES),
        default="auto",
        help="Ink-detection conversion mode for --verify (default: auto -> 'none' for painterly, 'thick-ink' for heirloom-quilt, 'standard' otherwise)",
    )
    parser.add_argument(
        "--bg-mode",
        choices=list(BG_MODES),
        default="white",
        help="Background stripping mode for --verify (default: white; 'none' for full-bleed/non-white scenes)",
    )
    parser.add_argument(
        "--preprocess",
        choices=list(PREPROCESS_MODES),
        default="none",
        help="Optional pre-conversion filter for --verify (default: none; 'painterly' for photos/paintings/lineless art)",
    )
    parser.add_argument("--model", default=DEFAULT_MODEL, help=f"OpenRouter image model (default: {DEFAULT_MODEL})")
    parser.add_argument("--extra", default="", help="Additional comma-separated prompt instructions appended to the template")
    parser.add_argument("--raw-prompt", default="", help="Use this exact prompt instead of the built-in template")
    parser.add_argument("--out-dir", type=Path, default=DEFAULT_OUT_DIR, help=f"Output directory (default: {DEFAULT_OUT_DIR})")
    parser.add_argument("--batch", type=Path, help="JSON array or JSONL file of {key, subject, tier?, extra?, model?} jobs")
    parser.add_argument("--jobs", type=int, default=3, help="Concurrent generation workers for --batch (default: 3)")
    parser.add_argument("--dry-run", action="store_true", help="Print resolved prompt(s) without calling OpenRouter")
    parser.add_argument("--verify", action="store_true", help="Run scripts/convert_artworks.py <key> after generation and check tier targets")
    parser.add_argument("--pbn-only", action="store_true", help="Pass --pbn-only when running --verify (faster for existing keys)")
    parser.add_argument("--tags", default="", help="Comma-separated category tags passed to convert_artworks.py during --verify")
    args = parser.parse_args()

    if args.batch:
        items = load_batch_items(args.batch, args.tier, args.model, args.style, args.ink_mode, args.bg_mode, args.preprocess)
        if args.dry_run:
            for item in items:
                generate_image(
                    item["subject"],
                    item["key"],
                    tier=item["tier"],
                    model=item["model"],
                    out_dir=args.out_dir,
                    extra=item["extra"],
                    raw_prompt=item["raw_prompt"],
                    style=item["style"],
                    dry_run=True,
                )
                print(
                    f"  ink_mode={resolve_ink_mode(item['ink_mode'], item['style'], item['preprocess'])} "
                    f"bg_mode={item['bg_mode']} preprocess={item['preprocess']}"
                )
            return

        succeeded: list[dict] = []
        failed: list[tuple[str, str]] = []
        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.jobs)) as pool:
            futs = {
                pool.submit(
                    generate_image,
                    item["subject"],
                    item["key"],
                    item["tier"],
                    item["model"],
                    args.out_dir,
                    item["extra"],
                    item["raw_prompt"],
                    item["style"],
                    False,
                ): item
                for item in items
            }
            for fut in concurrent.futures.as_completed(futs):
                item = futs[fut]
                try:
                    out_path = fut.result()
                    assert out_path is not None
                    print(f"Saved {out_path} ({out_path.stat().st_size} bytes)")
                    succeeded.append(item)
                except Exception as exc:
                    print(f"[ERROR] {item['key']}: {exc}", file=sys.stderr)
                    failed.append((item["key"], str(exc)))

        if args.verify:
            # Run verification sequentially so manifest.json writes never race.
            for item in succeeded:
                verify_key(
                    item["key"],
                    item["tier"],
                    pbn_only=args.pbn_only,
                    tags=item.get("tags") or args.tags,
                    ink_mode=resolve_ink_mode(item["ink_mode"], item["style"], item["preprocess"]),
                    bg_mode=item["bg_mode"],
                    preprocess=item["preprocess"],
                )

        if failed:
            print(f"\nBatch finished with {len(failed)} failure(s) out of {len(items)}.", file=sys.stderr)
            sys.exit(1)
        return

    if not args.key or (not args.subject and not args.raw_prompt):
        parser.error("Provide <key> and <subject> (or --raw-prompt), or use --batch <file>.")

    out_path = generate_image(
        args.subject or "",
        args.key,
        tier=args.tier,
        model=args.model,
        out_dir=args.out_dir,
        extra=args.extra,
        raw_prompt=args.raw_prompt,
        style=args.style,
        dry_run=args.dry_run,
    )
    if args.dry_run:
        print(
            f"  ink_mode={resolve_ink_mode(args.ink_mode, args.style, args.preprocess)} "
            f"bg_mode={args.bg_mode} preprocess={args.preprocess}"
        )
    elif out_path is not None:
        print(f"Saved {out_path} ({out_path.stat().st_size} bytes)")
        if args.verify:
            verify_key(
                args.key,
                args.tier,
                pbn_only=args.pbn_only,
                tags=args.tags,
                ink_mode=resolve_ink_mode(args.ink_mode, args.style, args.preprocess),
                bg_mode=args.bg_mode,
                preprocess=args.preprocess,
            )


if __name__ == "__main__":
    main()
