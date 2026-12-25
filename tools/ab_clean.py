#!/usr/bin/env python3
"""Clean every document with two or more git-zippy binaries, one process per
document, one document at a time, each binary in a fresh repository; print
clean-time statistics per binary and whether the pointers are equal (OUTDIR/LABEL.json:
the sha256 of each pointer, to compare with runs made with other settings).

    ab_clean.py OUTDIR DOCDIR LABEL=BIN [LABEL=BIN ...] [--env NAME=VALUE]

Document names are not printed."""
import argparse, hashlib, json, os, statistics as st, subprocess, time
from pathlib import Path


def q(v, p):
    v = sorted(v)
    return v[min(len(v) - 1, int(p * len(v)))]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("docs")
    ap.add_argument("bins", nargs="+", metavar="LABEL=BIN")
    ap.add_argument("--env", action="append", default=[])
    a = ap.parse_args()
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith("ZIPPY_")}
    env.update(dict(e.split("=", 1) for e in a.env))
    docs = sorted(p for p in Path(a.docs).iterdir() if p.suffix.lower() in (".docx", ".odt", ".epub"))
    pointers = {}
    for spec in a.bins:
        label, binary = spec.split("=", 1)
        repo = out / f"repo-{label}"
        subprocess.run(["git", "init", "-q", str(repo)], check=True)
        subprocess.run(["git", "-C", str(repo), "config", "zippy.setup", "5"], check=True)
        times, ptrs, failed = [], [], 0
        for d in docs:
            data = d.read_bytes()
            t = time.perf_counter()
            p = subprocess.run([binary, "clean", "d.docx"], input=data, capture_output=True, cwd=repo, env=env)
            times.append(time.perf_counter() - t)
            failed += p.returncode != 0
            ptrs.append(p.stdout)
        pointers[label] = ptrs
        # sha256 of each pointer, in document order: to compare runs made with other settings
        (out / f"{label}.json").write_text(json.dumps([hashlib.sha256(x).hexdigest() for x in ptrs]))
        print(f"{label:10} {len(docs)} documents: median {st.median(times)*1000:6.1f} ms  p90 {q(times,.9)*1000:6.1f}"
              f"  p99 {q(times,.99)*1000:7.1f}  max {max(times)*1000:6.0f}  sum {sum(times):6.1f} s  failed {failed}",
              flush=True)
    labels = list(pointers)
    for other in labels[1:]:
        same = sum(x == y for x, y in zip(pointers[labels[0]], pointers[other]))
        print(f"pointers {labels[0]} vs {other}: {same}/{len(docs)} identical")


if __name__ == "__main__":
    main()
