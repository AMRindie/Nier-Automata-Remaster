"""Reads what a diagnostics run of the bridge wrote and says what it found.

    python tools/diag_report.py                 # the latest run
    python tools/diag_report.py <run> [<run>]   # these (folders under na_bridge_dump/diag)
    python tools/diag_report.py --last 2        # the latest two, compared

A run is what `diag.on` in the dump folder starts (tools/diag.ps1): one
folder with frames.csv, gpu.csv, events.log, leftovers.csv, lod.csv,
textures.csv and marks/. The report goes to the screen and into each run's
folder as report.txt. Each part of a run drawn with other settings (`cfg`,
spelled out in events.log) is measured apart, so a run with ray tracing on
and then off compares itself.
"""

import csv
import math
import os
import re
import sys
from collections import Counter, defaultdict

GAME = os.environ.get("NA_GAME", r"C:\Program Files (x86)\Steam\steamapps\common\NieRAutomata")
DIAG = os.path.join(GAME, "na_bridge_dump", "diag")
FINEST = {"low": 2, "medium": 1, "high": 0, "ultra": 0}


def rows(path):
    if not os.path.exists(path):
        return []
    with open(path, newline="", encoding="utf-8", errors="replace") as f:
        return list(csv.DictReader(f))


def num(text, default=0.0):
    try:
        return float(text)
    except (TypeError, ValueError):
        return default


def pct(values, p):
    if not values:
        return float("nan")
    values = sorted(values)
    k = (len(values) - 1) * p / 100.0
    lo, hi = math.floor(k), math.ceil(k)
    return values[lo] + (values[hi] - values[lo]) * (k - lo)


def mean(values):
    return sum(values) / len(values) if values else float("nan")


def configs(events):
    """cfg id -> (short summary, full text), from events.log."""
    found = {}
    for line in events:
        m = re.search(r"diag: config (\d+): (.*)$", line)
        if m:
            found[int(m.group(1))] = (summarise(m.group(2)), m.group(2))
    return found


def summarise(text):
    """The settings that matter for cost, from a config's text."""
    if "view None" in text:
        return "remake view off"
    get = lambda key, pattern=r"([^,}]+)": (re.search(key + r": " + pattern, text) or [None, "?"])[1]
    sun, near = int(num(get("sun_rays"))), int(num(get("near_rays")))
    gi = re.search(r"gi: \((\d+), ([\d.]+)\)", text)
    gi_rays = gi and int(gi.group(1)) or 0
    rt = []
    if sun:
        rt.append(f"ray shadows {sun}")
    if near:
        rt.append(f"ray occlusion {near}")
    if gi_rays:
        rt.append(f"GI {'rays' if get('gi_rays') == 'true' else 'probes'} {gi_rays}")
    parts = [
        "RT: " + (", ".join(rt) if rt else "off"),
        "lod " + get("lod").lower(),
        "shadows " + get("shadows").lower(),
        "fog " + get("fog").lower(),
        "grass " + get("grass").lower(),
        "bounce " + str(int(num(get("bounce", r"\((\d+)")))),
        "lamps " + get("lamps"),
    ]
    return "; ".join(parts)


def latest_runs(count):
    if not os.path.isdir(DIAG):
        return []
    runs = [os.path.join(DIAG, d) for d in os.listdir(DIAG) if os.path.isdir(os.path.join(DIAG, d))]
    runs.sort(key=os.path.getmtime)
    return runs[-count:]


class Report:
    def __init__(self):
        self.lines = []

    def say(self, text=""):
        self.lines.append(text)

    def head(self, text):
        self.say()
        self.say(text)
        self.say("-" * len(text))


