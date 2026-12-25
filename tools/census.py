"""Summarises a texture census written by the bridge (na_bridge_dump/textures.csv).

    python tools/census.py shots/bridge/textures.csv [pack/texture_hashes.txt]

With a hash index, textures are matched against it here rather than trusting
the `id` column, so a census can be re-read after the index improves.
"""
import collections
import csv
import sys

FORMATS = {
    "10": "RGBA16F", "26": "R11G11B10F", "28": "RGBA8", "34": "RG16F", "39": "D32F-typeless", "41": "R32F", "45": "D24S8",
    "54": "R16F", "61": "R8", "65": "A8", "71": "BC1", "72": "BC1 sRGB", "77": "BC3", "78": "BC3 sRGB", "87": "BGRA8",
    "91": "BGRA8 sRGB",
}


def main():
    rows = list(csv.DictReader(open(sys.argv[1], encoding="utf-8")))
    known = {}
    if len(sys.argv) > 2:
        for line in open(sys.argv[2], encoding="utf-8").read().splitlines()[2:]:
            h, tex_id, _, _ = line.split(" ")
            known.setdefault(h, []).append(tex_id)
        for r in rows:
            ids = known.get(r["hash"], [])
            r["id"] = ids[0] if ids else ""
            r["ids_sharing"] = str(len(ids))

    with_data = [r for r in rows if r["has_data"] == "1"]
    hashed = [r for r in with_data if r["hash"]]
    found = [r for r in hashed if r["id"]]
    print(f"{len(rows)} textures created; {len(with_data)} with pixel data; {len(hashed)} hashed; {len(found)} identified")
    print(f"  {len({r['hash'] for r in hashed})} distinct images, {len({r['hash'] for r in found})} of them identified")

    print("\nwith pixel data, by format:           identified / total")
    by_format = collections.Counter(r["format"] for r in with_data)
    for fmt, total in by_format.most_common():
        hit = sum(1 for r in found if r["format"] == fmt)
        print(f"  {FORMATS.get(fmt, fmt):<14} {hit:>5} / {total:<5}")

    missed = [r for r in hashed if not r["id"]]
    print(f"\nunidentified ({len(missed)}), commonest shapes:")
    shapes = collections.Counter((FORMATS.get(r["format"], r["format"]), r["width"], r["height"], r["mips"], r["array"]) for r in missed)
    for (fmt, w, h, mips, layers), n in shapes.most_common(12):
        print(f"  {n:>4} x {fmt} {w}x{h}, {mips} mips{', ' + layers + ' layers' if layers != '1' else ''}")

    no_data = [r for r in rows if r["has_data"] != "1"]
    print(f"\nwithout pixel data ({len(no_data)}): render targets, depth buffers, dynamic textures")
    usage = collections.Counter(r["usage"] for r in with_data)
    print("usage of textures with data (1 = immutable):", dict(usage))
    big = sorted(found, key=lambda r: -int(r["width"]) * int(r["height"]))[:8]
    print("\nlargest identified:")
    for r in big:
        print(f"  {r['id']} {r['width']}x{r['height']} {FORMATS.get(r['format'], r['format'])} hash {r['hash']}")


main()
