#!/usr/bin/env python3
"""Clean every document with the Python extension and with the Rust binary
(single-file clean filters, same repository) and compare the pointers byte
for byte; then rebuild each Rust pointer with the Rust smudge and compare
with the original. Usage: parity.py OUTDIR [--corpus DIR ...] [--generated]"""
import argparse, concurrent.futures as cf, hashlib, os, subprocess, sys, time, zlib, struct, io, zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
PY_EXT = Path(os.environ.get("ZIPPY_PYTHON_EXT", HERE.parent.parent / "docx-git-extension-python"))
RUST = Path(os.environ.get("ZIPPY_RUST_BIN", HERE.parent / "target" / "release" / "git-zippy"))
PY = os.environ.get("ZIPPY_PYTHON", sys.executable)   # the Python with pygit2 and zlib-ng
sys.path.insert(0, str(PY_EXT / "tests"))

def generated():
    from framework import documents as d
    out = {}
    for name, (make, _) in d.ZIP_STRUCTURES.items():
        out[f"struct-{name}.docx"] = make()
    for kind in d.KINDS:
        for prod in d.PRODUCERS:
            doc = d.make_document(kind, paragraphs=40, images=2, producer=prod, seed=7) if "producer" in d.make_document.__code__.co_varnames else None
            if doc is not None:
                out[f"gen-{kind}-{prod}.{kind}"] = doc.to_bytes() if hasattr(doc, "to_bytes") else doc
    sys.path.insert(0, str(PY_EXT / "tests" / "perf"))
    import bench_versions as bv
    for prod in bv.PRODUCERS:
        try:
            out[f"bv-{prod}.docx"] = bv.document(prod, 0) if hasattr(bv, "document") else None
        except Exception as e:
            print("skip", prod, e)
    return {k: v for k, v in out.items() if v}

def run(cmd, data, cwd, env=None):
    t = time.perf_counter()
    p = subprocess.run(cmd, input=data, cwd=cwd, capture_output=True, env=env)
    return p, time.perf_counter() - t

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("--corpus", action="append", default=[])
    ap.add_argument("--generated", action="store_true")
    ap.add_argument("--jobs", type=int, default=6)
    ap.add_argument("--lfs", action="store_true")
    a = ap.parse_args()
    out = Path(a.out); out.mkdir(parents=True, exist_ok=True)
    repo = out / "repo"
    if not repo.exists():
        subprocess.run(["git", "init", "-q", str(repo)], check=True)
        (repo / ".gitattributes").write_text("* zippy-lfs\n" if a.lfs else "")
        subprocess.run(["git", "config", "zippy.setup", "5"], cwd=repo)
    docs = {}
    if a.generated:
        docs.update(generated())
    for c in a.corpus:
        for p in sorted(Path(c).rglob("*")):
            if p.is_file() and p.suffix.lower() in (".docx", ".odt", ".epub", ".pages", ".xlsx", ".pptx"):
                docs[p.name if len(a.corpus) == 1 else str(p)] = p
    env = dict(os.environ, ZIPPY_PREFLATE=str(PY_EXT / "preflate-helper/target/release/zippy-preflate"),
               GIT_CONFIG_NOSYSTEM="1")
    def one(name):
        data = docs[name] if isinstance(docs[name], bytes) else docs[name].read_bytes()
        rel = "d.docx"
        py, tpy = run([PY, str(PY_EXT / "clean_filter.py"), rel], data, repo, env)
        rs, trs = run([str(RUST), "clean", rel], data, repo, env)
        res = {"name": name, "size": len(data), "t_py": tpy, "t_rs": trs, "py_rc": py.returncode, "rs_rc": rs.returncode}
        res["same"] = py.returncode == 0 and rs.returncode == 0 and py.stdout == rs.stdout
        if not res["same"]:
            res["py_err"] = py.stderr.decode(errors="replace")[-600:]
            res["rs_err"] = rs.stderr.decode(errors="replace")[-600:]
            safe = hashlib.sha1(name.encode()).hexdigest()[:10]
            (out / f"{safe}.py.ptr").write_bytes(py.stdout); (out / f"{safe}.rs.ptr").write_bytes(rs.stdout)
            res["diff_files"] = safe
        if rs.returncode == 0:
            sm, tsm = run([str(RUST), "smudge", rel], rs.stdout, repo, env)
            res["t_rs_smudge"] = tsm
            res["rs_roundtrip"] = sm.stdout == data
            pysm, tpysm = run([PY, str(PY_EXT / "smudge_filter.py"), rel], rs.stdout, repo, env)
            res["t_py_smudge"] = tpysm
            res["py_roundtrip_of_rs"] = pysm.stdout == data
            if not res["rs_roundtrip"]:
                res["sm_err"] = sm.stderr.decode(errors="replace")[-600:]
        return res
    names = sorted(docs)
    results = []
    with cf.ThreadPoolExecutor(a.jobs) as ex:
        for r in ex.map(one, names):
            results.append(r)
            flag = "OK  " if r["same"] and r.get("rs_roundtrip") else "DIFF"
            print(f"{flag} {r['name'][:60]:60} {r['size']:>10} py {r['t_py']:.2f}s rs {r['t_rs']:.2f}s "
                  f"smudge rs {r.get('t_rs_smudge', 0):.2f}s py {r.get('t_py_smudge', 0):.2f}s "
                  f"rt={r.get('rs_roundtrip')} pyrt={r.get('py_roundtrip_of_rs')}", flush=True)
            if not r["same"]:
                print("   py:", r.get("py_err", "").strip()[-300:]); print("   rs:", r.get("rs_err", "").strip()[-300:])
    import json
    (out / "results.json").write_text(json.dumps(results, indent=1))
    same = sum(r["same"] for r in results); rt = sum(bool(r.get("rs_roundtrip")) for r in results)
    pyrt = sum(bool(r.get("py_roundtrip_of_rs")) for r in results)
    print(f"\n{same}/{len(results)} identical pointers, {rt}/{len(results)} Rust round trips, "
          f"{pyrt}/{len(results)} Python smudges of the Rust pointer")

main()
