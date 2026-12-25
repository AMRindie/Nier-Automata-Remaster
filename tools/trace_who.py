"""What a frame trace says about who draws what: its passes, how the lit pass's draws blend and test
depth, which of them the remake view left to the game, and which have no draw in the depth pre-pass.

usage: python -I tools/trace_who.py <trace folder>
"""
import collections
import csv
import sys

rows = list(csv.DictReader(open(sys.argv[1] + "/draws.csv", newline="")))
by_pass = collections.defaultdict(list)
for r in rows:
    by_pass[int(r["pass"])].append(r)
pre = [p for p in by_pass if any(r["vs"].startswith("zmap") for r in by_pass[p])]
fwd = [p for p in by_pass if sum(r["ps"].startswith("ps_fp") for r in by_pass[p]) > 20]
print("passes:", {p: len(v) for p, v in sorted(by_pass.items()) if len(v) > 3})
print("pre-pass", pre, "forward", fwd)


def state(r):
    return "blend %s(%s,%s) mask %s | z test %s write %s func %s | cull %s" % (r["blend"], r["src"], r["dst"], r["write_mask"], r["ztest"], r["zwrite"], r["zfunc"], r["cull"])


for name, passes in (("pre-pass", pre), ("forward", fwd)):
    states = collections.Counter(state(r) for p in passes for r in by_pass[p])
    print("\n%s states:" % name)
    for s, n in states.most_common():
        print("  %4d  %s" % (n, s))

fwd_rows = [r for p in fwd for r in by_pass[p]]
who = collections.Counter(r["who"] for r in fwd_rows)
print("\nforward draws by who made them (0 game, 1 ours, 2 both):", dict(who))
left = collections.Counter()
for r in fwd_rows:
    if r["who"] == "0":
        left[(r["model"] or "(unrecognised)", r["vs"], r["ps"], state(r))] += 1
print("\nforward draws left to the game:")
for (m, vs, ps, st), n in sorted(left.items(), key=lambda x: -x[1])[:50]:
    print("  %3d %-30s %-22s %-28s %s" % (n, m, vs, ps, st))

# Forward draws with no depth pre-pass draw covering them.
P = collections.defaultdict(list)
for p in pre:
    for r in by_pass[p]:
        P[(r["model"], r["group"], r["world"])].append((int(r["start"]), int(r["count"])))
only = collections.Counter()
for r in fwd_rows:
    if not r["model"]:
        continue
    s, c = int(r["start"]), int(r["count"])
    if not any(s2 <= s and s + c <= s2 + c2 for s2, c2 in P.get((r["model"], r["group"], r["world"]), [])):
        only[(r["model"], r["vs"], r["ps"], r["who"])] += 1
print("\nforward draws of recognised models with no pre-pass draw (who):", sum(only.values()))
for (m, vs, ps, w), n in sorted(only.items(), key=lambda x: -x[1])[:40]:
    print("  %3d %-30s %-22s %-28s who %s" % (n, m, vs, ps, w))

# Later passes on the scene's targets: what else draws.
print("\nother passes with model draws:")
for p in sorted(by_pass):
    if p in pre or p in fwd:
        continue
    models = collections.Counter((r["model"], r["vs"], r["ps"], state(r)) for r in by_pass[p] if r["model"])
    for (m, vs, ps, st), n in models.most_common(12):
        print("  pass %2d %3d %-28s %-26s %-30s %s" % (p, n, m, vs, ps, st))