def analyse(run, out):
    name = os.path.basename(run)
    events = open(os.path.join(run, "events.log"), encoding="utf-8", errors="replace").read().splitlines() if os.path.exists(os.path.join(run, "events.log")) else []
    cfg = configs(events)
    frames = rows(os.path.join(run, "frames.csv"))
    gpu = rows(os.path.join(run, "gpu.csv"))
    out.head(f"RUN {name}: {len(frames)} frames over {num(frames[-1]['t']) if frames else 0:.0f} s")
    if not frames:
        out.say("no frames were written (was the game drawing with the run on?)")
        return {}

    frame_cfg = {}
    for r in frames:
        frame_cfg[int(r["frame"])] = int(num(r["cfg"]))
    by_cfg = defaultdict(list)
    for r in frames:
        by_cfg[int(num(r["cfg"]))].append(r)
    for c, (short, _) in sorted(cfg.items()):
        if c in by_cfg:
            out.say(f"  config {c}: {short}  ({len(by_cfg[c])} frames)")

    # ---- frame times, per config ----------------------------------------
    summary = {}
    out.head("FRAME TIME (frames drawing a world, no tool at work in them)")
    gpu_by_cfg = defaultdict(list)
    for g in gpu:
        c = frame_cfg.get(int(num(g["frame"])))
        if c is not None:
            gpu_by_cfg[c].append(g)
    for c, rs in sorted(by_cfg.items()):
        clean = [r for r in rs if r["world"] == "1" and not r["flags"]]
        if len(clean) < 30:
            continue
        iv = [num(r["interval_ms"]) for r in clean]
        slowest = sorted(iv)[-max(1, len(iv) // 100):]
        s = {
            "frames": len(clean),
            "avg": mean(iv),
            "p50": pct(iv, 50),
            "p95": pct(iv, 95),
            "p99": pct(iv, 99),
            "max": max(iv),
            "fps": 1000.0 / mean(iv),
            "low1": 1000.0 / mean(slowest),
            "game": mean([num(r["game_ms"]) for r in clean]),
            "ours": mean([num(r["ours_ms"]) for r in clean]),
            "ours95": pct([num(r["ours_ms"]) for r in clean], 95),
            "held": mean([num(r["held_ms"]) for r in clean]),
            "bridge": mean([num(r["bridge_ms"]) for r in clean]),
            "scene": mean([num(r["scene_ms"]) for r in clean]),
        }
        g = gpu_by_cfg.get(c, [])
        # Runs before 2026-10-26 had "shadow_maps" for everything before the depth pass.
        part_names = [p for p in ["ray_world", "probes", "shadow_maps", "bounce_map", "depth", "sun", "bounce_gi", "lit", "fog", "resolve", "after"] if g and p in g[0]]
        if g:
            s["gpu"] = mean([num(x["total_ms"]) for x in g])
            s["gpu95"] = pct([num(x["total_ms"]) for x in g], 95)
            s["parts"] = {p: (mean([num(x[p]) for x in g]), pct([num(x[p]) for x in g], 95)) for p in part_names}
        summary[c] = s
        out.say(f"config {c}: {cfg.get(c, ('?',))[0]}")
        out.say(f"  {s['fps']:.1f} fps on average, 1% low {s['low1']:.1f} fps; frame {s['avg']:.2f} ms (median {s['p50']:.2f}, 95% {s['p95']:.2f}, 99% {s['p99']:.2f}, worst {s['max']:.1f}) over {s['frames']} frames")
        out.say(f"  the game's render thread {s['game']:.2f} ms a frame, of it our picture {s['ours']:.2f} (95% {s['ours95']:.2f}) and our draw hooks' scene reading {s['scene']:.2f}; the bridge at Present {s['bridge']:.2f}; held in Present {s['held']:.2f}")
        busy = s["game"] + s["bridge"]
        if 16.0 < s["avg"] < 17.6 and s["p95"] < 18.5:
            bound = f"held to 60 fps: the render thread is busy {busy:.1f} ms of the 16.7, the rest is waited out in Present"
        elif s["held"] > 0.25 * s["avg"]:
            bound = f"the GPU sets the pace (Present holds the thread {s['held']:.1f} ms a frame; the render thread is busy {busy:.1f})"
        else:
            bound = f"the CPU sets the pace: the render thread is busy {busy:.1f} ms a frame"
        out.say(f"  -> {bound}")
        if "gpu" in s:
            parts = ", ".join(f"{p} {a:.2f} (95% {b:.2f})" for p, (a, b) in s["parts"].items())
            out.say(f"  our GPU {s['gpu']:.2f} ms a frame (95% {s['gpu95']:.2f}) over {len(g)} measured: {parts}")

    # ---- hitches -----------------------------------------------------------
    out.head("HITCHES")
    # Each part of a frame against its own recent median: what grew is
    # what made the hitch.
    hitches = []
    keys = ["interval_ms", "game_ms", "ours_ms", "held_ms", "scene_ms", "bridge_ms"]
    recent = {k: [] for k in keys}
    for i, r in enumerate(frames):
        iv = num(r["interval_ms"])
        clean = r["world"] == "1" and not r["flags"]
        if len(recent["interval_ms"]) >= 30:
            med = {k: pct(v, 50) for k, v in recent.items()}
            if iv > 25 and iv > med["interval_ms"] * 1.8 and iv > med["interval_ms"] + 10:
                hitches.append((r, med, i))
        if clean:
            for k in keys:
                recent[k].append(num(r[k]))
                if len(recent[k]) > 120:
                    recent[k].pop(0)
        if r["world"] != "1":
            recent = {k: [] for k in keys}
    tools = [h for h in hitches if h[0]["flags"]]
    real = [h for h in hitches if not h[0]["flags"]]
    minutes = max(num(frames[-1]["t"]) / 60.0, 1e-3)
    out.say(f"{len(real)} hitches ({len(real) / minutes:.1f} a minute), and {len(tools)} more in frames where a tool was at work (captures, bookmarks, the menu)")
    causes = Counter()
    told = []
    for r, meds, i in real:
        med = meds["interval_ms"]
        excess = num(r["interval_ms"]) - med
        grew = lambda k: num(r[k]) - meds[k]
        tags = []
        parts = {"making the lists": num(r["lists_ms"]), "posing": num(r["pose_ms"]), "recording": num(r["record_ms"]), "wgpu's submit": num(r["submit_ms"]), "the fence wait": num(r["wait_ms"])}
        game_own = grew("game_ms") - grew("ours_ms") - grew("scene_ms")
        if grew("ours_ms") > 0.4 * excess:
            tags.append("our CPU: " + max(parts, key=parts.get))
        if grew("scene_ms") > 0.4 * excess:
            tags.append("our scene reading")
        if grew("bridge_ms") > 0.4 * excess:
            tags.append("the bridge at Present")
        if grew("held_ms") > 0.4 * excess:
            tags.append("held in Present (the GPU behind)")
        if game_own > 0.4 * excess:
            tags.append("the game's own CPU")
        if num(r["arrived"]) > 0:
            tags.append("+models arrived")
        if int(num(r["rebuilt"])) & 4:
            tags.append("+shadow cache dropped")
        if num(r["blas"]) > 0:
            tags.append("+ray bottom levels built")
        if num(r["let_go"]) > 0:
            tags.append("+models let go")
        mem, budget = num(r["memory_mb"]), num(r["budget_mb"])
        if budget > 0 and mem > 0.92 * budget:
            tags.append("+memory nearly full")
        if not tags:
            tags.append("unexplained")
        for t in tags:
            causes[t] += 1
        told.append((num(r["interval_ms"]), r, med, tags))
    for tag, count in causes.most_common():
        out.say(f"  {count:5d}  {tag}")
    told.sort(key=lambda x: -x[0])
    out.say("the worst:")
    for iv, r, med, tags in told[:25]:
        out.say(
            f"  {num(r['t']):8.1f} s frame {r['frame']}: {iv:6.1f} ms (median {med:.1f}); game {num(r['game_ms']):.1f}, ours {num(r['ours_ms']):.2f}, held {num(r['held_ms']):.1f}; "
            f"{', '.join(tags)}; at ({num(r['x']):.0f}, {num(r['y']):.0f}, {num(r['z']):.0f}), {r['placed']} in view"
        )
    # Stalls: hitches close together.
    stalls, run_ = [], []
    for iv, r, med, tags in sorted(told, key=lambda x: num(x[1]["t"])):
        if run_ and num(r["t"]) - num(run_[-1][1]["t"]) > 1.0:
            if len(run_) >= 3:
                stalls.append(run_)
            run_ = []
        run_.append((iv, r, med, tags))
    if len(run_) >= 3:
        stalls.append(run_)
    if stalls:
        out.say(f"{len(stalls)} stretches of three or more hitches within a second of each other:")
        for s_ in stalls[:15]:
            first = s_[0][1]
            tags = Counter(t for _, _, _, ts in s_ for t in ts)
            out.say(f"  from {num(first['t']):.1f} s, {len(s_)} hitches at ({num(first['x']):.0f}, {num(first['z']):.0f}): {', '.join(f'{t} x{n}' for t, n in tags.most_common(4))}")

    # ---- memory ----------------------------------------------------------------
    out.head("MEMORY")
    mems = [(num(r["memory_mb"]), num(r["budget_mb"]), r) for r in frames if r["memory_mb"]]
    if mems:
        worst = max(mems, key=lambda m: m[0] / max(m[1], 1))
        over = sum(1 for m, b, _ in mems if b > 0 and m > 0.9 * b)
        ours = [num(r["ours_mb"]) for r in frames if r["ours_mb"]]
        out.say(f"the process held at most {worst[0]:.0f} of {worst[1]:.0f} MB ({worst[0] / max(worst[1], 1) * 100:.0f}%) at {num(worst[2]['t']):.0f} s; over 90% in {over} frames; ours at most {max(ours) if ours else 0:.0f} MB")

    # ---- places --------------------------------------------------------------------
    out.head("WHERE IT COSTS MOST (50 m squares, frames drawing a world)")
    cells = defaultdict(list)
    for r in frames:
        if r["world"] == "1" and not r["flags"] and math.isfinite(num(r["x"], float("nan"))):
            cells[(int(num(r["x"]) // 50), int(num(r["z"]) // 50), int(num(r["cfg"])))].append(r)
    gpu_at = {int(num(g["frame"])): num(g["total_ms"]) for g in gpu}
    table = []
    for (cx, cz, c), rs in cells.items():
        if len(rs) < 60:
            continue
        g = [gpu_at[int(r["frame"])] for r in rs if int(r["frame"]) in gpu_at]
        table.append((mean([num(r["interval_ms"]) for r in rs]), cx, cz, c, len(rs), mean(g) if g else float("nan"), mean([num(r["ours_ms"]) for r in rs]), mean([num(r["placed"]) for r in rs]), mean([num(r["camera_instances"]) for r in rs])))
    table.sort(reverse=True)
    for avg, cx, cz, c, n, g, ours, placed, inst in table[:12]:
        out.say(f"  around ({cx * 50 + 25}, {cz * 50 + 25}) cfg {c}: {avg:.2f} ms a frame over {n} frames, our GPU {g:.2f}, our CPU {ours:.2f}, {placed:.0f} placements, {inst:.0f} instances after culling")

    # ---- leftovers ----------------------------------------------------------------------
    out.head("LEFTOVERS (what the game still drew of the lit scene itself)")
    left = rows(os.path.join(run, "leftovers.csv"))
    counts = len({r["frame"] for r in left})
    by = defaultdict(lambda: {"n": 0, "draws": 0, "first": None, "last": None, "at": []})
    for r in left:
        if r["kind"] in ("model", "unknown") and r["state"] != "by choice":
            key = (r["kind"], r["name"].split(":")[0], r["state"])
            e = by[key]
            e["n"] += 1
            e["draws"] += int(num(r["draws"]))
            t = num(r["t"])
            e["first"] = t if e["first"] is None else e["first"]
            e["last"] = t
            at = tuple(round(v) if math.isfinite(v) else 0 for v in (num(r["x"]), num(r["y"]), num(r["z"])))
            if len(e["at"]) < 3 and all(abs(at[0] - a[0]) + abs(at[2] - a[2]) > 20 for a in e["at"]):
                e["at"].append(at)
    out.say(f"{counts} counts taken (one every 30 frames)")
    loading = {k: e for k, e in by.items() if k[2] in ("loading", "loaded, not ours yet")}
    real = {k: e for k, e in by.items() if k not in loading}
    if not real:
        out.say("  nothing the game shouldn't draw: every count found only what is the game's by choice (the sky, effects), or ours still loading")
    for (kind, name_, state), e in sorted(real.items(), key=lambda kv: -kv[1]["n"]):
        what = name_ if kind == "model" else f"geometry the bridge doesn't know, drawn with {name_}"
        out.say(f"  {what} [{state or 'unknown'}]: in {e['n']} counts, {e['draws']} draws, {e['first']:.0f}-{e['last']:.0f} s, at {', '.join(str(a) for a in e['at'])}")
    if loading:
        slow = sorted(loading.items(), key=lambda kv: -kv[1]["n"])
        out.say(f"  drawn by the game while ours were loading: {len(slow)} models; the longest (counts are half seconds):")
        for (kind, name_, state), e in slow[:12]:
            out.say(f"     {name_:28s} {state}: in {e['n']} counts, {e['first']:.0f}-{e['last']:.0f} s")
    whys = Counter()
    for r in left:
        if r["kind"] == "why":
            whys[r["name"]] += int(num(r["draws"]))
    if whys:
        out.say("  why the unknown geometry is unknown: " + ", ".join(f"{w} x{n}" for w, n in whys.most_common()))

    # ---- levels of detail ------------------------------------------------------------
    out.head("LEVELS OF DETAIL (the camera's lists)")
    lods = rows(os.path.join(run, "lod.csv"))
    for setting in sorted({r["setting"] for r in lods}):
        rs = [r for r in lods if r["setting"] == setting]
        finest = FINEST.get(setting, 0)
        drawn = sum(num(r[f"drawn{l}"]) for r in rs for l in range(4))
        finer = sum(num(r[f"drawn{l}"]) for r in rs for l in range(finest))
        out.say(f"setting {setting} (nothing finer than LOD{finest} wanted): {len(rs)} models")
        if drawn:
            out.say(f"  of the meshes with levels, {finer / drawn * 100:.1f}% of placements drawn finer than LOD{finest}")

        def listing(title, key, kinds=None):
            hit = [r for r in rs if num(r[key]) > 0 and (kinds is None or r["kind"] in kinds)]
            if not hit:
                return
            hit.sort(key=lambda r: -num(r[key]))
            total = sum(num(r[key]) for r in hit)
            out.say(f"  {title}: {len(hit)} models ({total:.0f} in all)")
            for r in hit[:15]:
                out.say(f"     {r['model'].split(':')[0]:28s} {r['kind']:11s} levels [{r['levels']}] {num(r[key]):.0f}, up to {r['most_places']} placed")

        listing("one level only, which no setting can change (placements x lists)", "one_level", ("scenery", "replacement"))
        listing("drawn finer than the setting for want of a coarser level (meshes x placements x lists)", "nothing_coarser")
        listing("meshes with one level in a model with more (meshes x placements x lists)", "single_meshes")
        listing("batches with no level at all, drawn as they are", "levelless")
        listing("drawn at the game's level whatever the setting (the pack's trees in a tile)", "at_games_level")
        listing("grass patches (grown as blades: no levels)", "lists", ("grass",))
        listing("posed models with one level (frames)", "one_level", ("posed",))
        listing("posed meshes kept at the game's level for want of bones (frames)", "posed_kept", ("posed",))

    # ---- textures ------------------------------------------------------------------
    out.head("TEXTURES (ours against the size the game made each at)")
    tex = rows(os.path.join(run, "textures.csv"))
    verdicts = Counter(r["verdict"] for r in tex)
    out.say("  " + ", ".join(f"{v}: {n}" for v, n in verdicts.most_common()))
    for verdict, title in [("smaller than the game's", "SMALLER THAN THE GAME'S"), ("missing", "found nowhere (drawn with a stand-in)"), ("smaller than another copy (the game hasn't made it)", "smaller than another copy in the game's data")]:
        hit = [r for r in tex if r["verdict"] == verdict]
        if not hit:
            continue
        out.say(f"  {title}: {len(hit)}")
        seen = set()
        for r in hit:
            key = (r["id"], r["width"])
            if key in seen:
                continue
            seen.add(key)
            game = f"the game's {r['game_width']}x{r['game_height']}" if r["game_width"] else f"largest copy {r['largest_width']}x{r['largest_height']}"
            out.say(f"     {r['model']:24s} {r['id']} [{r['slots']}] ours {r['width']}x{r['height']} from {r['source']}, {game}")
            if len(seen) >= 30:
                out.say("     ...")
                break
    sources = Counter(r["source"] if r["source"] in ("own", "missing") else "shared bundle" for r in tex)
    out.say("  where ours came from: " + ", ".join(f"{s} {n}" for s, n in sources.most_common()))

    # ---- marks and events -------------------------------------------------------------
    out.head("BOOKMARKS")
    marks_dir = os.path.join(run, "marks")
    for m in sorted(os.listdir(marks_dir)) if os.path.isdir(marks_dir) else []:
        files = sorted(os.listdir(os.path.join(marks_dir, m)))
        out.say(f"  {m}: {', '.join(f for f in files if not f.startswith('burst_'))}{' + burst' if any(f.startswith('burst_') for f in files) else ''}")
    for line in events:
        if "diag: MARK" in line:
            out.say("  " + line.strip())

    out.head("OTHER THINGS THE LOG SAYS")
    worth = re.compile(r"wgpu error|TROUBLE|can't be drawn|is left to the game|failed|panic|unavailable|didn't fit|LEFTOVER|jumped|stopped drawing|drawing a world again|matched no part")
    said = Counter()
    for line in events:
        if worth.search(line):
            said[re.sub(r"^\[\s*[\d.]+\]\s*", "", re.sub(r"\(\-?[\d.]+, \-?[\d.]+, \-?[\d.]+\)", "(...)", line))] += 1
    for line, n in said.most_common(40):
        out.say(f"  {n:4d} x {line[:260]}")
    return summary


def main(argv):
    if argv[:1] == ["--last"]:
        runs = latest_runs(int(argv[1]) if len(argv) > 1 else 2)
    elif argv:
        runs = [a if os.path.isdir(a) else os.path.join(DIAG, a) for a in argv]
    else:
        runs = latest_runs(1)
    if not runs:
        print(f"no runs in {DIAG}")
        return 1
    every = {}
    for run in runs:
        out = Report()
        summary = analyse(run, out)
        text = "\n".join(out.lines)
        print(text)
        with open(os.path.join(run, "report.txt"), "w", encoding="utf-8") as f:
            f.write(text + "\n")
        for c, s in summary.items():
            every[(os.path.basename(run), c)] = s
    if len(every) > 1:
        print("\nCOMPARED")
        print("--------")
        print(f"{'run / config':44s} {'fps':>6s} {'1%low':>6s} {'p99 ms':>7s} {'ourGPU':>7s} {'ourCPU':>7s} {'held':>6s}")
        for (run, c), s in every.items():
            print(f"{run[:38] + ' / ' + str(c):44s} {s['fps']:6.1f} {s['low1']:6.1f} {s['p99']:7.2f} {s.get('gpu', float('nan')):7.2f} {s['ours']:7.2f} {s['held']:6.2f}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
