"""metrics-report.py - compares runs recorded with BEER_METRICS=<file.csv>.

One row per run over the same stretch of each: from the first frame in the
world (the start's pipeline hold over, draws drawn), skip S seconds, then
take the next SPAN seconds. Per run: frames, average fps, median and 95th /
99th percentile frame time, the 1% low (the average fps of the slowest 1% of
frames), the longest frame, frames over 50 and 100 ms, median draws, and the
card's GPU clock if a gpu-watch file is given beside it.

A run made with BEER_FLIP=<SWITCH>:<seconds> (one switch turned to its other
value and back at that interval) is split by its `flip` column into two rows:
"<run> own" (the switch's own value) and "<run> other". The first SETTLE
seconds after each change are left out of both.

A second table, for long sessions (the memory gate), compares memory at 10
minutes in the world with the end of the run: card memory in use, the
layer's own card memory, the kept mip textures, the process's committed
memory and working set. Growth of more than ~150 MB per 10 minutes after
the first 10 is flagged.

Usage:
  python -I metrics-report.py run1.csv[=label] [run2.csv[=label] ...] [skip=S] [span=S] [gpu=watch.txt,...]

  skip=S   seconds left out after the first frame in the world (default 15)
  span=S   seconds measured after that (default 120; 0 = to the end)
  settle=S seconds left out after each BEER_FLIP change (default 2)
  gpu=...  gpu-watch files, one per run in the same order (median GPU MHz
           while the card was busy)

Compare runs only where median draws are within ~10% and the GPU clock
matches: fps follows the clock about 1:1.
"""
import csv
import statistics
import sys


def load(path):
    with open(path, newline="", encoding="utf-8", errors="replace") as f:
        return [r for r in csv.DictReader(f) if r.get("t_s")]


def num(r, key):
    v = r.get(key, "")
    try:
        return float(v) if v != "" else None
    except ValueError:
        return None


def world(rows):
    """Rows from the first frame in the world on."""
    for i, r in enumerate(rows):
        if r.get("loading") == "0" and (num(r, "draws") or 0) > 0:
            return rows[i:]
    return []


def stretch(rows, skip, span):
    if not rows:
        return []
    t0 = num(rows[0], "t_s") + skip
    t1 = t0 + span if span > 0 else float("inf")
    return [r for r in rows if t0 <= num(r, "t_s") < t1]


def pct(sorted_vals, share):
    if not sorted_vals:
        return float("nan")
    return sorted_vals[min(len(sorted_vals) - 1, round((len(sorted_vals) - 1) * share))]


def gpu_mhz(path):
    """Median graphics clock while the card was more than 80% busy."""
    if not path:
        return None
    clocks, header = [], None
    for line in open(path, encoding="ascii", errors="replace"):
        parts = line.split()
        if not parts:
            continue
        if parts[0].startswith("#Date") or (parts[0] == "#" and "pclk" in parts):
            header = [p for p in parts if p != "#"]
            header[0] = header[0].lstrip("#")
            continue
        if parts[0].startswith("#") or header is None or len(parts) != len(header):
            continue
        rec = dict(zip(header, parts))
        try:
            if float(rec.get("sm", "0")) > 80:
                clocks.append(float(rec["pclk"]))
        except (KeyError, ValueError):
            pass
    return statistics.median(clocks) if clocks else None


def flip_parts(part, settle):
    """With a `flip` column (BEER_FLIP): the rows of each phase, the first
    `settle` seconds after every change left out. None without one."""
    if not any(r.get("flip") in ("0", "1") for r in part):
        return None
    own, other = [], []
    last, changed = None, None
    for r in part:
        phase = r.get("flip")
        if phase not in ("0", "1"):
            continue
        t = num(r, "t_s")
        if phase != last:
            last, changed = phase, t
        if t - changed < settle:
            continue
        (own if phase == "0" else other).append(r)
    return own, other


