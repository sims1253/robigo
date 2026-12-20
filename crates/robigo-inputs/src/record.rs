//! The record of a start's inputs: what it read of the outside world, in
//! the order it first read it, and the operations a later start needs to
//! trust it: [`Record::to_text`] and [`parse`] (the file
//! `ROBIGO_START_INPUTS` names, format [`FORMAT_VERSION`]),
//! [`Entry::recompute`] (the same observation made again, now) and
//! [`Record::compare`] (every comparable entry recomputed, and the entries
//! that cannot be compared named).
//!
//! # The format (version 1)
//!
//! Text, one entry per line, fields separated by one space. Every field
//! that holds outside bytes (a name, a value, a path) is escaped: a byte
//! below `!`, above `~`, `%` and `"` are written `%HH`, and an empty field
//! is `""`, so a line splits on spaces alone. The file is
//!
//! ```text
//! robigo-start-inputs 1
//! boundary <name>
//! <entry>
//! ...
//! end <name> <number of entries>
//! boundary <name>
//! ...
//! ```
//!
//! one section per boundary the start reached, each the whole record up to
//! that boundary (a later section starts with the earlier one's entries).
//! The entries:
//!
//! | line | what was read |
//! |---|---|
//! | `env NAME VALUE` | an environment variable that is set |
//! | `env-unset NAME` | an environment variable that is not set |
//! | `env-all COUNT DIGEST` | the whole environment (its sorted `NAME=VALUE` pairs' FNV-1a digest) |
//! | `file PATH KIND MODE SIZE MTIME_NS INO` | a file read or tested, `stat` (KIND `f`, `d`, `l` or `o`; MODE the permission bits, octal) |
//! | `lfile PATH KIND MODE SIZE MTIME_NS INO` | the same, `lstat` |
//! | `file-absent PATH ERRNO`, `lfile-absent PATH ERRNO` | a file looked for and not found (or not readable) |
//! | `test KIND PATH 0\|1` | a yes-or-no question about a path, and what the start was answered: KIND `access:MODE` (`access(2)` with that mode, `file.access()`), `writeable-dir` (`R_isWriteableDir`: `stat` says a directory and `access(W_OK)` succeeds), `exists`, `is-file`, `is-dir` (`stat` succeeds, and says that type) |
//! | `info PATH KIND MODE SIZE MTIME_NS INO CTIME_NS UID GID ATIME_NS` | a file `file.info()` reported (every field of its `stat` it returns; `file.mtime`, `file.size`, `file.mode` are made of it) |
//! | `owner PATH KIND MODE SIZE MTIME_NS INO CTIME_NS UID GID` | the same without the access time: `file.info()` of a file the start had read before (see below) |
//! | `owner-absent PATH ERRNO`, `info-absent PATH ERRNO` | the same, not found |
//! | `lib PATH KIND MODE SIZE MTIME_NS INO` | a shared object the process has loaded (the dynamic linker's) |
//! | `dir PATH COUNT DIGEST` | a directory listed (its sorted names' digest) |
//! | `dir-absent PATH ERRNO` | a directory that could not be listed |
//! | `cwd PATH`, `cwd` | the working directory (recorded before each relative path; bare `cwd` when `getcwd` failed) |
//! | `exe PATH`, `exe` | the running binary's path (`/proc/self/exe`; bare `exe` when absent) |
//! | `realpath PATH RESULT`, `realpath-absent PATH ERRNO` | a path resolved |
//! | `readlink PATH RESULT`, `readlink-absent PATH ERRNO` | a symbolic link read |
//! | `tty FD 0\|1` | whether a descriptor is a terminal |
//! | `fact KEY VALUE` | a fact of the process or the machine (`uid`, `euid`, `gid`, `groups`, `umask`, `sysconf:N`) |
//! | `locale MASK NAME RESULT`, `locale-absent MASK NAME` | a locale the C library made (`newlocale`), RESULT its category names and observed `nl_langinfo`/`localeconv` summaries |
//! | `dlopen NAME FILE`, `dlopen-absent NAME` | a shared object loaded by name, the file the dynamic linker found |
//! | `given KEY VALUE`, `given-unset KEY` | what the front end settled from its command line and build (options, `R_HOME`, build id) |
//! | `volatile KIND WHAT SITE DISPOSITION` | an input that cannot be compared next time |
//!
//! A `file` entry holds what a read depends on, not the access time, the
//! change time or the owner, which a read does not hand R code (and the
//! access time moves when a start reads the file: a record holding it
//! would differ from itself). A `test` entry holds what the start was
//! answered, not what the kernel answered from: `access(2)` also depends
//! on mount flags (a file system remounted read-only), ACLs, capabilities
//! and immutable flags, none of them in a `stat`, and an existence test
//! does not see a file's size or times. Recomputing the question is as
//! strict as what R code saw, no more and no less. `info` holds the access
//! time `file.info()` returned; when the start had read the same file
//! (by inode) before it asked, the time it saw was moved by its own read,
//! which a comparison before the start cannot predict, so the entry is
//! `owner` instead and a `volatile clock ... blocks` names the access time.
//!
//! DISPOSITION is `blocks` (the start cannot be snapshotted), `process:NOTE`
//! (the value stays in the process and never reaches the heap or the
//! isolate's persisted state) or `rebuilt:NOTE` (persisted state that the
//! front end makes again on every start, so a load rebuilds it).

use std::collections::HashMap;

/// The format's version, the second word of the file's first line.
pub const FORMAT_VERSION: u32 = 1;
/// The file's first word.
pub const MAGIC: &str = "robigo-start-inputs";

/// What a `stat` said of a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stat {
    pub kind: FileKind,
    /// The permission bits (`st_mode & 07777`): what `access` and
    /// `file.access` answer from.
    pub mode: u32,
    pub size: u64,
    /// Modification time, nanoseconds since the epoch.
    pub mtime_ns: i128,
    pub ino: u64,
}

/// What a `stat` said of a path beyond [`Stat`]: what `access` answers
/// from besides the permission bits (the owner and the group, and the
/// change time, which moves with any change of them or of an ACL), and the
/// access time when `file.info()` hands it to R code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Owner {
    pub stat: Stat,
    /// Status change time, nanoseconds since the epoch.
    pub ctime_ns: i128,
    pub uid: u32,
    pub gid: u32,
    /// Access time, nanoseconds since the epoch: `Some` in an `info` entry.
    pub atime_ns: Option<i128>,
}

/// A path's [`Owner`], or the `errno` of the failure.
pub type OwnerProbe = Result<Owner, i32>;

/// A yes-or-no question about a path whose answer is all the caller sees
/// ([`Entry::Test`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Test {
    /// `access(path, mode) == 0` (`mode` the C library's `F_OK`, `R_OK`,
    /// `W_OK`, `X_OK` bits).
    Access(i32),
    /// `R_isWriteableDir`: `stat` says a directory and `access(W_OK)`
    /// succeeds.
    WriteableDir,
    /// `stat` succeeds.
    Exists,
    /// `stat` succeeds and says a regular file.
    IsFile,
    /// `stat` succeeds and says a directory.
    IsDir,
}

impl Test {
    fn name(self) -> String {
        match self {
            Test::Access(m) => format!("access:{m}"),
            Test::WriteableDir => "writeable-dir".to_string(),
            Test::Exists => "exists".to_string(),
            Test::IsFile => "is-file".to_string(),
            Test::IsDir => "is-dir".to_string(),
        }
    }

    fn from_name(s: &str) -> Option<Test> {
        Some(match s {
            "writeable-dir" => Test::WriteableDir,
            "exists" => Test::Exists,
            "is-file" => Test::IsFile,
            "is-dir" => Test::IsDir,
            _ => Test::Access(s.strip_prefix("access:")?.parse().ok()?),
        })
    }
}

/// A `stat`'s file type, as far as a start cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    File,
    Dir,
    Symlink,
    Other,
}

impl FileKind {
    fn letter(self) -> &'static str {
        match self {
            FileKind::File => "f",
            FileKind::Dir => "d",
            FileKind::Symlink => "l",
            FileKind::Other => "o",
        }
    }

    fn from_letter(s: &str) -> Option<FileKind> {
        Some(match s {
            "f" => FileKind::File,
            "d" => FileKind::Dir,
            "l" => FileKind::Symlink,
            "o" => FileKind::Other,
            _ => return None,
        })
    }
}

/// A path's state: its `stat`, or the `errno` of the failure.
pub type Probe = Result<Stat, i32>;

