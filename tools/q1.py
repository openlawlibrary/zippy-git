#!/usr/bin/env python3
"""Open question 1 in Rust: deduce first vs preflate only, per fallback document.

    q1.py OUTDIR DOCDIR [--zippy BIN]

Pass 1 cleans every document once (default: deduce first, all threads) to find
the fallback documents (a pointer with deflate=, preflate= or residual=1).
Pass 2 cleans those again: ZIPPY_THREADS=1 (deduce first, serial) and
ZIPPY_DEDUCE=0 (no search: preflate only). Serial, one document at a time.
Prints medians and sums; writes q1.json. Document names are not printed."""
import argparse, json, os, statistics as st, subprocess, sys, time
from pathlib import Path


def clean(binary, repo, doc, env_extra):
    env = {k: v for k, v in os.environ.items() if not k.startswith("ZIPPY_")}
    env.update(env_extra)
    data = doc.read_bytes()
    t = time.perf_counter()
    p = subprocess.run([binary, "clean", doc.name], input=data, capture_output=True, cwd=repo, env=env)
    return time.perf_counter() - t, p.returncode, p.stdout


def counts(ptr: bytes):
    s = ptr.decode("utf-8", "replace")
    return {"deflate": s.count(" deflate=") - s.count(" residual=1"), "preflate": s.count(" preflate="),
            "residual": s.count(" residual=1"), "bytes": len(ptr)}


def q(v, p):
    v = sorted(v)
    return v[min(len(v) - 1, int(p * len(v)))]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("docs")
    ap.add_argument("--zippy", default=str(Path(__file__).resolve().parent.parent / "target" / "release" / "git-zippy"))
    a = ap.parse_args()
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    repo = out / "repo"
    if not repo.exists():
        subprocess.run(["git", "init", "-q", str(repo)], check=True)
        subprocess.run(["git", "-C", str(repo), "config", "zippy.setup", "5"], check=True)
    docs = sorted(p for p in Path(a.docs).iterdir() if p.suffix.lower() in (".docx", ".odt", ".epub"))
    rows = []
    t0 = time.perf_counter()
    for d in docs:
        t, rc, ptr = clean(a.zippy, repo, d, {})
        c = counts(ptr)
        rows.append({"doc": d.name, "t_default": t, "rc": rc, **{f"default_{k}": v for k, v in c.items()}})
    print(f"pass 1: {len(docs)} documents in {time.perf_counter() - t0:.1f} s", flush=True)
    fb = [r for r in rows if r["default_deflate"] or r["default_preflate"] or r["default_residual"]]
    print(f"fallback documents: {len(fb)}", flush=True)
    for r in fb:
        d = Path(a.docs) / r["doc"]
        t, _, p1 = clean(a.zippy, repo, d, {"ZIPPY_THREADS": "1"})
        r["t_serial"] = t
        # Again with the defaults: like the two runs here, its objects are
        # already in the repository (pass 1 wrote them), so the times compare.
        t2, _, p2 = clean(a.zippy, repo, d, {})
        r["t_default2"] = t2
        r["serial_same"] = p1 == p2
        t, _, p0 = clean(a.zippy, repo, d, {"ZIPPY_DEDUCE": "0"})
        r["t_nodeduce"] = t
        r.update({f"nodeduce_{k}": v for k, v in counts(p0).items()})
    (out / "q1.json").write_text(json.dumps(rows, indent=1))

    def line(name, v):
        print(f"  {name:34} median {st.median(v)*1000:7.1f} ms  p90 {q(v,.9)*1000:7.1f}  p99 {q(v,.99)*1000:7.1f}"
              f"  max {max(v)*1000:7.0f}  sum {sum(v):6.1f} s")
    print(f"all {len(rows)} documents, default:")
    line("clean", [r["t_default"] for r in rows])
    print(f"{len(fb)} fallback documents:")
    line("deduce first, all threads", [r["t_default2"] for r in fb])
    line("deduce first, 1 thread", [r["t_serial"] for r in fb])
    line("preflate only (ZIPPY_DEDUCE=0)", [r["t_nodeduce"] for r in fb])
    print(f"  pointers equal 1 thread vs all: {sum(r['serial_same'] for r in fb)}/{len(fb)}")
    need_helper_d = sum(1 for r in fb if r["default_preflate"])
    need_helper_n = sum(1 for r in fb if r["nodeduce_preflate"])
    print(f"  documents needing preflate: deduce first {need_helper_d}, preflate only {need_helper_n}")
    print(f"  parts: deduce first deflate {sum(r['default_deflate'] for r in fb)} preflate {sum(r['default_preflate'] for r in fb)}"
          f" residual {sum(r['default_residual'] for r in fb)}; preflate only preflate {sum(r['nodeduce_preflate'] for r in fb)}"
          f" residual {sum(r['nodeduce_residual'] for r in fb)}")
    pd, pn = sum(r["default_bytes"] for r in fb), sum(r["nodeduce_bytes"] for r in fb)
    print(f"  pointer bytes: deduce first {pd}, preflate only {pn} ({(pn - pd) / pn * 100:.1f}% saved by deduce)")


if __name__ == "__main__":
    main()
