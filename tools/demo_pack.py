"""Builds a test pack that replaces the colour textures a scene loaded.

    python tools/demo_pack.py shots/bridge/textures.csv [--out cache/demo_pack] [--min 512] [--max 2048]

This is a plumbing test, not an art pass. Each texture named in the census
(`textures.csv`, written by the bridge) is exported, enlarged 2x with a plain
Lanczos filter (up to --max on its longer side) and stamped with a grid, so
that a screenshot shows exactly which surfaces got a replacement, and so the
game runs with a realistic number of larger textures. A real pack goes
through the same two commands, `na texture-export-set` and
`na texture-pack-dir`, with a real upscaler or an artist in the middle.

Needs Pillow, and `cargo build --release -p na_tools` first.
"""
import argparse
import csv
import os
import subprocess
import sys
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
NA = REPO / "target" / "release" / "na.exe"
SRGB_FORMATS = {"72", "78"}  # BC1 and BC3 created as sRGB: colour textures
CELLS = 8                    # grid cells across a texture
LINE = (255, 0, 200)         # magenta: not a colour the game uses much


def game_data():
    for line in (REPO / ".cargo" / "config.toml").read_text(encoding="utf-8").splitlines():
        if line.strip().startswith("NA_DATA"):
            return line.split("=", 1)[1].strip().strip('"')
    sys.exit("NA_DATA isn't set in .cargo/config.toml")


def stamp(job):
    source, target, longest = job
    from PIL import Image, ImageDraw

    if os.path.exists(target) and os.path.getmtime(target) >= os.path.getmtime(source):
        return
    image = Image.open(source).convert("RGBA")
    scale = 2 if max(image.size) * 2 <= longest else 1
    if scale > 1:
        image = image.resize((image.width * scale, image.height * scale), Image.LANCZOS)
    overlay = Image.new("RGBA", image.size, (0, 0, 0, 0))
    draw = ImageDraw.Draw(overlay)
    width = max(2, max(image.size) // 512)
    for i in range(CELLS):
        x, y = i * image.width // CELLS, i * image.height // CELLS
        draw.rectangle([x, 0, x + width - 1, image.height], fill=LINE + (200,))
        draw.rectangle([0, y, image.width, y + width - 1], fill=LINE + (200,))
    alpha = image.getchannel("A")          # the grid mustn't change what's cut out
    image = Image.alpha_composite(image.convert("RGB").convert("RGBA"), overlay)
    image.putalpha(alpha)
    image.save(target, compress_level=1)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("census")
    parser.add_argument("--out", default=str(REPO / "cache" / "demo_pack"))
    parser.add_argument("--min", type=int, default=512, help="smallest texture (longer side) to replace")
    parser.add_argument("--max", type=int, default=2048, help="largest a replacement may be (longer side)")
    args = parser.parse_args()

    rows = list(csv.DictReader(open(args.census, encoding="utf-8")))
    chosen = {
        r["hash"]
        for r in rows
        if r["format"] in SRGB_FORMATS and r["array"] == "1" and int(r["mips"]) > 1 and max(int(r["width"]), int(r["height"])) >= args.min
    }
    out = Path(args.out)
    work = out.parent / (out.name + "_work")
    (work / "stamped").mkdir(parents=True, exist_ok=True)
    (out / "textures").mkdir(parents=True, exist_ok=True)
    (work / "hashes.txt").write_text("\n".join(sorted(chosen)) + "\n", encoding="utf-8")
    print(f"{len(chosen)} colour textures of {args.min} px or more in {args.census}")

    subprocess.run([str(NA), "texture-export-set", game_data(), str(work / "hashes.txt"), str(work / "source")], check=True)
    jobs = [(str(p), str(work / "stamped" / p.name), args.max) for p in sorted((work / "source" / "colour").glob("*.png"))]
    with ProcessPoolExecutor() as pool:
        list(pool.map(stamp, jobs, chunksize=4))
    print(f"{len(jobs)} enlarged and stamped")
    subprocess.run([str(NA), "texture-pack-dir", str(work / "stamped"), str(out / "textures"), "bc7"], check=True)

    total = sum(p.stat().st_size for p in (out / "textures").glob("*.dds"))
    print(f"pack: {out} ({total / 2**20:.0f} MB of textures)")


if __name__ == "__main__":
    main()