/// The kinds of inputs that cannot be compared on a later start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The wall clock or a monotonic clock, or CPU times.
    Clock,
    /// The process id.
    Pid,
    /// A random draw, or a seed made from the clock.
    Random,
    /// The session's temporary directory (its name is random).
    TempDir,
    /// An external pointer made with an address in it.
    ExtPtr,
    /// A weak reference (and its finalizer) made.
    WeakRef,
    /// Something of the machine or the process not recomputed here (the
    /// password database, the host, the processor count, resource limits).
    Machine,
    /// A child process run (its output, its effects) that is not a
    /// recorded command (`cmd`).
    Child,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Clock => "clock",
            Kind::Pid => "pid",
            Kind::Random => "random",
            Kind::TempDir => "tempdir",
            Kind::ExtPtr => "extptr",
            Kind::WeakRef => "weakref",
            Kind::Machine => "machine",
            Kind::Child => "child",
        }
    }

    fn from_name(s: &str) -> Option<Kind> {
        Some(match s {
            "clock" => Kind::Clock,
            "pid" => Kind::Pid,
            "random" => Kind::Random,
            "tempdir" => Kind::TempDir,
            "extptr" => Kind::ExtPtr,
            "weakref" => Kind::WeakRef,
            "machine" => Kind::Machine,
            "child" => Kind::Child,
            _ => return None,
        })
    }
}

/// What a volatile input means for a snapshot of the start.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Disposition {
    /// The value may have reached the session's state: the start cannot be
    /// snapshotted.
    Blocks,
    /// The value stays in the process (a timer's origin, a fork check) and
    /// never reaches the heap or the persisted state.
    Process(String),
    /// Persisted state the front end makes again on every start (the
    /// temporary directory, the C library's seed): a load rebuilds it.
    Rebuilt(String),
}

impl Disposition {
    /// Whether the start cannot be snapshotted because of it.
    pub fn blocks(&self) -> bool {
        matches!(self, Disposition::Blocks)
    }

    fn encode(&self) -> String {
        match self {
            Disposition::Blocks => "blocks".to_string(),
            Disposition::Process(n) => format!("process:{}", esc(n.as_bytes())),
            Disposition::Rebuilt(n) => format!("rebuilt:{}", esc(n.as_bytes())),
        }
    }

    fn decode(s: &str) -> Option<Disposition> {
        if s == "blocks" {
            return Some(Disposition::Blocks);
        }
        let text = |t: &str| String::from_utf8(unesc(t)?).ok();
        if let Some(n) = s.strip_prefix("process:") {
            return Some(Disposition::Process(text(n)?));
        }
        if let Some(n) = s.strip_prefix("rebuilt:") {
            return Some(Disposition::Rebuilt(text(n)?));
        }
        None
    }
}

/// One input the start read.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Entry {
    /// An environment variable, `None` when it is not set.
    Env { name: Vec<u8>, value: Option<Vec<u8>> },
    /// The whole environment.
    EnvAll { count: usize, digest: u64 },
    /// A path read or tested; `follow` false for `lstat`.
    File { path: Vec<u8>, follow: bool, probe: Probe },
    /// A path whose whole `stat` R code sees (`file.info()`, following
    /// links); `atime` false when the access time is left out (the start
    /// read the file before it asked).
    Owner { path: Vec<u8>, atime: bool, probe: OwnerProbe },
    /// A question about a path and the answer the start was given.
    Test { test: Test, path: Vec<u8>, yes: bool },
    /// A shared object the dynamic linker loaded.
    Lib { path: Vec<u8>, probe: Probe },
    /// A directory listed: the number of its names and their digest.
    Dir { path: Vec<u8>, listing: Result<(usize, u64), i32> },
    /// `glob(pattern, flags)` (`GLOB_APPEND` left out): the number of its
    /// matches and their digest, or the error it returned.
    Glob { pattern: Vec<u8>, flags: i32, matches: Result<(usize, u64), i32> },
    /// The working directory (`None`: `getcwd` failed).
    Cwd { path: Option<Vec<u8>> },
    /// The running binary.
    Exe { path: Option<Vec<u8>> },
    /// `realpath(path)`.
    Realpath { path: Vec<u8>, result: Result<Vec<u8>, i32> },
    /// `readlink(path)`.
    Readlink { path: Vec<u8>, result: Result<Vec<u8>, i32> },
    /// `isatty(fd)`.
    Tty { fd: i32, is: bool },
    /// A fact of the process's identity.
    Fact { key: String, value: Vec<u8> },
    /// `newlocale(mask, name)`: the made locale's category names, `None`
    /// when the C library has no such locale.
    Locale { mask: i32, name: Vec<u8>, result: Option<Vec<u8>> },
    /// What the front end settled (an option, `R_HOME`, the build id);
    /// `None` when a later start no longer settles that key.
    Given { key: String, value: Option<Vec<u8>> },
    /// `dlopen(name)`: the file the dynamic linker found, `None` for none.
    Dlopen { name: Vec<u8>, found: Option<Vec<u8>> },
    /// `system(cmd, intern)`: `/bin/sh -c cmd` run, its status and, when
    /// `intern`, its output's length and digest (else 0 and 0).
    Command { cmd: Vec<u8>, intern: bool, status: i32, output: (usize, u64) },
    /// An input that cannot be compared: what it is, the site that read
    /// it (an R call or a source location), and what it means.
    Volatile { kind: Kind, what: String, site: String, disposition: Disposition },
}

impl Entry {
    #[inline]
    fn key_hash(&self) -> u64 {
        use std::hash::Hasher;
        let mut h = FxHasher(0);
        match self {
            Entry::Env { name, .. } => return Record::hash_env_name(name),
            Entry::EnvAll { .. } => h.write_u64(2),
            Entry::File { path, follow, .. } => {
                h.write_u64(3);
                h.write_u64(u64::from(*follow));
                h.write(path);
            }
            Entry::Owner { path, atime, .. } => {
                h.write_u64(4);
                h.write_u64(u64::from(*atime));
                h.write(path);
            }
            Entry::Test { test, path, .. } => {
                h.write_u64(5);
                std::hash::Hash::hash(test, &mut h);
                h.write(path);
            }
            Entry::Lib { path, .. } => {
                h.write_u64(6);
                h.write(path);
            }
            Entry::Dir { path, .. } => {
                h.write_u64(7);
                h.write(path);
            }
            Entry::Glob { pattern, flags, .. } => {
                h.write_u64(8);
                h.write_u64(*flags as u64);
                h.write(pattern);
            }
            Entry::Cwd { path, .. } => {
                h.write_u64(9);
                if let Some(p) = path {
                    h.write_u64(1);
                    h.write(p);
                } else {
                    h.write_u64(0);
                }
            }
            Entry::Exe { .. } => h.write_u64(10),
            Entry::Realpath { path, .. } => {
                h.write_u64(11);
                h.write(path);
            }
            Entry::Readlink { path, .. } => {
                h.write_u64(12);
                h.write(path);
            }
            Entry::Tty { fd, .. } => {
                h.write_u64(13);
                h.write_u64(*fd as u64);
            }
            Entry::Fact { key, .. } => {
                h.write_u64(14);
                h.write(key.as_bytes());
            }
            Entry::Locale { mask, name, .. } => {
                h.write_u64(15);
                h.write_u64(*mask as u64);
                h.write(name);
            }
            Entry::Given { key, .. } => {
                h.write_u64(16);
                h.write(key.as_bytes());
            }
            Entry::Dlopen { name, .. } => {
                h.write_u64(17);
                h.write(name);
            }
            Entry::Command { cmd, intern, .. } => {
                h.write_u64(18);
                h.write_u64(u64::from(*intern));
                h.write(cmd);
            }
            Entry::Volatile { kind, what, site, .. } => {
                h.write_u64(19);
                std::hash::Hash::hash(kind, &mut h);
                h.write(what.as_bytes());
                h.write_u64(0xff);
                h.write(site.as_bytes());
            }
        }
        h.finish()
    }

    #[inline]
    fn same_key(&self, other: &Entry) -> bool {
        match (self, other) {
            (Entry::Env { name: a, .. }, Entry::Env { name: b, .. }) => a == b,
            (Entry::EnvAll { .. }, Entry::EnvAll { .. }) => true,
            (Entry::File { path: a, follow: fa, .. }, Entry::File { path: b, follow: fb, .. }) => fa == fb && a == b,
            (Entry::Owner { path: a, atime: aa, .. }, Entry::Owner { path: b, atime: ab, .. }) => aa == ab && a == b,
            (Entry::Test { test: ta, path: a, .. }, Entry::Test { test: tb, path: b, .. }) => ta == tb && a == b,
            (Entry::Lib { path: a, .. }, Entry::Lib { path: b, .. }) => a == b,
            (Entry::Dir { path: a, .. }, Entry::Dir { path: b, .. }) => a == b,
            (Entry::Glob { pattern: a, flags: fa, .. }, Entry::Glob { pattern: b, flags: fb, .. }) => {
                fa == fb && a == b
            }
            (Entry::Cwd { path: a, .. }, Entry::Cwd { path: b, .. }) => a == b,
            (Entry::Exe { .. }, Entry::Exe { .. }) => true,
            (Entry::Realpath { path: a, .. }, Entry::Realpath { path: b, .. }) => a == b,
            (Entry::Readlink { path: a, .. }, Entry::Readlink { path: b, .. }) => a == b,
            (Entry::Tty { fd: a, .. }, Entry::Tty { fd: b, .. }) => a == b,
            (Entry::Fact { key: a, .. }, Entry::Fact { key: b, .. }) => a == b,
            (Entry::Locale { mask: ma, name: a, .. }, Entry::Locale { mask: mb, name: b, .. }) => ma == mb && a == b,
            (Entry::Given { key: a, .. }, Entry::Given { key: b, .. }) => a == b,
            (Entry::Dlopen { name: a, .. }, Entry::Dlopen { name: b, .. }) => a == b,
            (Entry::Command { cmd: a, intern: ia, .. }, Entry::Command { cmd: b, intern: ib, .. }) => {
                ia == ib && a == b
            }
            (
                Entry::Volatile { kind: ka, what: wa, site: sa, .. },
                Entry::Volatile { kind: kb, what: wb, site: sb, .. },
            ) => ka == kb && wa == wb && sa == sb,
            _ => false,
        }
    }

