"""Tests of the packed download for the system they run on.

  python packaging/build.py
  python packaging/test_download.py

Each test unpacks dist/ into a temporary folder and installs from there with a
temporary home folder, so your own git settings and PATH are not touched.
"""

import hashlib
import os
import shutil
import subprocess
import tarfile
import tempfile
import unittest
import uuid
import zipfile
from pathlib import Path

DIST = Path(__file__).resolve().parent.parent / "dist"
WINDOWS = os.name == "nt"
PROGRAM = "git-zippy.exe" if WINDOWS else "git-zippy"


def download():
    pattern = "zippy-git-*-windows-x64.zip" if WINDOWS else "zippy-git-*-linux-x64.tar.gz"
    found = sorted(DIST.glob(pattern), key=lambda p: p.stat().st_mtime)
    if not found:
        raise unittest.SkipTest("no download in dist/: run packaging/build.py first")
    return found[-1]


class Download(unittest.TestCase):
    def setUp(self):
        archive = download()
        self.tmp = Path(tempfile.mkdtemp(prefix="zippy download "))  # a space, as in many user names
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        if WINDOWS:
            with zipfile.ZipFile(archive) as z:
                z.extractall(self.tmp)
        else:
            with tarfile.open(archive) as t:
                t.extractall(self.tmp, filter="data")
        self.unpacked = next(self.tmp.glob("zippy-git-*"))
        self.home = self.tmp / "home"
        self.home.mkdir()
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "ZIPPY_"))}
        # No other git-zippy of this machine on PATH.
        path = [d for d in os.environ["PATH"].split(os.pathsep) if d and not (Path(d) / PROGRAM).exists()]
        self.env.update(HOME=str(self.home), USERPROFILE=str(self.home), GIT_CONFIG_NOSYSTEM="1", ZIPPY_NO_PAUSE="1",
                        XDG_CONFIG_HOME=str(self.home / "xdg"), PATH=os.pathsep.join(path))
        if WINDOWS:
            self.env["LOCALAPPDATA"] = str(self.home / "AppData" / "Local")
            self.default = self.home / "AppData" / "Local" / "Programs" / "zippy-git"
            self.key = rf"Software\zippy-git-test-{uuid.uuid4().hex}"
            self.addCleanup(self.remove_key)
        else:
            self.default = self.home / ".local" / "bin"

    def remove_key(self):
        import winreg
        try:
            winreg.DeleteKey(winreg.HKEY_CURRENT_USER, self.key)
        except FileNotFoundError:
            pass

    def install(self, *options, check=True):
        if WINDOWS:
            command = [str(self.unpacked / "install.cmd"), "-EnvironmentKey", self.key, *options]
        else:
            command = [str(self.unpacked / "install.sh"), *options]
        done = subprocess.run(command, env=self.env, cwd=self.tmp, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True, errors="replace")
        if check:
            self.assertEqual(done.returncode, 0, done.stdout)
        return done

    def git(self, *args, cwd=None):
        done = subprocess.run(["git", *args], env=self.env, cwd=cwd or self.home, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True, errors="replace")
        self.assertEqual(done.returncode, 0, done.stdout)
        return done.stdout

    def on_path(self, folder):
        self.env["PATH"] = str(folder) + os.pathsep + self.env["PATH"]

    # What is in the download

    def test_contents(self):
        names = {p.name for p in self.unpacked.iterdir()}
        scripts = {"install.cmd", "install.ps1"} if WINDOWS else {"install.sh"}
        self.assertEqual(names, {PROGRAM, "README.txt", "LICENSE.txt", "THIRD-PARTY-LICENSES.txt"} | scripts)

    def test_licences_name_every_c_library_and_the_lgpl(self):
        text = (self.unpacked / "THIRD-PARTY-LICENSES.txt").read_text(encoding="utf-8")
        for wanted in ("libgit2, compiled in", "zlib, compiled in", "zlib-ng, compiled in", "bzip2, compiled in",
                       "liblzma (XZ Utils), compiled in", "preflate-rs", "(LGPL-3.0-or-later)",
                       "GNU LESSER GENERAL PUBLIC LICENSE", "GNU GENERAL PUBLIC LICENSE", "LINKING EXCEPTION"):
            self.assertIn(wanted, text)

    def test_no_paths_of_the_build_machine(self):
        data = (self.unpacked / PROGRAM).read_bytes()
        self.assertNotRegex(data, rb"(?i)/home/[a-z]|[a-z]:[\\/]users[\\/]")

    def test_checksums(self):
        lines = dict(reversed(line.split("  ")) for line in (DIST / "SHA256SUMS").read_text().splitlines())
        archive = download()
        self.assertEqual(lines[archive.name], hashlib.sha256(archive.read_bytes()).hexdigest())

    # Installing

    def test_install_then_store_and_restore_a_document(self):
        self.install()
        self.assertTrue((self.default / PROGRAM).is_file())
        self.on_path(self.default)
        self.assertIn("git-zippy", self.git("zippy", "version"))

        repo = self.home / "repo"
        self.git("init", "-q", str(repo))
        self.git("config", "user.name", "Test", cwd=repo)
        self.git("config", "user.email", "test@example.com", cwd=repo)
        document = repo / "report.docx"
        with zipfile.ZipFile(document, "w", zipfile.ZIP_DEFLATED) as z:
            z.writestr("[Content_Types].xml", "<Types/>" * 50)
            z.writestr("word/document.xml", "<w:p>Hello</w:p>" * 500)
        before = document.read_bytes()
        self.git("zippy", "track", "*.docx", cwd=repo)
        self.git("add", ".", cwd=repo)
        self.git("commit", "-qm", "Add report", cwd=repo)
        self.assertTrue(self.git("show", "HEAD:report.docx", cwd=repo).startswith("ZIPPY-POINTER"))
        document.unlink()
        self.git("checkout", "--", "report.docx", cwd=repo)
        self.assertEqual(document.read_bytes(), before)

    def test_install_twice_upgrades(self):
        self.install()
        (self.default / PROGRAM).write_bytes(b"an older version")
        self.install()
        self.assertEqual((self.default / PROGRAM).read_bytes(), (self.unpacked / PROGRAM).read_bytes())
        self.assertEqual([p.name for p in self.default.iterdir()], [PROGRAM])

    def test_upgrade_while_the_program_is_running(self):
        self.install()
        self.git("init", "-q")
        running = subprocess.Popen([str(self.default / PROGRAM), "filter-process"], env=self.env, cwd=self.home,
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        try:
            with self.assertRaises(subprocess.TimeoutExpired):
                running.wait(1)
            self.install()
            self.assertIsNone(running.poll())
        finally:
            running.kill()
            running.communicate()
        self.install()  # removes the copy that was in use
        self.assertEqual([p.name for p in self.default.iterdir()], [PROGRAM])

    def test_other_folder_and_no_configure(self):
        other = self.tmp / "my tools"
        if WINDOWS:
            self.install("-Dir", str(other), "-NoConfigure")
        else:
            self.install("--dir", str(other), "--no-configure")
        self.assertTrue((other / PROGRAM).is_file())
        self.assertFalse(self.default.exists())
        self.assertFalse((self.home / ".gitconfig").exists())

    def test_warns_about_another_copy_first_on_path(self):
        other = self.tmp / "other"
        other.mkdir()
        shutil.copy2(self.unpacked / PROGRAM, other / PROGRAM)
        self.on_path(other)
        self.assertIn("runs another copy", self.install().stdout)

    def test_without_the_program_next_to_it(self):
        (self.unpacked / PROGRAM).unlink()
        done = self.install(check=False)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("unpack the whole download first", done.stdout)
        self.assertFalse(self.default.exists())

    @unittest.skipIf(WINDOWS, "Linux")
    def test_says_when_the_folder_is_not_on_path(self):
        self.assertIn("is not on your PATH", self.install().stdout)
        self.on_path(self.default)
        self.assertNotIn("PATH", self.install().stdout)

    @unittest.skipIf(WINDOWS, "Linux")
    def test_a_link_to_a_build_is_replaced_not_written_through(self):
        build = self.tmp / "build"
        build.write_bytes(b"build output")
        self.default.mkdir(parents=True)
        (self.default / PROGRAM).symlink_to(build)
        self.install()
        self.assertEqual(build.read_bytes(), b"build output")
        self.assertFalse((self.default / PROGRAM).is_symlink())

    @unittest.skipIf(WINDOWS, "Linux")
    def test_unknown_option(self):
        done = self.install("--dirr", check=False)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("unknown option", done.stdout)
        self.assertFalse(self.default.exists())

    @unittest.skipUnless(WINDOWS, "Windows")
    def test_path_is_extended_once_and_kept_as_it_was(self):
        import winreg
        before = r"%USERPROFILE%\bin;C:\Some Tools"
        with winreg.CreateKey(winreg.HKEY_CURRENT_USER, self.key) as key:
            winreg.SetValueEx(key, "Path", 0, winreg.REG_EXPAND_SZ, before)
        for _ in range(2):
            self.install()
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, self.key) as key:
                self.assertEqual(winreg.QueryValueEx(key, "Path"), (f"{before};{self.default}", winreg.REG_EXPAND_SZ))


if __name__ == "__main__":
    unittest.main()
