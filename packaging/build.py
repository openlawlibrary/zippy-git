#!/usr/bin/env python3
"""Build the download for the system this runs on, into dist/.

  python packaging/build.py              build, then pack
  python packaging/build.py --no-build   pack what was built before

Linux:   dist/zippy-git-VERSION-linux-x64.tar.gz
Windows: dist/zippy-git-VERSION-windows-x64.zip
Both also write the debug symbols as a separate -symbols file, and list every
file of this version found in dist/ in SHA256SUMS.

Needs what `cargo build` needs (docs/how-to/install.md) and, on Linux, objcopy
and `pip install cargo-zigbuild ziglang`: the program then runs on any system
with glibc 2.28 or newer, not only on ones as new as the build machine.
"""

import argparse
import gzip
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
DIST = ROOT / "dist"
BUILD = ROOT / "target-dist"
WINDOWS = os.name == "nt"
TARGET = "x86_64-pc-windows-msvc" if WINDOWS else "x86_64-unknown-linux-gnu"
GLIBC = "2.28"

# C libraries compiled into the program: the crate that carries each one, and
# the licence file inside that crate.
C_LIBRARIES = {
    "libgit2-sys": ("libgit2", "libgit2/COPYING"),
    "libz-sys": ("zlib", "src/zlib/LICENSE"),
    "libz-ng-sys": ("zlib-ng", "src/zlib-ng/LICENSE.md"),
    "bzip2-sys": ("bzip2", "bzip2-1.0.8/LICENSE"),
    "lzma-sys": ("liblzma (XZ Utils)", "xz-5.2/COPYING"),
}
LICENCE_FILE = re.compile(r"^(licen[cs]e|copying|notice|copyright|unlicense)", re.I)


def run(*command, **kwargs):
    return subprocess.run([str(c) for c in command], cwd=ROOT, check=True, **kwargs)


def build():
    env = dict(os.environ)
    env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    # Messages name source files. Without this they would carry the folders,
    # and so the user name, of whoever built the download.
    flags = [f"--remap-path-prefix={folder}={name}" for folder, name in
             ((Path.home(), "home"), (cargo_home(), "cargo"), (ROOT, "zippy-git"))]  # the last match wins
    if WINDOWS:
        # The C++ runtime goes into the program: not every PC has VCRUNTIME140.dll.
        flags += ["-Ctarget-feature=+crt-static", "-Clink-arg=/PDBALTPATH:%_PDB%"]
        # The same for the C libraries' messages (Linux needs nothing here).
        env["CFLAGS_" + TARGET.replace("-", "_")] = f"/d1trimfile:{Path.home()}\\"
        env["CMAKE_TOOLCHAIN_FILE"] = str(HERE / "static-crt.cmake")
        command, target = "build", TARGET
    else:
        command, target = "zigbuild", f"{TARGET}.{GLIBC}"
    if any(" " in f for f in flags):
        sys.exit("build.py: build in a folder without spaces in its path")
    env["RUSTFLAGS"] = " ".join(flags)
    run("cargo", command, "--release", "--locked", "--target", target, "--target-dir", BUILD, env=env)


def cargo_home():
    return Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo")


def check_no_private_paths(program):
    data = program.read_bytes().lower()
    home = str(Path.home()).lower()
    for form in {home, home.replace("\\", "/")}:
        at = data.find(form.encode())
        if at >= 0:
            sys.exit(f"build.py: the program contains a path of this computer: {data[at:at + 150]!r}")