    /// Whether a later start can make the same observation and compare it.
    pub fn comparable(&self) -> bool {
        !matches!(self, Entry::Volatile { .. })
    }

    /// Whether the entry keeps the start from being snapshotted.
    pub fn blocks(&self) -> bool {
        matches!(self, Entry::Volatile { disposition, .. } if disposition.blocks())
    }

    /// The path the entry names, when it names one (whether it is relative
    /// decides whether the working directory is an input).
    pub fn path(&self) -> Option<&[u8]> {
        match self {
            Entry::File { path, .. }
            | Entry::Owner { path, .. }
            | Entry::Test { path, .. }
            | Entry::Lib { path, .. }
            | Entry::Dir { path, .. }
            | Entry::Glob { pattern: path, .. }
            | Entry::Realpath { path, .. }
            | Entry::Readlink { path, .. } => Some(path),
            _ => None,
        }
    }

    /// The same observation made now: the environment and the front end's
    /// settled values from `now`, the rest from the system. A volatile
    /// entry is itself (it cannot be compared).
    pub fn recompute(&self, now: &Now) -> Entry {
        match self {
            Entry::Env { name, .. } => Entry::Env { name: name.clone(), value: now.env(name).map(<[u8]>::to_vec) },
            Entry::EnvAll { .. } => {
                let (count, digest) = env_digest(now.env.iter().map(|(n, v)| (n.as_slice(), v.as_slice())));
                Entry::EnvAll { count, digest }
            }
            Entry::File { path, follow, probe } => {
                let cur_probe = crate::sys::probe(path, *follow);
                if let (Ok(old), Ok(cur)) = (probe, cur_probe)
                    && now.is_under_tree_root(path)
                    && tree_stat_matches(*old, cur)
                {
                    return self.clone();
                }
                Entry::File { path: path.clone(), follow: *follow, probe: cur_probe }
            }
            Entry::Owner { path, atime, .. } => {
                Entry::Owner { path: path.clone(), atime: *atime, probe: crate::sys::owner(path, *atime) }
            }
            Entry::Test { test, path, .. } => {
                Entry::Test { test: *test, path: path.clone(), yes: crate::sys::test(*test, path) }
            }
            Entry::Lib { path, probe } => {
                let cur_probe = crate::sys::probe(path, true);
                if let (Ok(old), Ok(cur)) = (probe, cur_probe)
                    && now.is_under_tree_root(path)
                    && tree_stat_matches(*old, cur)
                {
                    return self.clone();
                }
                Entry::Lib { path: path.clone(), probe: cur_probe }
            }
            Entry::Dir { path, .. } => Entry::Dir { path: path.clone(), listing: crate::sys::listing(path) },
            Entry::Glob { pattern, flags, .. } => Entry::Glob {
                pattern: pattern.clone(),
                flags: *flags,
                matches: crate::sys::glob_matches(pattern, *flags),
            },
            Entry::Cwd { .. } => Entry::Cwd { path: crate::sys::cwd() },
            Entry::Exe { .. } => Entry::Exe { path: crate::sys::exe() },
            Entry::Realpath { path, .. } => Entry::Realpath { path: path.clone(), result: crate::sys::realpath(path) },
            Entry::Readlink { path, .. } => Entry::Readlink { path: path.clone(), result: crate::sys::readlink(path) },
            Entry::Tty { fd, .. } => Entry::Tty { fd: *fd, is: crate::sys::isatty(*fd) },
            Entry::Fact { key, .. } => {
                Entry::Fact { key: key.clone(), value: crate::sys::fact(key).unwrap_or_else(|| b"?".to_vec()) }
            }
            Entry::Locale { mask, name, .. } => {
                // (a locale named "" is the environment's, which the C
                // library reads through getenv: made again from the name
                // `now`'s environment gives each category)
                let result = if name.is_empty() {
                    crate::sys::locale_names_with(*mask, |cat| now.env_locale_name(cat))
                } else {
                    crate::sys::locale_names(*mask, name)
                };
                Entry::Locale { mask: *mask, name: name.clone(), result }
            }
            Entry::Given { key, .. } => Entry::Given { key: key.clone(), value: now.given(key).map(<[u8]>::to_vec) },
            // A record file may come from an untrusted source: never re-load
            // recorded shared objects or re-run recorded shell commands unless
            // the caller explicitly opted in (`Now::with_allow_exec(true)`).
            Entry::Dlopen { name, .. } if !now.allow_exec => Entry::Volatile {
                kind: Kind::Machine,
                what: format!("a recorded dlopen, not re-loaded without opt-in: {}", String::from_utf8_lossy(name)),
                site: "compare".to_string(),
                disposition: Disposition::Blocks,
            },
            Entry::Dlopen { name, .. } => Entry::Dlopen { name: name.clone(), found: crate::sys::dlopen_found(name) },
            Entry::Command { cmd, .. } if !now.allow_exec => Entry::Volatile {
                kind: Kind::Child,
                what: format!("a recorded command, not re-run without opt-in: {}", String::from_utf8_lossy(cmd)),
                site: "compare".to_string(),
                disposition: Disposition::Blocks,
            },
            Entry::Command { cmd, intern, .. } => {
                let (status, output) = crate::sys::run_command(cmd, *intern, &now.env);
                Entry::Command { cmd: cmd.clone(), intern: *intern, status, output }
            }
            Entry::Volatile { .. } => self.clone(),
        }
    }

    /// The entry's line in the file (without the newline).
    pub fn to_line(&self) -> String {
        let stat = |tag: &str, path: &[u8], s: &Stat| {
            format!("{tag} {} {} {:o} {} {} {}", esc(path), s.kind.letter(), s.mode, s.size, s.mtime_ns, s.ino)
        };
        match self {
            Entry::Env { name, value: Some(v) } => format!("env {} {}", esc(name), esc(v)),
            Entry::Env { name, value: None } => format!("env-unset {}", esc(name)),
            Entry::EnvAll { count, digest } => format!("env-all {count} {digest:016x}"),
            Entry::File { path, follow, probe } => {
                let tag = if *follow { "file" } else { "lfile" };
                match probe {
                    Ok(s) => stat(tag, path, s),
                    Err(e) => format!("{tag}-absent {} {e}", esc(path)),
                }
            }
            Entry::Owner { path, atime, probe } => {
                let tag = if *atime { "info" } else { "owner" };
                match probe {
                    Ok(o) => {
                        let mut l = stat(tag, path, &o.stat);
                        l.push_str(&format!(" {} {} {}", o.ctime_ns, o.uid, o.gid));
                        if let Some(a) = o.atime_ns {
                            l.push_str(&format!(" {a}"));
                        }
                        l
                    }
                    Err(e) => format!("{tag}-absent {} {e}", esc(path)),
                }
            }
            Entry::Test { test, path, yes } => format!("test {} {} {}", test.name(), esc(path), u8::from(*yes)),
            Entry::Lib { path, probe } => match probe {
                Ok(s) => stat("lib", path, s),
                Err(e) => format!("lib-absent {} {e}", esc(path)),
            },
            Entry::Dir { path, listing: Ok((n, d)) } => format!("dir {} {n} {d:016x}", esc(path)),
            Entry::Dir { path, listing: Err(e) } => format!("dir-absent {} {e}", esc(path)),
            Entry::Glob { pattern, flags, matches: Ok((n, d)) } => {
                format!("glob {} {flags} {n} {d:016x}", esc(pattern))
            }
            Entry::Glob { pattern, flags, matches: Err(e) } => format!("glob-error {} {flags} {e}", esc(pattern)),
            Entry::Cwd { path: Some(p) } => format!("cwd {}", esc(p)),
            Entry::Cwd { path: None } => "cwd".to_string(),
            Entry::Exe { path: Some(p) } => format!("exe {}", esc(p)),
            Entry::Exe { path: None } => "exe".to_string(),
            Entry::Realpath { path, result: Ok(r) } => format!("realpath {} {}", esc(path), esc(r)),
            Entry::Realpath { path, result: Err(e) } => format!("realpath-absent {} {e}", esc(path)),
            Entry::Readlink { path, result: Ok(r) } => format!("readlink {} {}", esc(path), esc(r)),
            Entry::Readlink { path, result: Err(e) } => format!("readlink-absent {} {e}", esc(path)),
            Entry::Tty { fd, is } => format!("tty {fd} {}", u8::from(*is)),
            Entry::Fact { key, value } => format!("fact {} {}", esc(key.as_bytes()), esc(value)),
            Entry::Locale { mask, name, result: Some(r) } => format!("locale {mask} {} {}", esc(name), esc(r)),
            Entry::Locale { mask, name, result: None } => format!("locale-absent {mask} {}", esc(name)),
            Entry::Given { key, value: Some(v) } => format!("given {} {}", esc(key.as_bytes()), esc(v)),
            Entry::Given { key, value: None } => format!("given-unset {}", esc(key.as_bytes())),
            Entry::Dlopen { name, found: Some(f) } => format!("dlopen {} {}", esc(name), esc(f)),
            Entry::Dlopen { name, found: None } => format!("dlopen-absent {}", esc(name)),
            Entry::Command { cmd, intern, status, output: (n, d) } => {
                format!("cmd {} {} {status} {n} {d:016x}", esc(cmd), u8::from(*intern))
            }
            Entry::Volatile { kind, what, site, disposition } => format!(
                "volatile {} {} {} {}",
                kind.name(),
                esc(what.as_bytes()),
                esc(site.as_bytes()),
                disposition.encode()
            ),
        }
    }

