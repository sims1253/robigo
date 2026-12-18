#!/usr/bin/env python3
"""Cross-check a start's input record against what the process did
(strace) and asked (LD_PRELOAD getenv logger), up to the boundary the record
was last written at.

    xcheck.py RECORD STRACE GETENVLOG [BOUNDARY_INDEX]

Prints each path the process touched, and each variable it read, before the
record's final write that the record does not name, with the syscall."""
import os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

rec_path, trace_path, envlog_path = sys.argv[1:4]
rec_name = os.path.abspath(rec_path)

def unesc(s):
    if s == '""':
        return ""
    return re.sub(r"%([0-9A-Fa-f]{2})", lambda m: chr(int(m.group(1), 16)), s)

paths, envs, kinds, cmds = set(), set(), {}, []
envall = False
for line in open(rec_path):
    f = line.split()
    if not f or f[0] in ("boundary", "end", "robigo-start-inputs"):
        continue
    k = f[0]
    kinds[k] = kinds.get(k, 0) + 1
    if k in ("env", "env-unset"):
        envs.add(unesc(f[1]))
    elif k == "env-all":
        envall = True
    elif k in ("file", "lfile", "file-absent", "lfile-absent", "lib", "lib-absent", "dir", "dir-absent",
               "realpath", "realpath-absent", "readlink", "readlink-absent", "glob", "glob-error"):
        paths.add(unesc(f[1]))
        if k.startswith("realpath") and len(f) > 2:
            paths.add(unesc(f[2]))
    elif k in ("dlopen",):
        paths.add(unesc(f[1]))
        if len(f) > 2:
            paths.add(unesc(f[2]))
    elif k in ("cwd", "exe"):
        paths.add(unesc(f[1]))
    elif k == "cmd":
        cmds.append(unesc(f[1]))

# the record's last write: its rename in the trace
lines = open(trace_path).read().split("\n")
end = None
for i, l in enumerate(lines):
    if ("rename(" in l or "renameat" in l) and rec_name in l and ".tmp" in l:
        end = i
if end is None:
    sys.exit("no rename of the record in the trace")
cwd = None
main_pid = None
def why(p, call, args, ret, err, pid):
    if pid != main_pid:
        return "child process (a recorded cmd: " + "; ".join(cmds) + ")" if cmds else "child process"
    if call == "getrandom":
        return "getrandom: std's hash seeds (process-local)"
    if call == "uname":
        return "uname(2): recorded as fact uname"
    if call == "readlink" and err == "EINVAL":
        return "a realpath() component walk (its result is a realpath entry)"
    if p.startswith(("/proc/self/maps",)):
        return "the main thread's stack bounds (process-local)"
    if p in ("/etc/ld.so.cache", "/etc/ld.so.preload"):
        return "the dynamic linker (its results are lib and dlopen entries)"
    if p in ("/etc/nsswitch.conf", "/etc/passwd", "/proc/self/loginuid", "/"):
        return "the name service behind getpwuid_r/getlogin_r (their results are facts)"
    if p.startswith(("/usr/lib/locale/", "/usr/share/locale/locale.alias", "/usr/lib/x86_64-linux-gnu/gconv/")):
        return "the C library's locale data behind newlocale (locale entries; archive and directory recorded)"
    if p == "" and call in ("statx", "newfstatat"):
        return "fstat of an open descriptor (its file is recorded)"
    return None
SYS = re.compile(r'^(\d+)\s+(\w+)\((.*)\)\s+=\s+(-?\d+|\?)(?:\s+(\w+))?')
seen = {}
for l in lines[:end]:
    m = SYS.match(l)
    if not m:
        continue
    pid, call, args, ret, err = m.groups()
    if main_pid is None:
        main_pid = pid
    strs = re.findall(r'"((?:[^"\\]|\\.)*)"', args)
    if call in ("getcwd",) and strs:
        cwd = strs[0]
        continue
    if call in ("chdir",) and strs:
        continue
    if not strs:
        continue
    p = strs[0].encode().decode("unicode_escape")
    if call in ("openat", "open") and re.search(r"O_WRONLY|O_RDWR", args) and "O_CREAT" in args:
        continue  # a write of the process's own
    if call in ("mkdir", "mkdirat", "unlink", "unlinkat", "rmdir", "rename", "renameat", "renameat2", "chmod", "fchmodat", "utimensat"):
        continue
    if call in ("execve",):
        continue
    if p.startswith(("/proc/self/", "/dev/", "/sys/")):
        kind = "kernel"
    else:
        kind = None
    full = p if p.startswith("/") or cwd is None else os.path.join(cwd, p)
    if p in paths or full in paths or os.path.normpath(full) in paths:
        continue
    seen.setdefault((p, why(p, call, args, ret, err, pid) or "UNEXPLAINED"), []).append(f"{call}={ret}{(' ' + err) if err else ''}")
print(f"# record: {sum(kinds.values())} entries ({', '.join(f'{k} {v}' for k, v in sorted(kinds.items()))})")
print(f"# trace: {end} lines before the record's last write")
print("# paths the process touched before the boundary that the record does not name:")
by = {}
for (p, w), calls in sorted(seen.items()):
    by.setdefault(w, []).append(f"{p!r} {' '.join(sorted(set(calls)))[:120]}")
for w in sorted(by, key=lambda w: (w != "UNEXPLAINED", w)):
    print(f"## {w}: {len(by[w])}")
    for l in by[w]:
        print(f"   {l}")

names = []
first = None
for l in open(envlog_path):
    f = l.rstrip("\n").split(" ", 2)
    if len(f) < 3:
        continue
    first = first or f[0]
    if f[0] != first:
        continue  # a child process's (a recorded cmd)
    if f[1] == "rename" and f[2] == rec_name:
        last = len(names)
    names.append((f[1], f[2]))
upto = names[:last]
print("# variables read (getenv) before the boundary that the record does not name:")
INSTR = {"ROBIGO_START_INPUTS": "the recorder's own variable (never an input)",
         "ROBIGO_START_INPUTS_COMPARE": "the recorder's own variable (never an input)"}
# a variable the process set or unset before it read it is no input
written, first_read_after_write = set(), set()
for k, n in upto:
    if k in ("setenv", "unsetenv"):
        written.add(n)
    elif k == "getenv" and n in written:
        first_read_after_write.add(n)
missing = sorted({n for k, n in upto if k == "getenv" and n not in envs})
for n in sorted(first_read_after_write & set(missing)):
    INSTR_W = INSTR.setdefault(n, "set by the process before it read it (a write of the start's own)")

for n in missing:
    print(f"env {n}  {INSTR.get(n, 'UNEXPLAINED')}")
print(f"# getenv calls before the boundary: {sum(1 for k, _ in upto if k == 'getenv')}, distinct {len({n for k, n in upto if k == 'getenv'})}, recorded env entries {len(envs)}{' + env-all' if envall else ''}")
