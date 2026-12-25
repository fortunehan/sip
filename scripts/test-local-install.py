#!/usr/bin/env python3
# [INPUT]: scripts/local-install.sh, scripts/macos_sign.py, clang, codesign, git
# [OUTPUT]: unittest results for installing into a clone's local directory
# [POS]: macOS only. Temporary directories, fake ad-hoc signed bundles, HOME redirected, LaunchServices stubbed,
#        open and osascript recorded instead of run. Never touches a real app, ~/.local/bin or the network.
# [PROTOCOL]: Update this header on change, then check AGENTS.md
import hashlib
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIB = ROOT / "scripts" / "local-install.sh"
SIGN = ROOT / "scripts" / "macos_sign.py"
OURS = "ai.qiaomu.sip"
PICKER = "io.sipapp.Sip-paddle"


def sha(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def tree_digest(path):
    h = hashlib.sha256()
    for p in sorted(Path(path).rglob("*")):
        h.update(str(p.relative_to(path)).encode())
        if p.is_file() and not p.is_symlink():
            h.update(p.read_bytes())
    return h.hexdigest()


@unittest.skipUnless(sys.platform == "darwin", "macOS only")
class LocalInstallTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="sip-local-install-")).resolve()
        self.home = self.tmp / "home"
        self.dest = self.tmp / "Tools"
        self.home.mkdir()
        self.dest.mkdir()
        self.calls = self.tmp / "calls.log"
        self.calls.write_text("")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def make_bundle(self, path, bundle_id=OURS, tag="v1", sign=True):
        macos = path / "Contents" / "MacOS"
        macos.mkdir(parents=True)
        (path / "Contents" / "Info.plist").write_bytes(plistlib.dumps({
            "CFBundleIdentifier": bundle_id, "CFBundleExecutable": "Sip",
            "CFBundlePackageType": "APPL", "CFBundleName": "Sip",
        }))
        for name in ("Sip", "sip-cli"):
            src = self.tmp / f"{name}-{tag}.c"
            src.write_text(f'int main(void) {{ return 0; }} const char *tag = "{name}-{tag}";\n')
            subprocess.run(["/usr/bin/clang", "-x", "c", str(src), "-o", str(macos / name)], check=True)
        if sign:
            subprocess.run([sys.executable, "-B", str(SIGN), "sign", str(path)], check=True, capture_output=True)
        return path

    def bash(self, script, check=False):
        # The user's UTF-8 locale: bash 3.2 then reads a CJK byte right after $name as part of the name.
        env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin:" + str(Path(sys.executable).parent), "HOME": str(self.home),
               "LANG": "en_US.UTF-8",
               "SIP_LSREGISTER": "/usr/bin/true", "CALLS": str(self.calls), "ROOT_DIR": str(ROOT)}
        prelude = f'''set -euo pipefail
source "{LIB}"
open() {{ echo "open $*" >>"$CALLS"; }}
osascript() {{ echo "osascript $*" >>"$CALLS"; }}
export -f open osascript
'''
        proc = subprocess.run(["/bin/bash", "-c", prelude + script], env=env, capture_output=True, text=True)
        if check and proc.returncode != 0:
            self.fail(proc.stderr)
        return proc

    def install(self, src, target=None):
        target = target or self.dest / "细品.app"
        main, cli = sha(src / "Contents/MacOS/Sip"), sha(src / "Contents/MacOS/sip-cli")
        return self.bash(f'sip_install_custom "{src}" "{target}" {main} {cli} && sip_register_app "{target}" '
                         f'&& sip_link_cli "{target}/Contents/MacOS/sip-cli"')

    def assert_nothing_launched(self):
        self.assertEqual(self.calls.read_text(), "", "no app was opened or quit")

    def test_no_bare_variable_before_non_ascii_text(self):
        pattern = re.compile(r"\$[A-Za-z_][A-Za-z0-9_]*[^\x00-\x7f]")
        for script in (LIB, ROOT / "scripts" / "install-local.sh"):
            for n, line in enumerate(script.read_text().splitlines(), 1):
                self.assertIsNone(pattern.search(line), f"{script.name}:{n} needs ${{name}}: {line.strip()}")

    # -- configuration --

    def git_repo(self, value=None):
        repo = self.tmp / "repo"
        subprocess.run(["git", "init", "-q", str(repo)], check=True)
        if value is not None:
            subprocess.run(["git", "-C", str(repo), "config", "--local", "sip.localInstallDir", value], check=True)
        return repo

    def test_directory_setting(self):
        self.assertEqual(self.bash(f'sip_local_install_dir "{self.git_repo()}"', check=True).stdout, "")
        shutil.rmtree(self.tmp / "repo")
        self.assertEqual(self.bash(f'sip_local_install_dir "{self.git_repo(str(self.dest) + "/")}"', check=True).stdout,
                         f"{self.dest}\n")
        link = self.tmp / "ToolsLink"
        link.symlink_to(self.dest)
        nested = self.tmp / "via"
        nested.symlink_to(self.tmp)
        for bad in ["Tools", "/", f"{self.dest}/../Tools", f"{self.tmp}//Tools", f"{self.tmp}/./Tools", str(link),
                    f"{nested}/Tools", str(self.tmp / "missing"), str(self.calls)]:
            shutil.rmtree(self.tmp / "repo")
            proc = self.bash(f'sip_local_install_dir "{self.git_repo(bad)}"')
            self.assertNotEqual(proc.returncode, 0, bad)
            self.assertEqual(proc.stdout, "", bad)

    # -- install --

    def test_first_install_then_update_keeps_the_previous_copy(self):
        picker = self.make_bundle(self.dest / "Sip.app", PICKER, "picker")
        picker_before = tree_digest(picker)
        v1 = self.make_bundle(self.tmp / "v1" / "Sip.app", tag="v1")
        proc = self.install(v1)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        target = self.dest / "细品.app"
        self.assertEqual(sha(target / "Contents/MacOS/Sip"), sha(v1 / "Contents/MacOS/Sip"))
        self.assertFalse((self.dest / ".细品.app.staging").exists())
        self.assertFalse((self.dest / ".细品.app.previous").exists())
        self.assertEqual(os.readlink(self.home / ".local/bin/sip"), str(target / "Contents/MacOS/sip-cli"))

        v2 = self.make_bundle(self.tmp / "v2" / "Sip.app", tag="v2")
        proc = self.install(v2)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(sha(target / "Contents/MacOS/Sip"), sha(v2 / "Contents/MacOS/Sip"))
        self.assertEqual(sha(self.dest / ".细品.app.previous/Contents/MacOS/Sip"), sha(v1 / "Contents/MacOS/Sip"))
        self.assertEqual(tree_digest(picker), picker_before, "the app next to it is untouched")
        self.assert_nothing_launched()

    def test_refuses_a_target_that_is_not_ours(self):
        src = self.make_bundle(self.tmp / "src" / "Sip.app")
        target = self.dest / "细品.app"
        cases = {
            "another app": lambda: self.make_bundle(target, PICKER, "other"),
            "unknown folder": lambda: (target / "Contents").mkdir(parents=True),
            "plain file": lambda: target.write_text("x"),
            "symlink": lambda: target.symlink_to(self.make_bundle(self.tmp / "elsewhere" / "Sip.app", tag="e")),
        }
        for label, make in cases.items():
            with self.subTest(label):
                make()
                before = os.readlink(target) if target.is_symlink() else tree_digest(target) if target.is_dir() else target.read_text()
                proc = self.install(src)
                self.assertNotEqual(proc.returncode, 0)
                after = os.readlink(target) if target.is_symlink() else tree_digest(target) if target.is_dir() else target.read_text()
                self.assertEqual(after, before)
                self.assertFalse((self.home / ".local/bin/sip").exists())
                if target.is_symlink() or target.is_file():
                    target.unlink()
                else:
                    shutil.rmtree(target)
        self.assert_nothing_launched()

    def test_refuses_foreign_leftovers_and_a_foreign_source(self):
        src = self.make_bundle(self.tmp / "src" / "Sip.app")
        foreign = self.make_bundle(self.dest / ".细品.app.previous", PICKER, "left")
        before = tree_digest(foreign)
        self.assertNotEqual(self.install(src).returncode, 0)
        self.assertEqual(tree_digest(foreign), before)
        shutil.rmtree(foreign)
        other = self.make_bundle(self.tmp / "other" / "Sip.app", PICKER, "o")
        self.assertNotEqual(self.install(other).returncode, 0)
        self.assertFalse((self.dest / "细品.app").exists())
        self.assert_nothing_launched()

    def test_a_wrong_digest_keeps_the_installed_copy(self):
        v1 = self.make_bundle(self.tmp / "v1" / "Sip.app", tag="v1")
        self.assertEqual(self.install(v1).returncode, 0)
        target = self.dest / "细品.app"
        before = tree_digest(target)
        v2 = self.make_bundle(self.tmp / "v2" / "Sip.app", tag="v2")
        proc = self.bash(f'sip_install_custom "{v2}" "{target}" {"0" * 64} {sha(v2 / "Contents/MacOS/sip-cli")}')
        self.assertNotEqual(proc.returncode, 0)
        self.assertEqual(tree_digest(target), before)
        self.assertFalse((self.dest / ".细品.app.staging").exists())
        self.assert_nothing_launched()

    def test_cli_link_only_replaces_our_own_link(self):
        src = self.make_bundle(self.tmp / "src" / "Sip.app")
        link = self.home / ".local/bin/sip"
        link.parent.mkdir(parents=True)
        target_cli = str(self.dest / "细品.app/Contents/MacOS/sip-cli")
        old = self.make_bundle(self.tmp / "old" / "Sip.app", tag="old")
        picker = self.make_bundle(self.tmp / "picker" / "Sip.app", PICKER, "p")
        cases = [
            ("regular file", lambda: link.write_text("#!/bin/sh\n"), False),
            ("unrelated link", lambda: link.symlink_to("/usr/bin/true"), False),
            ("link into another app", lambda: link.symlink_to(picker / "Contents/MacOS/sip-cli"), False),
            ("link into an older Sip", lambda: link.symlink_to(old / "Contents/MacOS/sip-cli"), True),
            ("dangling Sip link", lambda: link.symlink_to(self.tmp / "gone/Sip.app/Contents/MacOS/sip-cli"), True),
        ]
        for label, make, replaced in cases:
            with self.subTest(label):
                make()
                before = os.readlink(link) if link.is_symlink() else link.read_text()
                out = self.bash(f'sip_link_cli "{target_cli}"', check=True).stdout.strip()
                if replaced:
                    self.assertEqual(out, "linked")
                    self.assertEqual(os.readlink(link), target_cli)
                else:
                    self.assertEqual(out, "skipped")
                    self.assertEqual(os.readlink(link) if link.is_symlink() else link.read_text(), before)
                link.unlink()
        self.assertTrue(src.exists())
        self.assert_nothing_launched()


if __name__ == "__main__":
    unittest.main()