    /// An entry from its line.
    pub fn from_line(line: &str) -> Result<Entry, String> {
        let bad = || format!("robigo: not a start-inputs entry: {line}");
        let f: Vec<&str> = line.split(' ').collect();
        let bytes = |i: usize| f.get(i).and_then(|s| unesc(s)).ok_or_else(bad);
        let text = |i: usize| String::from_utf8(bytes(i)?).map_err(|_| bad());
        let num = |i: usize| f.get(i).and_then(|s| s.parse::<i64>().ok()).ok_or_else(bad);
        let errno = |i: usize| num(i).map(|e| e as i32);
        let stat = |i: usize| -> Result<Stat, String> {
            Ok(Stat {
                kind: f.get(i).and_then(|k| FileKind::from_letter(k)).ok_or_else(bad)?,
                mode: f.get(i + 1).and_then(|s| u32::from_str_radix(s, 8).ok()).ok_or_else(bad)?,
                size: f.get(i + 2).and_then(|s| s.parse().ok()).ok_or_else(bad)?,
                mtime_ns: f.get(i + 3).and_then(|s| s.parse().ok()).ok_or_else(bad)?,
                ino: f.get(i + 4).and_then(|s| s.parse().ok()).ok_or_else(bad)?,
            })
        };
        let hex = |i: usize| f.get(i).and_then(|s| u64::from_str_radix(s, 16).ok()).ok_or_else(bad);
        // (absence is the bare tag with no field: every escaped string, "?"
        // included, can be a real file name)
        let opt_path = |i: usize| -> Result<Option<Vec<u8>>, String> {
            match f.len() {
                n if n == i => Ok(None),
                n if n == i + 1 => bytes(i).map(Some),
                _ => Err(bad()),
            }
        };
        let want = |n: usize| if f.len() == n { Ok(()) } else { Err(bad()) };
        let e = match f[0] {
            "env" => {
                want(3)?;
                Entry::Env { name: bytes(1)?, value: Some(bytes(2)?) }
            }
            "env-unset" => {
                want(2)?;
                Entry::Env { name: bytes(1)?, value: None }
            }
            "env-all" => {
                want(3)?;
                Entry::EnvAll { count: num(1)? as usize, digest: hex(2)? }
            }
            "file" | "lfile" => {
                want(7)?;
                Entry::File { path: bytes(1)?, follow: f[0] == "file", probe: Ok(stat(2)?) }
            }
            "file-absent" | "lfile-absent" => {
                want(3)?;
                Entry::File { path: bytes(1)?, follow: f[0] == "file-absent", probe: Err(errno(2)?) }
            }
            "owner" | "info" => {
                let atime = f[0] == "info";
                want(if atime { 11 } else { 10 })?;
                let n128 = |i: usize| f.get(i).and_then(|s| s.parse::<i128>().ok()).ok_or_else(bad);
                let n32 = |i: usize| f.get(i).and_then(|s| s.parse::<u32>().ok()).ok_or_else(bad);
                let o = Owner {
                    stat: stat(2)?,
                    ctime_ns: n128(7)?,
                    uid: n32(8)?,
                    gid: n32(9)?,
                    atime_ns: if atime { Some(n128(10)?) } else { None },
                };
                Entry::Owner { path: bytes(1)?, atime, probe: Ok(o) }
            }
            "owner-absent" | "info-absent" => {
                want(3)?;
                Entry::Owner { path: bytes(1)?, atime: f[0] == "info-absent", probe: Err(errno(2)?) }
            }
            "test" => {
                want(4)?;
                Entry::Test {
                    test: Test::from_name(f[1]).ok_or_else(bad)?,
                    path: bytes(2)?,
                    yes: match f[3] {
                        "0" => false,
                        "1" => true,
                        _ => return Err(bad()),
                    },
                }
            }
            "lib" => {
                want(7)?;
                Entry::Lib { path: bytes(1)?, probe: Ok(stat(2)?) }
            }
            "lib-absent" => {
                want(3)?;
                Entry::Lib { path: bytes(1)?, probe: Err(errno(2)?) }
            }
            "dir" => {
                want(4)?;
                Entry::Dir { path: bytes(1)?, listing: Ok((num(2)? as usize, hex(3)?)) }
            }
            "dir-absent" => {
                want(3)?;
                Entry::Dir { path: bytes(1)?, listing: Err(errno(2)?) }
            }
            "glob" => {
                want(5)?;
                Entry::Glob { pattern: bytes(1)?, flags: errno(2)?, matches: Ok((num(3)? as usize, hex(4)?)) }
            }
            "glob-error" => {
                want(4)?;
                Entry::Glob { pattern: bytes(1)?, flags: errno(2)?, matches: Err(errno(3)?) }
            }
            "cwd" => Entry::Cwd { path: opt_path(1)? },
            "exe" => Entry::Exe { path: opt_path(1)? },
            "realpath" => {
                want(3)?;
                Entry::Realpath { path: bytes(1)?, result: Ok(bytes(2)?) }
            }
            "realpath-absent" => {
                want(3)?;
                Entry::Realpath { path: bytes(1)?, result: Err(errno(2)?) }
            }
            "readlink" => {
                want(3)?;
                Entry::Readlink { path: bytes(1)?, result: Ok(bytes(2)?) }
            }
            "readlink-absent" => {
                want(3)?;
                Entry::Readlink { path: bytes(1)?, result: Err(errno(2)?) }
            }
            "tty" => {
                want(3)?;
                Entry::Tty { fd: num(1)? as i32, is: num(2)? != 0 }
            }
            "fact" => {
                want(3)?;
                Entry::Fact { key: text(1)?, value: bytes(2)? }
            }
            "locale" => {
                want(4)?;
                Entry::Locale { mask: num(1)? as i32, name: bytes(2)?, result: Some(bytes(3)?) }
            }
            "locale-absent" => {
                want(3)?;
                Entry::Locale { mask: num(1)? as i32, name: bytes(2)?, result: None }
            }
            "given" => {
                want(3)?;
                Entry::Given { key: text(1)?, value: Some(bytes(2)?) }
            }
            "given-unset" => {
                want(2)?;
                Entry::Given { key: text(1)?, value: None }
            }
            "dlopen" => {
                want(3)?;
                Entry::Dlopen { name: bytes(1)?, found: Some(bytes(2)?) }
            }
            "dlopen-absent" => {
                want(2)?;
                Entry::Dlopen { name: bytes(1)?, found: None }
            }
            "cmd" => {
                want(6)?;
                Entry::Command {
                    cmd: bytes(1)?,
                    intern: match f[2] {
                        "0" => false,
                        "1" => true,
                        _ => return Err(bad()),
                    },
                    status: errno(3)?,
                    output: (num(4)? as usize, hex(5)?),
                }
            }
            "volatile" => {
                want(5)?;
                Entry::Volatile {
                    kind: Kind::from_name(f[1]).ok_or_else(bad)?,
                    what: text(2)?,
                    site: text(3)?,
                    disposition: Disposition::decode(f[4]).ok_or_else(bad)?,
                }
            }
            _ => return Err(bad()),
        };
        Ok(e)
    }
}

