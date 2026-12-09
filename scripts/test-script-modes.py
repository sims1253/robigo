#!/usr/bin/env python3
"""A tracked file under scripts/ that starts with `#!` is executable (mode
100755), and an executable one starts with `#!` (docs/verification.md):
AGENTS.md and the docs run scripts as commands (`scripts/perf.py run ...`),
which fail with "permission denied" when the mode is 100644, and a
mutation check that rewrites a file can drop its mode unseen (#1214's
cran-gate.py). Reads the index: its modes (`git ls-files -s scripts`) and
the staged content's first two bytes, so mode and content are one state.

    python3 scripts/test-script-modes.py
"""

import os
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def mode_errors(entries, head):
    """One message per file whose mode and first bytes disagree. `entries`:
    (mode, path) as the index has them; `head(path)`: the file's first two
    bytes. A symlink (120000) or submodule (160000) has neither."""
    out = []
    for mode, path in entries:
        if mode not in ("100644", "100755"):
            continue
        shebang = head(path) == b"#!"
        if shebang and mode != "100755":
            out.append(f"{path}: starts with #! but is not executable (git update-index --chmod=+x {path})")
        elif mode == "100755" and not shebang:
            out.append(f"{path}: is executable but does not start with #! (add one, or "
                       f"git update-index --chmod=-x {path})")
    return out


def tracked(root=ROOT):
    """(mode, path) of every file git tracks under scripts/."""
    lines = subprocess.run(["git", "-c", "safe.directory=*", "ls-files", "-s", "-z", "scripts"], cwd=root,
                           capture_output=True, check=True).stdout.split(b"\0")
    return [(meta.split()[0].decode(), path.decode()) for meta, _, path in
            (line.partition(b"\t") for line in lines if line)]


def head_of(entries, root=ROOT):
    """`head(path)`: the first two bytes of `path`'s staged blob, for the
    regular files of `entries` (one `git cat-file --batch`)."""
    paths = [p for m, p in entries if m in ("100644", "100755")]
    out = subprocess.run(["git", "-c", "safe.directory=*", "cat-file", "--batch"], cwd=root, check=True,
                         input=b"".join(b":" + p.encode() + b"\n" for p in paths), capture_output=True).stdout
    heads, at = {}, 0
    for p in paths:
        header_end = out.index(b"\n", at)
        size = int(out[at:header_end].split()[2])
        heads[p] = out[header_end + 1:header_end + 1 + min(size, 2)]
        at = header_end + 1 + size + 1
    return heads.__getitem__


class ScriptModes(unittest.TestCase):
    def check(self, files):
        return mode_errors([(m, p) for p, (m, _) in files.items()], lambda p: files[p][1])

    def test_a_shebang_file_must_be_executable(self):
        self.assertEqual(self.check({"scripts/a.py": ("100644", b"#!")}),
                         ["scripts/a.py: starts with #! but is not executable "
                          "(git update-index --chmod=+x scripts/a.py)"])

    def test_an_executable_file_must_start_with_a_shebang(self):
        errors = self.check({"scripts/b.py": ("100755", b"im")})
        self.assertEqual(len(errors), 1)
        self.assertTrue(errors[0].startswith("scripts/b.py: is executable but does not start with #!"), errors)

    def test_files_that_agree_pass(self):
        self.assertEqual(self.check({"scripts/c.sh": ("100755", b"#!"), "scripts/d.py": ("100644", b'"""'),
                                     "scripts/e": ("100644", b"")}), [])

    def test_links_and_submodules_are_not_files(self):
        self.assertEqual(self.check({"scripts/l": ("120000", b"#!"), "scripts/m": ("160000", b"")}), [])

    def test_the_index_is_read_with_its_modes(self):
        entries = dict((p, m) for m, p in tracked())
        self.assertEqual(entries.get("scripts/test-script-modes.py"), "100755")
        self.assertIn(entries.get("scripts/corpus.py"), ("100644", "100755"))

    def test_the_heads_are_the_staged_content(self):
        entries = tracked()
        head = head_of(entries)
        self.assertEqual(head("scripts/test-script-modes.py"), b"#!")
        self.assertEqual(len({p for m, p in entries if m in ("100644", "100755")}),
                         sum(1 for m, p in entries if m in ("100644", "100755")))

    def test_the_staged_content_decides_not_the_worktree(self):
        with tempfile.TemporaryDirectory() as d:
            git = lambda *a: subprocess.run(["git", "-c", "safe.directory=*", *a], cwd=d, check=True,
                                            capture_output=True)
            git("init", "-q")
            os.makedirs(os.path.join(d, "scripts"))
            path = os.path.join(d, "scripts", "x.py")
            with open(path, "w") as f:
                f.write("#!/usr/bin/env python3\n")
            git("add", "scripts/x.py")
            with open(path, "w") as f:
                f.write("print(1)\n")  # unstaged: the index still has the shebang at 100644
            entries = tracked(d)
            self.assertEqual(entries, [("100644", "scripts/x.py")])
            self.assertEqual(len(mode_errors(entries, head_of(entries, d))), 1)

    def test_every_tracked_script_agrees(self):
        entries = tracked()
        self.assertEqual(mode_errors(entries, head_of(entries)), [])


if __name__ == "__main__":
    unittest.main()
