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
import unittest.mock

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def git(root, *args, **kw):
    """git in the repository at `root`, whatever the caller's environment
    names: a pre-push hook in a linked worktree exports GIT_DIR, which
    would point every call at that worktree's repository and index."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    return subprocess.run(["git", "-c", "safe.directory=*", *args], cwd=root, env=env, check=True,
                          capture_output=True, **kw).stdout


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
    lines = git(root, "ls-files", "-s", "-z", "scripts").split(b"\0")
    return [(meta.split()[0].decode(), path.decode()) for meta, _, path in
            (line.partition(b"\t") for line in lines if line)]


def head_of(entries, root=ROOT):
    """`head(path)`: the first two bytes of `path`'s staged blob, for the
    regular files of `entries` (one `git cat-file --batch`)."""
    paths = [p for m, p in entries if m in ("100644", "100755")]
    out = git(root, "cat-file", "--batch", input=b"".join(b":" + p.encode() + b"\n" for p in paths))
    heads, at = {}, 0
    for p in paths:
        header_end = out.index(b"\n", at)
        header = out[at:header_end].split()
        # "<sha> blob <size>", else ":<path> missing", whose path may hold spaces
        if header[-1] == b"missing" or len(header) != 3 or header[1] != b"blob":
            raise SystemExit(f"test-script-modes: {p} is not one staged blob ({b' '.join(header).decode()}): "
                             "an unmerged path? Resolve it first")
        size = int(header[2])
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
        # under a GIT_DIR naming another repository, as a pre-push hook in a
        # linked worktree has it: that repository's index is left alone
        with tempfile.TemporaryDirectory() as d, tempfile.TemporaryDirectory() as decoy:
            git(decoy, "init", "-q")
            index = os.path.join(decoy, ".git", "index")
            with unittest.mock.patch.dict(os.environ, {"GIT_DIR": os.path.join(decoy, ".git"),
                                                       "GIT_INDEX_FILE": index}):
                git(d, "init", "-q")
                os.makedirs(os.path.join(d, "scripts"))
                path = os.path.join(d, "scripts", "x.py")
                with open(path, "w") as f:
                    f.write("#!/usr/bin/env python3\n")
                git(d, "add", "scripts/x.py")
                with open(path, "w") as f:
                    f.write("print(1)\n")  # unstaged: the index still has the shebang at 100644
                entries = tracked(d)
                self.assertEqual(entries, [("100644", "scripts/x.py")])
                self.assertEqual(len(mode_errors(entries, head_of(entries, d))), 1)
            self.assertFalse(os.path.exists(index))
            self.assertEqual(git(decoy, "ls-files"), b"")

    def test_an_unmerged_path_is_named(self):
        with tempfile.TemporaryDirectory() as d:
            git(d, "init", "-q")
            os.makedirs(os.path.join(d, "scripts"))
            for gone in ("scripts/gone.py", "scripts/a b.py"):
                with self.assertRaises(SystemExit) as cm:
                    head_of([("100644", gone)], d)
                self.assertIn(f"{gone} is not one staged blob", str(cm.exception))

    def test_every_tracked_script_agrees(self):
        entries = tracked()
        self.assertEqual(mode_errors(entries, head_of(entries)), [])


if __name__ == "__main__":
    unittest.main()