/// Fast non-cryptographic hasher for internal start-inputs tables (keys are
/// local file paths / env names from this process, not attacker-controlled
/// hash-flooding inputs).
#[derive(Clone, Default)]
pub(crate) struct BuildFx;

pub(crate) struct FxHasher(u64);

impl std::hash::BuildHasher for BuildFx {
    type Hasher = FxHasher;
    #[inline]
    fn build_hasher(&self) -> FxHasher {
        FxHasher(0)
    }
}

impl std::hash::Hasher for FxHasher {
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.0;
        while bytes.len() >= 8 {
            let w = u64::from_ne_bytes(bytes[..8].try_into().unwrap());
            h = (h.rotate_left(5) ^ w).wrapping_mul(K);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let w = u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as u64;
            h = (h.rotate_left(5) ^ w).wrapping_mul(K);
            bytes = &bytes[4..];
        }
        for &b in bytes {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
        self.0 = h;
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = (self.0.rotate_left(5) ^ (i as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

/// What a start depended on: its inputs, each once, in the order it first
/// read them.
#[derive(Clone, Debug, Default)]
pub struct Record {
    entries: Vec<Entry>,
    /// Key hash -> first matching entry index (plus `collisions` for any
    /// 64-bit hash collision). Avoids cloning `Vec<u8>`/`String` keys.
    index: HashMap<u64, usize, BuildFx>,
    collisions: Vec<(u64, usize)>,
}

impl PartialEq for Record {
    fn eq(&self, other: &Record) -> bool {
        self.entries == other.entries
    }
}

impl Eq for Record {}

impl Record {
    pub fn new() -> Record {
        Record::default()
    }

    pub(crate) fn with_capacity(cap: usize) -> Record {
        Record {
            entries: Vec::with_capacity(cap),
            index: HashMap::with_capacity_and_hasher(cap, BuildFx),
            collisions: Vec::new(),
        }
    }

    /// The entries, in the order they were first read.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Hash an `Entry::Env` key name with `FxHasher` (shared by both
    /// `Entry::key_hash`'s `Env` arm and `Recorder`'s flat env arena dedup so
    /// arena-level and record-level deduplication stay byte-for-byte identical).
    #[inline]
    pub(crate) fn hash_env_name(name: &[u8]) -> u64 {
        use std::hash::Hasher;
        let mut h = FxHasher(0);
        h.write_u64(1);
        h.write(name);
        h.finish()
    }

    /// Zero-allocation lookup for an `Entry::File` key.
    #[inline]
    pub(crate) fn has_file(&self, path: &[u8], follow: bool) -> bool {
        use std::hash::Hasher;
        let mut h = FxHasher(0);
        h.write_u64(3);
        h.write_u64(u64::from(follow));
        h.write(path);
        let hash = h.finish();
        if let Some(&idx) = self.index.get(&hash) {
            if matches!(&self.entries[idx], Entry::File { path: p, follow: f, .. } if *f == follow && p.as_slice() == path)
            {
                return true;
            }
            for &(ch, ci) in &self.collisions {
                if ch == hash
                    && matches!(&self.entries[ci], Entry::File { path: p, follow: f, .. } if *f == follow && p.as_slice() == path)
                {
                    return true;
                }
            }
        }
        false
    }

    fn contains_hash(&self, hash: u64, e: &Entry) -> bool {
        if let Some(&idx) = self.index.get(&hash) {
            if self.entries[idx].same_key(e) {
                return true;
            }
            for &(ch, ci) in &self.collisions {
                if ch == hash && self.entries[ci].same_key(e) {
                    return true;
                }
            }
        }
        false
    }

    /// Whether an input with `e`'s key is recorded.
    pub fn has(&self, e: &Entry) -> bool {
        self.contains_hash(e.key_hash(), e)
    }

    /// `e`, unless the same input is recorded already (the first
    /// observation is the start's input; a later one may be the start's
    /// own doing). Whether it was added.
    pub fn add(&mut self, e: Entry) -> bool {
        let hash = e.key_hash();
        if self.contains_hash(hash, &e) {
            return false;
        }
        let idx = self.entries.len();
        self.entries.push(e);
        if let std::collections::hash_map::Entry::Vacant(slot) = self.index.entry(hash) {
            slot.insert(idx);
        } else {
            self.collisions.push((hash, idx));
        }
        true
    }

    /// The inputs that cannot be compared.
    pub fn volatile(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| !e.comparable())
    }

    /// Whether some input keeps the start from being snapshotted.
    pub fn blocked(&self) -> bool {
        self.entries.iter().any(Entry::blocks)
    }

    /// Every comparable entry recomputed now ([`Entry::recompute`]) and
    /// compared with the recorded one.
    pub fn compare(&self, now: &Now) -> Comparison {
        let mut differ = Vec::new();
        for e in &self.entries {
            if !e.comparable() {
                continue;
            }
            let n = e.recompute(now);
            if n != *e {
                differ.push((e.clone(), n));
            }
        }
        Comparison {
            entries: self.entries.len(),
            differ,
            blocking: self.entries.iter().filter(|e| e.blocks()).cloned().collect(),
        }
    }

    /// The record's section of the file: `boundary NAME`, the entries,
    /// `end NAME COUNT`, each line ending in a newline.
    pub fn section_text(&self, boundary: &str) -> String {
        let mut s = format!("boundary {boundary}\n");
        for e in &self.entries {
            s.push_str(&e.to_line());
            s.push('\n');
        }
        s.push_str(&format!("end {boundary} {}\n", self.entries.len()));
        s
    }

    /// A 64-bit FNV-1a digest of the record's text (stage 2's key will be a
    /// keyed hash of the same text).
    pub fn digest(&self) -> u64 {
        fnv(self.section_text("").as_bytes(), FNV_OFFSET)
    }
}

/// The text of a whole file: the first line and every section.
pub fn to_text(sections: &[(String, Record)]) -> String {
    let mut s = format!("{MAGIC} {FORMAT_VERSION}\n");
    for (b, r) in sections {
        s.push_str(&r.section_text(b));
    }
    s
}

/// The sections of a file's text, in order.
pub fn parse(text: &str) -> Result<Vec<(String, Record)>, String> {
    let mut lines = text.lines();
    let head = lines.next().unwrap_or("");
    if head != format!("{MAGIC} {FORMAT_VERSION}") {
        return Err(format!("robigo: not a start-inputs file of version {FORMAT_VERSION}: '{head}'"));
    }
    let mut out = Vec::new();
    let mut cur: Option<(String, Record)> = None;
    for line in lines {
        if let Some(b) = line.strip_prefix("boundary ") {
            if cur.is_some() {
                return Err(format!("robigo: start-inputs section not ended before '{line}'"));
            }
            cur = Some((b.to_string(), Record::new()));
        } else if let Some(rest) = line.strip_prefix("end ") {
            let (b, r) = cur.take().ok_or_else(|| format!("robigo: '{line}' ends no section"))?;
            if rest != format!("{b} {}", r.len()) {
                return Err(format!(
                    "robigo: start-inputs section '{b}' has {} entries, its end says '{rest}'",
                    r.len()
                ));
            }
            out.push((b, r));
        } else {
            let r = &mut cur.as_mut().ok_or_else(|| format!("robigo: start-inputs entry outside a section: {line}"))?.1;
            let e = Entry::from_line(line)?;
            if !r.add(e) {
                return Err(format!("robigo: start-inputs entry recorded twice: {line}"));
            }
        }
    }
    if let Some((b, _)) = cur {
        return Err(format!("robigo: start-inputs section '{b}' not ended (the file is cut short)"));
    }
    Ok(out)
}

/// What [`Record::compare`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparison {
    /// The number of entries compared or named.
    pub entries: usize,
    /// Each comparable entry that differs now: the recorded one, then now's.
    pub differ: Vec<(Entry, Entry)>,
    /// The entries that keep the start from being snapshotted.
    pub blocking: Vec<Entry>,
}

impl Comparison {
    /// Whether a snapshot of the recorded start may stand for this one:
    /// every input the same, none that cannot be compared.
    pub fn same(&self) -> bool {
        self.differ.is_empty() && self.blocking.is_empty()
    }

    /// One line per finding, as the front end reports them: `- OLD` and
    /// `+ NEW` for a difference, `! ENTRY` for an input that blocks.
    pub fn report(&self) -> Vec<String> {
        let mut v = Vec::new();
        for (old, new) in &self.differ {
            v.push(format!("- {}", old.to_line()));
            v.push(format!("+ {}", new.to_line()));
        }
        for b in &self.blocking {
            v.push(format!("! {}", b.to_line()));
        }
        v
    }
}

/// Compare two `Stat` values for a file under a trusted read-only tree root
/// (`<R_HOME>`, `<R_HOME>-cache`, or executable path). Unpacking a release
/// tarball changes inodes, truncates sub-second mtime, and may clear mode bits
/// via umask, but never adds setuid/setgid or group/world write bits.
fn tree_stat_matches(old: Stat, cur: Stat) -> bool {
    cur.kind == old.kind
        && cur.size == old.size
        && (cur.mode & !old.mode) & 0o6022 == 0
        && cur.mtime_ns.div_euclid(1_000_000_000) == old.mtime_ns.div_euclid(1_000_000_000)
}

/// What a recomputation reads besides the system: the environment as the
/// process received it (a start writes its own variables before it reads
/// most of them, the Renviron files' among them, and those are no
/// input), and the front end's settled values.
#[derive(Clone, Debug, Default)]
pub struct Now {
    env: Vec<(Vec<u8>, Vec<u8>)>,
    given: Vec<(String, Vec<u8>)>,
    /// Whether `Entry::Command` and `Entry::Dlopen` entries from the record
    /// may be re-executed during comparison. Defaults to `false` so comparing
    /// an untrusted record file cannot execute arbitrary commands or load
    /// arbitrary shared objects.
    allow_exec: bool,
    /// Optional prefix paths (`<R_HOME>`, `<R_HOME>-cache`, executable path)
    /// for tree-built start images (`<R_HOME>-cache/start/`).
    ///
    /// Threat model: tree caches live in read-only, trusted-owner directories
    /// (owned by the invoking user, root, or the `<R_HOME>` tree owner, with no
    /// group/world write bits on any path component or the `.rsi` file). Within
    /// those trusted tree roots, unpacking a release tarball (`tar -xzf`) assigns
    /// fresh inodes, truncates sub-second mtimes to whole seconds, and may clear
    /// mode bits via umask. [`tree_stat_matches`] therefore compares
    /// `(kind, size, mtime_secs)` and rejects any added setuid/setgid or
    /// group/world write bits (`(cur.mode & !old.mode) & 0o6022 == 0`); same-size,
    /// same-second content spoofing inside a trusted read-only tree is outside
    /// this threat model because an attacker who can write into `<R_HOME>` can
    /// already modify R's base code directly.
    tree_roots: Vec<Vec<u8>>,
}

impl Now {
    /// `env` the process's environment as it was received, `given` the
    /// front end's settled values. Re-executing recorded `cmd` and `dlopen`
    /// entries is off by default; call [`Now::with_allow_exec`] to opt in.
    pub fn new(mut env: Vec<(Vec<u8>, Vec<u8>)>, given: Vec<(String, Vec<u8>)>) -> Now {
        env.sort();
        Now { env, given, allow_exec: false, tree_roots: Vec::new() }
    }

    /// Opt in (or out) of re-running recorded `Entry::Command` and
    /// `Entry::Dlopen` entries during [`Record::compare`]. Only enable this
    /// for trusted or authenticated records.
    pub fn with_allow_exec(mut self, allow: bool) -> Now {
        self.allow_exec = allow;
        self
    }

    /// Supply the installed tree roots (`<R_HOME>`, `<R_HOME>-cache`, binary
    /// path) when validating a read-only tree-built start image whose files may
    /// have been freshly unpacked from a tarball at the matching path.
    pub fn with_tree_roots(mut self, roots: Vec<Vec<u8>>) -> Now {
        self.tree_roots = roots
            .into_iter()
            .map(|mut r| {
                while r.len() > 1 && r.ends_with(b"/") {
                    r.pop();
                }
                r
            })
            .collect();
        self
    }

    fn is_under_tree_root(&self, path: &[u8]) -> bool {
        self.tree_roots.iter().any(|root| {
            let root = root.strip_suffix(b"/").unwrap_or(root.as_slice());
            !root.is_empty() && (path == root || (path.starts_with(root) && path.get(root.len()) == Some(&b'/')))
        })
    }

    fn env(&self, name: &[u8]) -> Option<&[u8]> {
        self.env.binary_search_by(|(n, _)| n.as_slice().cmp(name)).ok().map(|i| self.env[i].1.as_slice())
    }

    fn given(&self, key: &str) -> Option<&[u8]> {
        self.given.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_slice())
    }

    /// The name `setlocale(category, "")` takes from the environment:
    /// `LC_ALL`, else the category's variable, else `LANG`, the first that
    /// is set and not empty; else "C".
    // (glibc: locale/findlocale.c:_nl_find_locale)
    fn env_locale_name(&self, category: &str) -> Vec<u8> {
        [b"LC_ALL".as_slice(), category.as_bytes(), b"LANG"]
            .iter()
            .find_map(|n| self.env(n).filter(|v| !v.is_empty()))
            .map_or_else(|| b"C".to_vec(), <[u8]>::to_vec)
    }
}

/// The recorder's and start-image harness's own variables, which control
/// instrumentation/caching, never what a start computes.
pub const INSTRUMENT_VARS: [&str; 6] = [
    "ROBIGO_START_INPUTS",
    "ROBIGO_START_INPUTS_COMPARE",
    "ROBIGO_START_INPUTS_COMPARE_EXEC",
    "ROBIGO_START_IMAGE",
    "ROBIGO_START_IMAGE_DEBUG",
    "ROBIGO_START_IMAGE_WRITE_TREE",
];

/// `(count, digest)` of an environment, sorted, `NAME=VALUE\0` each, the
/// recorder's own variables left out.
pub(crate) fn env_digest<'a>(pairs: impl Iterator<Item = (&'a [u8], &'a [u8])>) -> (usize, u64) {
    let mut v: Vec<(&[u8], &[u8])> =
        pairs.filter(|(n, _)| !INSTRUMENT_VARS.iter().any(|i| i.as_bytes() == *n)).collect();
    v.sort();
    let mut h = FNV_OFFSET;
    for (n, val) in &v {
        h = fnv(n, h);
        h = fnv(b"=", h);
        h = fnv(val, h);
        h = fnv(b"\0", h);
    }
    (v.len(), h)
}