def frame_table(runs, skip, span, settle):
    head = f"{'run':<22}{'frames':>7}{'fps':>7}{'med ms':>8}{'p95':>7}{'p99':>7}{'1% low':>8}{'longest':>9}{'>50ms':>7}{'>100ms':>7}{'draws':>7}{'MHz':>6}"
    print(head)
    print("-" * len(head))
    split = []
    for label, rows, mhz in runs:
        part = stretch(world(rows), skip, span)
        parts = flip_parts(part, settle)
        if parts is None:
            split.append((label, part, mhz))
        else:
            split.append((label[:16] + " own", parts[0], mhz))
            split.append((label[:16] + " other", parts[1], mhz))
    for label, part, mhz in split:
        times = [num(r, "frame_ms") for r in part if num(r, "frame_ms") is not None]
        if len(times) < 10:
            print(f"{label:<22} too few frames in the world ({len(times)})")
            continue
        s = sorted(times)
        slowest = s[-max(1, len(s) // 100):]
        low = 1000.0 / statistics.mean(slowest)
        fps = 1000.0 * len(times) / sum(times)
        draws = statistics.median(num(r, "draws") or 0 for r in part)
        print(
            f"{label:<22}{len(times):>7}{fps:>7.1f}{pct(s, 0.5):>8.1f}{pct(s, 0.95):>7.1f}{pct(s, 0.99):>7.1f}"
            f"{low:>8.1f}{s[-1]:>9.1f}{sum(t > 50 for t in s):>7}{sum(t > 100 for t in s):>7}{draws:>7.0f}"
            f"{(f'{mhz:.0f}' if mhz else '-'):>6}"
        )


MEMORY = [
    ("card_used_mb", "card"),
    ("layer_card_mb", "layer"),
    ("kept_mips_mb", "kept"),
    ("commit_mb", "commit"),
    ("working_set_mb", "ws"),
]


def at_time(rows, t):
    for r in rows:
        if num(r, "t_s") >= t:
            return r
    return rows[-1] if rows else None


def memory_table(runs):
    print()
    print("memory, MB: at 10 min in the world -> at the end (growth per 10 min after the first 10)")
    for label, rows, _ in runs:
        w = world(rows)
        if not w:
            continue
        t0 = num(w[0], "t_s")
        t_end = num(w[-1], "t_s")
        minutes = (t_end - t0) / 60
        if minutes < 12:
            print(f"{label:<22} {minutes:.1f} min in the world: too short for the memory check (needs 12+)")
            continue
        a, b = at_time(w, t0 + 600), w[-1]
        span10 = (t_end - num(a, "t_s")) / 600
        cells, flagged = [], False
        for key, name in MEMORY:
            va, vb = num(a, key), num(b, key)
            if va is None or vb is None:
                continue
            rate = (vb - va) / span10 if span10 > 0 else 0
            mark = ""
            if key != "working_set_mb" and rate > 150:
                mark, flagged = " !", True
            cells.append(f"{name} {va:.0f}->{vb:.0f} ({rate:+.0f}){mark}")
        print(f"{label:<22} {minutes:.0f} min: " + ", ".join(cells))
        if flagged:
            print(f"{'':<22} ! grows by more than 150 MB per 10 minutes")


def main(argv):
    opts, files = {}, []
    for a in argv:
        k, _, v = a.partition("=")
        if k in ("skip", "span", "gpu", "settle") and v:
            opts[k] = v
        else:
            files.append(a)
    if not files:
        print(__doc__)
        return 1
    skip = float(opts.get("skip", 15))
    span = float(opts.get("span", 120))
    settle = float(opts.get("settle", 2))
    gpus = opts.get("gpu", "").split(",") if opts.get("gpu") else []
    runs = []
    for i, f in enumerate(files):
        at = f.lower().find(".csv=")
        path, label = (f[: at + 4], f[at + 5 :]) if at >= 0 else (f, "")
        if not label:
            label = path.replace("\\", "/").rsplit("/", 1)[-1].removesuffix(".csv")
        runs.append((label[:21], load(path), gpu_mhz(gpus[i]) if i < len(gpus) else None))
    print(f"stretch: {skip:.0f} s after the first frame in the world, then {'to the end' if span <= 0 else f'{span:.0f} s'}")
    frame_table(runs, skip, span, settle)
    memory_table(runs)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