def linked_packages():
    """The crates that end up in the program (no build tools, no macros)."""
    out = run("cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET,
              stdout=subprocess.PIPE).stdout
    data = json.loads(out)
    packages = {p["id"]: p for p in data["packages"]}
    nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
    root = data["resolve"]["root"]
    seen, todo = set(), [root]
    while todo:
        ident = todo.pop()
        if ident in seen:
            continue
        seen.add(ident)
        for dep in nodes[ident]["deps"]:
            macro = any("proc-macro" in t["kind"] for t in packages[dep["pkg"]]["targets"])
            if not macro and any(k["kind"] is None for k in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    return packages[root], sorted((packages[i] for i in seen - {root}), key=lambda p: (p["name"], p["version"]))


def read(path):
    return path.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip()


def licences(version, packages):
    """One text with the licence of everything compiled into the program."""
    sections, same = [], {}

    def add(title, licence, files):
        lines = ["=" * 78, title, f"Licence: {licence}", "=" * 78, ""]
        if not files:
            lines += ["The package has no licence file of its own.", ""]
        for name, text in files:
            if text in same:
                lines += [f"{name}: same text as in {same[text]}, above.", ""]
            else:
                same[text] = title
                lines += [f"--- {name} ---", "", text, ""]
        sections.append("\n".join(lines))

    extra = sorted(p for p in (HERE / "licenses").iterdir())
    copyleft = []
    for p in packages:
        folder = Path(p["manifest_path"]).parent
        files = [(f.name, read(f)) for f in sorted(folder.iterdir()) if f.is_file() and LICENCE_FILE.match(f.name)]
        title = f"{p['name']} {p['version']}"
        add(title, p["license"], files)
        if re.search(r"GPL", p["license"] or "") and " OR " not in p["license"]:
            copyleft.append(f"{title} ({p['license']})")
        if p["name"] in C_LIBRARIES:
            library, path = C_LIBRARIES[p["name"]]
            add(f"{library}, compiled in by {title}", "see the text", [(Path(path).name, read(folder / path))])
    for f in extra:
        add(f.stem, "see the text", [(f.name, read(f))])

    head = f"""Licences of the software compiled into git-zippy {version}

zippy-git itself is under the Apache License 2.0 (LICENSE). The program also
contains the Rust standard library (MIT or Apache-2.0,
https://github.com/rust-lang/rust) and the packages below.

Under the GNU Lesser General Public License, statically linked:
{chr(10).join('  ' + c for c in copyleft) or '  none'}
You may replace such a library with a modified version: the complete source of
git-zippy {version}, with the exact version of every package in Cargo.lock and
the build steps, is at https://github.com/openlawlibrary/zippy-git. Point Cargo
at your version with a [patch.crates-io] section and build again.
"""
    return head + "\n" + "\n".join(sections)


def linux_program(built, work):
    """The program without its debug symbols, and the symbols as a file."""
    program, symbols = work / "git-zippy", work / "git-zippy.debug"
    run("objcopy", "--only-keep-debug", built, symbols)
    # The link has to be made from the symbols' folder: it stores only the name.
    subprocess.run(["objcopy", "--strip-all", f"--add-gnu-debuglink={symbols.name}", str(built), program.name],
                   cwd=work, check=True)
    needed = run("objdump", "-T", program, stdout=subprocess.PIPE, text=True).stdout
    newest = max(tuple(map(int, v.split("."))) for v in re.findall(r"GLIBC_([0-9.]+)", needed))
    if newest > tuple(map(int, GLIBC.split("."))):
        sys.exit(f"build.py: the program needs glibc {'.'.join(map(str, newest))}, newer than {GLIBC}")
    return program, symbols


def windows_program(built):
    data = built.read_bytes().lower()
    for dll in (b"vcruntime140", b"api-ms-win-crt"):
        if dll in data:
            sys.exit(f"build.py: the program still needs {dll.decode()}*.dll")
    return built, built.with_name("git_zippy.pdb")


def pack(path, folder, files):
    """files: (name, bytes, executable). Fixed dates and owners, so that the
    same input gives the same archive."""
    if path.suffix == ".zip":
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
            for name, data, _ in files:
                info = zipfile.ZipInfo(f"{folder}/{name}", (1980, 1, 1, 0, 0, 0))
                info.compress_type = zipfile.ZIP_DEFLATED
                z.writestr(info, data)
        return
    with open(path, "wb") as raw, gzip.GzipFile("", "wb", 9, raw, mtime=0) as gz, tarfile.open(fileobj=gz, mode="w") as t:
        for name, data, executable in files:
            info = tarfile.TarInfo(f"{folder}/{name}")
            info.size, info.mode = len(data), 0o755 if executable else 0o644
            t.addfile(info, io.BytesIO(data))


def text(path, crlf=False):
    data = path.read_bytes().replace(b"\r\n", b"\n")
    return data.replace(b"\n", b"\r\n") if crlf else data


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--no-build", action="store_true", help="pack what is already in target-dist/")
    if not parser.parse_args().no_build:
        build()

    package, linked = linked_packages()
    version = package["version"]
    built = BUILD / TARGET / "release" / ("git-zippy.exe" if WINDOWS else "git-zippy")
    said = run(built, "version", stdout=subprocess.PIPE, text=True).stdout.strip()
    if said != f"git-zippy {version}":
        sys.exit(f"build.py: the program says '{said}', expected 'git-zippy {version}'")
    program, symbols = windows_program(built) if WINDOWS else linux_program(built, built.parent.parent)

    check_no_private_paths(program)

    DIST.mkdir(exist_ok=True)
    system, ending = ("windows-x64", "zip") if WINDOWS else ("linux-x64", "tar.gz")
    folder = f"zippy-git-{version}"
    scripts = ["install.cmd", "install.ps1"] if WINDOWS else ["install.sh"]
    files = [(program.name, program.read_bytes(), True)]
    files += [(s, text(HERE / s, WINDOWS), True) for s in scripts]
    files += [
        ("README.txt", text(HERE / f"README-{system}.txt", WINDOWS), False),
        ("LICENSE.txt", text(ROOT / "LICENSE", WINDOWS), False),
        ("THIRD-PARTY-LICENSES.txt", licences(version, linked).replace("\n", "\r\n" if WINDOWS else "\n").encode(), False),
    ]
    pack(DIST / f"{folder}-{system}.{ending}", folder, files)
    pack(DIST / f"{folder}-{system}-symbols.{ending}", folder, [(symbols.name, symbols.read_bytes(), False)])

    downloads = sorted(p for p in DIST.glob(f"{folder}-*") if p.name.endswith((".zip", ".tar.gz")))
    sums = "".join(f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n" for p in downloads)
    (DIST / "SHA256SUMS").write_bytes(sums.encode())
    for p in downloads:
        print(f"{p.stat().st_size / 1e6:6.1f} MB  dist/{p.name}")


if __name__ == "__main__":
    main()