/// `(count, digest)` of a directory's names, sorted, `NAME\0` each.
pub(crate) fn names_digest(mut names: Vec<Vec<u8>>) -> (usize, u64) {
    names.sort();
    let mut h = FNV_OFFSET;
    for n in &names {
        h = fnv(n, h);
        h = fnv(b"\0", h);
    }
    (names.len(), h)
}

/// `(length, digest)` of bytes (a command's output).
pub(crate) fn bytes_digest(b: &[u8]) -> (usize, u64) {
    (b.len(), fnv(b, FNV_OFFSET))
}

pub(crate) const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

pub(crate) fn fnv(bytes: &[u8], mut h: u64) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// A field's escape: `%HH` for a byte below `!`, above `~`, `%` and `"`;
/// `""` for no bytes.
pub fn esc(b: &[u8]) -> String {
    if b.is_empty() {
        return "\"\"".to_string();
    }
    let mut s = String::with_capacity(b.len());
    for &c in b {
        if c <= b' ' || c > b'~' || c == b'%' || c == b'"' {
            s.push_str(&format!("%{c:02X}"));
        } else {
            s.push(c as char);
        }
    }
    s
}

/// [`esc`]'s inverse; `None` for a field it cannot have written.
pub fn unesc(s: &str) -> Option<Vec<u8>> {
    if s == "\"\"" {
        return Some(Vec::new());
    }
    if s.is_empty() {
        return None;
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(h, 16).ok()?);
                i += 3;
            }
            c if c <= b' ' || c > b'~' || c == b'"' => return None,
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::sys::OsStrExt;

    fn stat(size: u64) -> Stat {
        Stat { kind: FileKind::File, mode: 0o644, size, mtime_ns: 1_700_000_000_123_456_789, ino: 42 }
    }

    fn every_kind() -> Vec<Entry> {
        vec![
            Entry::Env { name: b"LANG".to_vec(), value: Some(b"C.UTF-8".to_vec()) },
            Entry::Env { name: b"R_PROFILE".to_vec(), value: None },
            Entry::Env { name: b"ODD".to_vec(), value: Some(b"a b\t%\"\n\xff".to_vec()) },
            Entry::Env { name: b"EMPTY".to_vec(), value: Some(Vec::new()) },
            Entry::EnvAll { count: 3, digest: 0xdead_beef },
            Entry::File { path: b"/r/library/base/R/base".to_vec(), follow: true, probe: Ok(stat(10)) },
            Entry::File { path: b".Rprofile".to_vec(), follow: true, probe: Err(libc::ENOENT) },
            Entry::File { path: b"/x/link".to_vec(), follow: false, probe: Ok(stat(3)) },
            Entry::File { path: b"/x/nolink".to_vec(), follow: false, probe: Err(libc::EACCES) },
            Entry::Owner {
                path: b"/x/acc".to_vec(),
                atime: false,
                probe: Ok(Owner {
                    stat: stat(4),
                    ctime_ns: 1_700_000_001_000_000_001,
                    uid: 1000,
                    gid: 100,
                    atime_ns: None,
                }),
            },
            Entry::Owner {
                path: b"rel/info".to_vec(),
                atime: true,
                probe: Ok(Owner {
                    stat: stat(5),
                    ctime_ns: -1,
                    uid: 0,
                    gid: 0,
                    atime_ns: Some(1_700_000_002_000_000_002),
                }),
            },
            Entry::Owner { path: b"/x/noacc".to_vec(), atime: false, probe: Err(libc::ENOENT) },
            Entry::Owner { path: b"/x/noinfo".to_vec(), atime: true, probe: Err(libc::EACCES) },
            Entry::Test { test: Test::Access(2), path: b"/x/acc".to_vec(), yes: false },
            Entry::Test { test: Test::Access(0), path: b"rel acc".to_vec(), yes: true },
            Entry::Test { test: Test::WriteableDir, path: b"/tmp".to_vec(), yes: true },
            Entry::Test { test: Test::Exists, path: b"/x".to_vec(), yes: false },
            Entry::Test { test: Test::IsFile, path: b"/x/f".to_vec(), yes: true },
            Entry::Test { test: Test::IsDir, path: b"/x/d".to_vec(), yes: false },
            Entry::Lib { path: b"/lib/libc.so.6".to_vec(), probe: Ok(stat(2_000_000)) },
            Entry::Lib { path: b"/gone.so".to_vec(), probe: Err(libc::ENOENT) },
            Entry::Dir { path: b"/r/library".to_vec(), listing: Ok((14, 0x1234)) },
            Entry::Dir { path: b"/nodir".to_vec(), listing: Err(libc::ENOENT) },
            Entry::Glob { pattern: b"~/R/lib*".to_vec(), flags: 2, matches: Ok((2, 0xfeed)) },
            Entry::Glob { pattern: b"/x/[".to_vec(), flags: 0, matches: Err(1) },
            Entry::Cwd { path: Some(b"/home/u/work dir".to_vec()) },
            Entry::Cwd { path: Some(b"?".to_vec()) },
            Entry::Cwd { path: None },
            Entry::Exe { path: Some(b"?".to_vec()) },
            Entry::Exe { path: None },
            Entry::Realpath { path: b"~/x".to_vec(), result: Ok(b"/home/u/x".to_vec()) },
            Entry::Realpath { path: b"/no".to_vec(), result: Err(libc::ENOENT) },
            Entry::Readlink { path: b"/l".to_vec(), result: Ok(b"t".to_vec()) },
            Entry::Readlink { path: b"/m".to_vec(), result: Err(libc::EINVAL) },
            Entry::Tty { fd: 0, is: false },
            Entry::Fact { key: "uid".to_string(), value: b"1000".to_vec() },
            Entry::Locale { mask: 1, name: Vec::new(), result: Some(b"C.UTF-8".to_vec()) },
            Entry::Locale { mask: 8, name: b"xx_YY".to_vec(), result: None },
            Entry::Given { key: "opt.vanilla".to_string(), value: Some(b"1".to_vec()) },
            Entry::Given { key: "opt.empty".to_string(), value: Some(Vec::new()) },
            Entry::Given { key: "opt.missing".to_string(), value: None },
            Entry::Dlopen { name: b"libicuuc.so.74".to_vec(), found: Some(b"/usr/lib/libicuuc.so.74".to_vec()) },
            Entry::Dlopen { name: b"liblzma.so.5".to_vec(), found: None },
            Entry::Command { cmd: b"uname -a".to_vec(), intern: true, status: 0, output: (1, 0xabc) },
            Entry::Command {
                cmd: b"/usr/bin/which 'uname' 2>/dev/null".to_vec(),
                intern: false,
                status: 1,
                output: (0, 0),
            },
            Entry::Volatile {
                kind: Kind::Clock,
                what: "Sys.time()".to_string(),
                site: "crates/x.rs:1".to_string(),
                disposition: Disposition::Blocks,
            },
            Entry::Volatile {
                kind: Kind::TempDir,
                what: "the session's temporary directory".to_string(),
                site: "a b".to_string(),
                disposition: Disposition::Rebuilt("made by the front end on every start".to_string()),
            },
            Entry::Volatile {
                kind: Kind::Pid,
                what: "fork check".to_string(),
                site: "s".to_string(),
                disposition: Disposition::Process("compared with the process's own".to_string()),
            },
        ]
    }

    #[test]
    fn every_entry_round_trips_through_its_line() {
        for e in every_kind() {
            let line = e.to_line();
            assert!(!line.contains('\n') && !line.contains('\t'), "{line}");
            assert_eq!(Entry::from_line(&line).unwrap(), e, "{line}");
        }
    }

    #[test]
    fn escapes_round_trip_and_split_on_spaces() {
        for b in [&b""[..], b"plain", b"a b", b"%41", b"\"\"", b"\x00\x7f\x80\xff ~!"] {
            let s = esc(b);
            assert!(!s.contains(' '), "{s}");
            assert_eq!(unesc(&s).unwrap(), b, "{s}");
        }
        assert_eq!(unesc("a b"), None);
        assert_eq!(unesc("%4"), None);
        assert_eq!(unesc(""), None);
    }

    #[test]
    fn a_file_round_trips_with_its_sections() {
        let mut a = Record::new();
        let mut sections = Vec::new();
        for (i, e) in every_kind().into_iter().enumerate() {
            a.add(e);
            if i == 10 {
                sections.push(("methods".to_string(), a.clone()));
            }
        }
        sections.push(("start".to_string(), a.clone()));
        let text = to_text(&sections);
        assert_eq!(parse(&text).unwrap(), sections);
        // a file cut short, a wrong version, a count that does not match
        assert!(parse(&text[..text.len() - 5]).is_err());
        assert!(parse(&text.replacen(" 1\n", " 2\n", 1)).is_err());
        assert!(parse(&text.replace("end methods 11", "end methods 12")).is_err());
    }

    #[test]
    fn the_first_observation_is_the_input() {
        let mut r = Record::new();
        assert!(r.add(Entry::Env { name: b"X".to_vec(), value: None }));
        assert!(!r.add(Entry::Env { name: b"X".to_vec(), value: Some(b"set later".to_vec()) }));
        // stat and lstat of one path are two inputs
        assert!(r.add(Entry::File { path: b"/p".to_vec(), follow: true, probe: Err(2) }));
        assert!(r.add(Entry::File { path: b"/p".to_vec(), follow: false, probe: Err(2) }));
        assert_eq!(r.len(), 3);
        assert_eq!(r.entries()[0], Entry::Env { name: b"X".to_vec(), value: None });
    }

    #[test]
    #[cfg(unix)]
    fn compare_finds_what_changed_and_what_blocks() {
        let dir = std::env::temp_dir().join(format!("robigo-inputs-cmp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("profile");
        std::fs::write(&f, b"x <- 1\n").unwrap();
        let absent = dir.join(".Rprofile");
        let fb = f.as_os_str().as_bytes().to_vec();
        let ab = absent.as_os_str().as_bytes().to_vec();
        let db = dir.as_os_str().as_bytes().to_vec();
        let mut r = Record::new();
        r.add(Entry::Env { name: b"LANG".to_vec(), value: Some(b"C.UTF-8".to_vec()) });
        r.add(Entry::Env { name: b"R_PROFILE".to_vec(), value: None });
        r.add(Entry::File { path: fb.clone(), follow: true, probe: crate::sys::probe(&fb, true) });
        r.add(Entry::File { path: ab.clone(), follow: true, probe: crate::sys::probe(&ab, true) });
        r.add(Entry::Dir { path: db.clone(), listing: crate::sys::listing(&db) });
        r.add(Entry::Given { key: "opt.vanilla".to_string(), value: Some(b"1".to_vec()) });
        let env = vec![(b"LANG".to_vec(), b"C.UTF-8".to_vec())];
        let given = vec![("opt.vanilla".to_string(), b"1".to_vec())];
        let now = Now::new(env.clone(), given.clone());
        let c = r.compare(&now);
        assert!(c.same(), "{:?}", c.report());
        // each change is found, and only it
        let one = |now: &Now| {
            let c = r.compare(now);
            assert_eq!(c.differ.len(), 1, "{:?}", c.report());
            c.differ[0].0.clone()
        };
        let lang = one(&Now::new(vec![(b"LANG".to_vec(), b"en_US.UTF-8".to_vec())], given.clone()));
        assert!(matches!(lang, Entry::Env { ref name, .. } if name == b"LANG"));
        let mut set = env.clone();
        set.push((b"R_PROFILE".to_vec(), b"/p".to_vec()));
        assert!(matches!(one(&Now::new(set, given.clone())), Entry::Env { ref name, .. } if name == b"R_PROFILE"));
        assert!(matches!(
            one(&Now::new(env.clone(), vec![("opt.vanilla".to_string(), b"0".to_vec())])),
            Entry::Given { .. }
        ));
        // a file rewritten (its size), then a file made where none was (and
        // so its directory's listing)
        std::fs::write(&f, b"x <- 22\n").unwrap();
        assert!(matches!(one(&now), Entry::File { ref path, .. } if *path == fb));
        std::fs::write(&absent, b"").unwrap();
        let c = r.compare(&now);
        assert!(c.differ.iter().any(|(e, _)| e.path() == Some(&ab[..])), "{:?}", c.report());
        assert!(c.differ.iter().any(|(e, _)| e.path() == Some(&db[..])), "{:?}", c.report());
        // an input that cannot be compared keeps the start from a snapshot,
        // one rebuilt at load does not
        std::fs::remove_file(&absent).unwrap();
        // (the profile rewritten: recorded again as it is now)
        let mut r2 = Record::new();
        for e in r.entries.into_iter().filter(|e| e.path() != Some(&fb[..])) {
            r2.add(e);
        }
        let mut r = r2;
        r.add(Entry::File { path: fb.clone(), follow: true, probe: crate::sys::probe(&fb, true) });
        r.add(Entry::Volatile {
            kind: Kind::TempDir,
            what: "tempdir".to_string(),
            site: "s".to_string(),
            disposition: Disposition::Rebuilt("n".to_string()),
        });
        assert!(r.compare(&now).same());
        assert!(!r.blocked());
        r.add(Entry::Volatile {
            kind: Kind::Clock,
            what: "Sys.time()".to_string(),
            site: "s".to_string(),
            disposition: Disposition::Blocks,
        });
        assert!(r.blocked());
        let c = r.compare(&now);
        assert!(c.differ.is_empty() && c.blocking.len() == 1 && !c.same());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `test` entry is compared by the answer the caller saw: a change
    /// that answer does not see (a file rewritten, a file made in a
    /// directory) is no difference; a change of the answer (write
    /// permission taken away, the file gone) is.
    #[test]
    #[cfg(unix)]
    fn a_test_is_compared_by_its_answer() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("robigo-inputs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("f");
        std::fs::write(&f, b"1\n").unwrap();
        let (fb, db) = (f.as_os_str().as_bytes().to_vec(), dir.as_os_str().as_bytes().to_vec());
        let mut r = Record::new();
        for (t, p) in [
            (Test::Access(libc::W_OK), &fb),
            (Test::Access(libc::R_OK | libc::W_OK), &fb),
            (Test::Exists, &fb),
            (Test::IsFile, &fb),
            (Test::IsDir, &fb),
            (Test::WriteableDir, &db),
            (Test::IsDir, &db),
        ] {
            r.add(Entry::Test { test: t, path: p.clone(), yes: crate::sys::test(t, p) });
        }
        let now = Now::default();
        assert!(r.compare(&now).same());
        // the file rewritten, a file made in the directory: the answers stand
        std::fs::write(&f, b"22222\n").unwrap();
        std::fs::write(dir.join("g"), b"").unwrap();
        let c = r.compare(&now);
        assert!(c.same(), "{:?}", c.report());
        // write permission taken away (root's access ignores the mode bits)
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o444)).unwrap();
        if crate::sys::euid() != 0 {
            let c = r.compare(&now);
            assert_eq!(c.differ.len(), 2, "{:?}", c.report());
            assert!(c.differ.iter().all(|(e, _)| matches!(e, Entry::Test { test: Test::Access(_), .. })));
        }
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(r.compare(&now).same());
        // the file gone: every question about it but `is-dir`
        std::fs::remove_file(&f).unwrap();
        assert_eq!(r.compare(&now).differ.len(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_whole_environment_is_one_input() {
        let mut r = Record::new();
        let env = vec![(b"A".to_vec(), b"1".to_vec()), (b"B".to_vec(), b"2".to_vec())];
        let (count, digest) = env_digest(env.iter().map(|(n, v)| (n.as_slice(), v.as_slice())));
        r.add(Entry::EnvAll { count, digest });
        assert!(r.compare(&Now::new(env.iter().rev().cloned().collect(), vec![])).same());
        let mut more = env.clone();
        more.push((b"C".to_vec(), b"".to_vec()));
        assert!(!r.compare(&Now::new(more, vec![])).same());
    }

    #[test]
    fn missing_given_key_differs_from_empty_value() {
        let mut r = Record::new();
        r.add(Entry::Given { key: "opt.empty".to_string(), value: Some(Vec::new()) });
        // present and empty -> same
        let present = Now::new(vec![], vec![("opt.empty".to_string(), Vec::new())]);
        assert!(r.compare(&present).same());
        // missing completely -> differs (given-unset)
        let missing = Now::new(vec![], vec![]);
        let c = r.compare(&missing);
        assert_eq!(c.differ.len(), 1);
        assert_eq!(c.differ[0].1, Entry::Given { key: "opt.empty".to_string(), value: None });
    }

    #[test]
    fn cwd_keyed_by_value_keeps_post_chdir_anchor() {
        let mut r = Record::new();
        assert!(r.add(Entry::Cwd { path: Some(b"/dir1".to_vec()) }));
        assert!(r.add(Entry::Cwd { path: Some(b"/dir2".to_vec()) }));
        assert!(!r.add(Entry::Cwd { path: Some(b"/dir1".to_vec()) }));
        assert_eq!(r.len(), 2);
        let text = to_text(&[("start".to_string(), r.clone())]);
        let parsed = parse(&text).unwrap();
        assert_eq!(parsed[0].1, r);
    }

    #[test]
    #[cfg(unix)]
    fn untrusted_command_and_dlopen_do_not_execute_without_opt_in() {
        let dir = std::env::temp_dir().join(format!("robigo-inputs-noexec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sentinel = dir.join("pwned");
        let cmd = format!("touch {}", sentinel.display()).into_bytes();
        let mut r = Record::new();
        r.add(Entry::Command { cmd: cmd.clone(), intern: false, status: 0, output: (0, 0) });
        r.add(Entry::Dlopen { name: b"libc.so.6".to_vec(), found: None });
        // default Now: allow_exec is false, so neither executes and both differ
        let now = Now::new(vec![], vec![]);
        let c = r.compare(&now);
        assert!(!c.same());
        assert_eq!(c.differ.len(), 2);
        assert!(!sentinel.exists(), "recorded command must not run without opt-in");
        // with opt-in, a benign command runs and matches
        let mut ok_rec = Record::new();
        ok_rec.add(Entry::Command { cmd: b"true".to_vec(), intern: false, status: 0, output: (0, 0) });
        assert!(!ok_rec.compare(&Now::new(vec![], vec![])).same());
        assert!(ok_rec.compare(&Now::new(vec![], vec![]).with_allow_exec(true)).same());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn signal_killed_intern_command_preserves_nonzero_status() {
        let (status, _) = crate::sys::run_command(b"kill -9 $$", true, &[]);
        assert_ne!(status, 0, "signal-killed intern command must not record status 0");
    }

    #[test]
    fn tree_root_stat_tolerance_normalizes_slash_and_rejects_added_write_or_suid() {
        // Trailing slash normalization in `with_tree_roots` / `is_under_tree_root`.
        let now = Now::new(vec![], vec![]).with_tree_roots(vec![b"/opt/robigo/lib/robigo///".to_vec()]);
        assert!(now.is_under_tree_root(b"/opt/robigo/lib/robigo"));
        assert!(now.is_under_tree_root(b"/opt/robigo/lib/robigo/library/base/R/base.rdb"));
        assert!(!now.is_under_tree_root(b"/opt/robigo/lib/robigo2/foo"));

        let base =
            Stat { kind: FileKind::File, mode: 0o644, size: 1234, mtime_ns: 1_700_000_000_987_654_321, ino: 100 };
        // Fresh inode, truncated sub-second mtime, umask-cleared mode bits -> match.
        let tar_unpacked = Stat { mode: 0o640, mtime_ns: 1_700_000_000_000_000_000, ino: 999, ..base };
        assert!(tree_stat_matches(base, tar_unpacked));

        // Added group/world write or setuid/setgid -> reject.
        assert!(!tree_stat_matches(base, Stat { mode: 0o664, ..tar_unpacked }));
        assert!(!tree_stat_matches(base, Stat { mode: 0o646, ..tar_unpacked }));
        assert!(!tree_stat_matches(base, Stat { mode: 0o4644, ..tar_unpacked }));
        assert!(!tree_stat_matches(base, Stat { mode: 0o2644, ..tar_unpacked }));

        // Different size, kind, or whole-second mtime -> reject.
        assert!(!tree_stat_matches(base, Stat { size: 1235, ..tar_unpacked }));
        assert!(!tree_stat_matches(base, Stat { kind: FileKind::Symlink, ..tar_unpacked }));
        assert!(!tree_stat_matches(base, Stat { mtime_ns: 1_700_000_001_000_000_000, ..tar_unpacked }));
    }
}
