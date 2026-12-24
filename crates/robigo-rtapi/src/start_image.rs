//! Start image capture, cache management, keyed integrity verification,
//! forked writer, `SIGBUS` handler, and `ROBIGO_START_IMAGE=verify`
//! (`docs/namespace-snapshot.md`, Stage 2 of #1221).
//!
//! Boundary 1 (`methods`, after `.OptRequireMethods` for
//! `R_DEFAULT_PACKAGES=NULL`):
//! - Warm hit (`ROBIGO_START_IMAGE=1`): verify the keyed header + tables
//!   checksum and compare the embedded `StartInputs` manifest before `mmap`ing
//!   the heap body, restore `OwnedIsolate`, extensions, `rdynload` DLLs/extptrs,
//!   and `tcache` mappings, install the `SIGBUS` truncation guard, and resume
//!   after boundary 1.
//! - Cold miss (`ROBIGO_START_IMAGE=1`, single-threaded): `fork()` at boundary
//!   1 so the child freezes, collects, writes to a `create_new(true)` (`0600`)
//!   temp file in the user-owned (`0700`) cache directory, atomically renames
//!   it into place, prunes stale `<build-id>` subdirectories, and `_exit(0)`s
//!   while the parent continues immediately.
//! - Verify (`ROBIGO_START_IMAGE=verify`): run the normal start, load the
//!   image into a second isolate at boundary 1, and compare both `Persist`
//!   state field-by-field and the heap graph structurally from the same roots,
//!   failing with the first differing path on any mismatch.

#![allow(unsafe_code)]

use crate::boot::Engine;
use crate::rdynload::{self, DllSnapshot};
use robigo_heap::image::{Loaded, Spec};
use robigo_inputs::record::{Now, Record};
use robigo_rtcore::{Cx, NumericPolicy, OwnedIsolate, Persist, PersistError};
use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

/// Snapshot boundary (`docs/namespace-snapshot.md`, "The boundary and the key").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Boundary {
    /// Boundary 1 (`methods`): after `.OptRequireMethods` (profiles / `.RData`
    /// run after load).
    Methods,
    /// Boundary 2 (`start`): after `R_init_jit_enabled` (the whole start, when
    /// there are no site/user profiles, no `.RData`, and no startup warnings).
    Start,
}

impl Boundary {
    fn name(self) -> &'static str {
        match self {
            Boundary::Methods => "methods",
            Boundary::Start => "start",
        }
    }
}

/// `ROBIGO_START_IMAGE` mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Disabled (`0`, unset, or empty): zero overhead.
    Off,
    /// Load cached start images on hit (user cache, then read-only tree cache);
    /// capture into user cache via forked writer on miss.
    On,
    /// Run a normal start, load the image in a second isolate at the boundary,
    /// and compare `Persist` state + heap graph structurally.
    Verify,
    /// Build-time mode (`ROBIGO_START_IMAGE=1` + `ROBIGO_START_IMAGE_WRITE_TREE=1`):
    /// boot fresh and synchronously write the canonical tree image into
    /// `<R_HOME>-cache/start/<build-id>/<key>.rsi`.
    WriteTree,
}

/// Front-end configuration handed to `boot::begin` when start images are active.
#[derive(Clone, Debug)]
pub struct Config {
    pub mode: Mode,
    pub build_id: String,
    /// Settled front-end inputs for `robigo_inputs::Record::compare`.
    pub given: Vec<(String, Vec<u8>)>,
    /// Initial received process environment captured before Renviron mutations.
    pub received_env: std::sync::Arc<robigo_inputs::ReceivedEnv>,
    /// Cache root (`${XDG_CACHE_HOME:-~/.cache}/robigo/start`) resolved once
    /// from the pre-start environment so lookup and capture always agree even
    /// if Renviron or startup R code mutates `XDG_CACHE_HOME` or `HOME`.
    pub cache_root: Option<PathBuf>,
}

/// Boxed [`Config`] with an out-of-line cold `Drop` so `Option<ConfigBox>`
/// uses niche optimization (a single nullable pointer) and dropping `None` on
/// `ROBIGO_START_IMAGE=0` never calls into `.text.cold`.
#[derive(Clone, Debug)]
pub struct ConfigBox(Box<Config>);

impl ConfigBox {
    #[cold]
    #[inline(never)]
    pub fn new(cfg: Config) -> Self {
        Self(Box::new(cfg))
    }
}

impl std::ops::Deref for ConfigBox {
    type Target = Config;
    #[inline(always)]
    fn deref(&self) -> &Config {
        &self.0
    }
}

impl Drop for ConfigBox {
    #[cold]
    #[inline(never)]
    fn drop(&mut self) {}
}

/// Build a [`ConfigBox`] for `boot::Setup` when `ROBIGO_START_IMAGE` is active.
#[cold]
#[inline(never)]
pub(crate) fn build_config(
    mode: Mode,
    build_id: &str,
    inputs: &robigo_inputs::StartInputs,
    given: Vec<(String, Vec<u8>)>,
) -> Option<ConfigBox> {
    if !robigo_inputs::RECORDS {
        eprintln!("robigo: ROBIGO_START_IMAGE is only enabled on glibc Linux (ignoring)");
        return None;
    }
    let received_env = inputs.received_env_arc()?;
    let cache_root = cache_root_from_received_env(&received_env);
    Some(ConfigBox::new(Config { mode, build_id: build_id.to_string(), given, received_env, cache_root }))
}

/// Extra `Persist` payload stored in the start-image isolate envelope alongside
/// `Isolate` and `Cx::ext` (shares the same relocated `Sexp` root vector).
#[derive(Persist)]
struct ExtraPayload {
    dlls: DllSnapshot,
    tcache: Vec<(Vec<u8>, NumericPolicy)>,
}

/// Whether opt-in start-image miss/capture diagnostics are enabled.
pub(crate) fn debug_enabled() -> bool {
    #[allow(clippy::disallowed_methods)] // inputs: opt-in start-image debug diagnostic
    std::env::var_os("ROBIGO_START_IMAGE_DEBUG").is_some_and(|v| v == "1")
}

/// Parse `ROBIGO_START_IMAGE` (`0`, `1`, `verify`, or unset/empty -> `Off`).
/// When `ROBIGO_START_IMAGE=1` and `ROBIGO_START_IMAGE_WRITE_TREE=1`, selects
/// [`Mode::WriteTree`] (zero extra env lookups on the `Off` path).
/// Marked `#[inline(always)]` so callers on the `ROBIGO_START_IMAGE=0` path do
/// not fault in `start_image`'s cold `.text.cold` pages.
#[inline(always)]
pub fn mode_from_env() -> Result<Mode, String> {
    match robigo_inputs::start_image_env() {
        None => Ok(Mode::Off),
        Some(v) => match v.as_bytes() {
            b"" | b"0" => Ok(Mode::Off),
            b"1" => {
                if robigo_inputs::start_image_write_tree_env() {
                    Ok(Mode::WriteTree)
                } else {
                    Ok(Mode::On)
                }
            }
            b"verify" => Ok(Mode::Verify),
            _ => Err(format!("ROBIGO_START_IMAGE={:?} must be \"0\", \"1\", or \"verify\"", v.to_string_lossy())),
        },
    }
}

/// Refuse `ROBIGO_START_IMAGE=1|verify` under `ROBIGO_GC_MOVE`, matching the
/// freeze-check refusal (`docs/namespace-snapshot.md`).
#[inline(always)]
pub(crate) fn check_mover_refusal(mode: Mode) -> Result<(), String> {
    if mode == Mode::Off {
        return Ok(());
    }
    check_mover_refusal_slow()
}

#[cold]
#[inline(never)]
fn check_mover_refusal_slow() -> Result<(), String> {
    if let Some(v) = robigo_inputs::var_os("ROBIGO_GC_MOVE")
        && !v.is_empty()
        && v != "0"
    {
        return Err("ROBIGO_START_IMAGE does not run under ROBIGO_GC_MOVE (set ROBIGO_START_IMAGE=0)".into());
    }
    Ok(())
}

/// Whether this start configuration is eligible for start images (`rdb` boot,
/// default heap sizes, no torture/fault-injection/recording overrides).
/// Works for ALL `R_DEFAULT_PACKAGES` configurations (`NULL`, `utils,stats`,
/// and the default 6 packages `datasets,utils,grDevices,graphics,stats,methods`).
/// Checks the live post-Renviron environment so overrides set in site/user
/// Renviron are respected as well.
pub(crate) fn is_eligible(has_custom_heap: bool, _received_env: &robigo_inputs::ReceivedEnv) -> bool {
    if !robigo_inputs::RECORDS || has_custom_heap {
        return false;
    }
    #[allow(clippy::disallowed_methods)] // inputs: start-image eligibility check; manifest verifies real start inputs
    let live = |name: &str| std::env::var_os(name);
    // Only rdb boot (default or "rdb").
    if let Some(b) = live("ROBIGO_RT_BOOT")
        && !b.is_empty()
        && b != "rdb"
    {
        return false;
    }
    // Boot freeze must be enabled.
    if live("ROBIGO_GC_FREEZE").as_deref() == Some(OsStr::new("0")) {
        return false;
    }
    // Skip under torture, fault-injection, explicit start-inputs tracing,
    // tcache write/verify, or verbose stage0 reporting (including Renviron-set hooks).
    for var in [
        "ROBIGO_GCTORTURE",
        "R_GCTORTURE",
        "ROBIGO_RETRY_TORTURE",
        "ROBIGO_FAIL_ALLOC_AT",
        "ROBIGO_TORTURE_AFTER_START",
        "ROBIGO_START_INPUTS",
        "ROBIGO_START_INPUTS_COMPARE",
        "ROBIGO_TRANSLATION_CACHE_WRITE",
        "ROBIGO_TRANSLATION_CACHE_VERIFY",
        "ROBIGO_BOOT_VERBOSE",
    ] {
        if let Some(v) = live(var)
            && !v.is_empty()
            && v != "0"
        {
            return false;
        }
    }
    true
}

/// Unrecorded heuristic check used ONLY on a cold miss to decide whether to
/// capture at Boundary 1 (`Methods`, when a site profile, user profile, or
/// `.RData` file is present) or at Boundary 2 (`Start`, when none is present).
/// Correctness never relies on this check: `after_boundary1` tracks whether
/// any profile/`.RData`/`.First` actually ran, and warm loads verify the full
/// authenticated `StartInputs` manifest.
#[cold]
#[inline(never)]
pub(crate) fn has_startup_profile_or_rdata(home: &Path, site_file: bool, init_file: bool, restore: bool) -> bool {
    #[allow(clippy::disallowed_methods)] // inputs: unrecorded boundary heuristic
    let exists_or_tilde = |v: &OsStr| -> bool {
        let b = v.as_bytes();
        !b.is_empty() && (b.starts_with(b"~") || Path::new(v).is_file())
    };
    if site_file {
        #[allow(clippy::disallowed_methods)] // inputs: unrecorded boundary-selection heuristic
        let has_site = match std::env::var_os("R_PROFILE") {
            Some(v) => exists_or_tilde(&v),
            None => home.join("etc/Rprofile.site").is_file(),
        };
        if has_site {
            return true;
        }
    }
    if init_file {
        #[allow(clippy::disallowed_methods)] // inputs: unrecorded boundary-selection heuristic
        let has_init = match std::env::var_os("R_PROFILE_USER") {
            Some(v) => exists_or_tilde(&v),
            None => {
                Path::new(".Rprofile").is_file()
                    || std::env::var_os("HOME").is_some_and(|h| PathBuf::from(h).join(".Rprofile").is_file())
            }
        };
        if has_init {
            return true;
        }
    }
    if restore {
        #[allow(clippy::disallowed_methods)] // inputs: unrecorded boundary-selection heuristic
        if Path::new(".RData").is_file() {
            return true;
        }
    }
    false
}

/// Whether this process currently has exactly one OS thread (Linux
/// `/proc/self/status` `Threads:` == 1). Fail-closed: returns `false` on any
/// read/parse failure or non-Linux platform so we never `fork()` in a
/// multi-threaded process.
pub fn is_single_threaded() -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::io::Read;
        #[allow(clippy::disallowed_methods)] // inputs: single-thread safety check before forking the start-image writer
        let Ok(mut f) = std::fs::File::open("/proc/self/status") else {
            return false;
        };
        // Read into a stack buffer and return as soon as the `Threads:` line
        // is seen (typically within the first ~1 KiB), avoiding heap allocation
        // and trailing reads while still handling large `Groups:` lines up to
        // 64 KiB if a kernel ever places `Threads:` later.
        let mut buf = [0u8; 4096];
        let mut carry = 0usize;
        let mut total = 0usize;
        while total < 65_536 {
            let n = match f.read(&mut buf[carry..]) {
                Ok(0) => {
                    if carry > 0
                        && let Some(rest) = buf[..carry].strip_prefix(b"Threads:")
                    {
                        return std::str::from_utf8(rest).unwrap_or("").trim() == "1";
                    }
                    return false;
                }
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return false,
            };
            total += n;
            let len = carry + n;
            let mut start = 0usize;
            for i in 0..len {
                if buf[i] == b'\n' {
                    if let Some(rest) = buf[start..i].strip_prefix(b"Threads:") {
                        return std::str::from_utf8(rest).unwrap_or("").trim() == "1";
                    }
                    start = i + 1;
                }
            }
            let rem = len - start;
            if rem == buf.len() {
                // Single line longer than 4 KiB (e.g. huge `Groups:`); skip it
                // cleanly only when it cannot start with `Threads:`.
                if !buf.starts_with(b"Threads:") {
                    carry = 0;
                    continue;
                }
                return false;
            }
            buf.copy_within(start..len, 0);
            carry = rem;
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

// ---- deterministic hashing for build_id and lookup key ---------------------

#[derive(Clone, Copy)]
struct Hasher128 {
    a: u64,
    b: u64,
    n: u64,
}

impl Hasher128 {
    const P1: u64 = 0x9e37_79b9_7f4a_7c15;
    const P2: u64 = 0xc2b2_ae3d_27d4_eb4f;

    fn new(seed_a: u64, seed_b: u64) -> Self {
        Self { a: seed_a ^ Self::P1, b: seed_b ^ Self::P2, n: 0 }
    }

    fn write_u64(&mut self, w: u64) {
        self.a = (self.a ^ w).wrapping_mul(Self::P1).rotate_left(29);
        self.b = (self.b.wrapping_add(w) ^ (self.a >> 17)).wrapping_mul(Self::P2).rotate_left(31);
        self.n = self.n.wrapping_add(8);
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        self.write_u64(bytes.len() as u64);
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            self.write_u64(u64::from_le_bytes(c.try_into().unwrap()));
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut last = [0u8; 8];
            last[..rem.len()].copy_from_slice(rem);
            self.write_u64(u64::from_le_bytes(last));
        }
    }

    fn finish(self) -> [u8; 16] {
        let fmix = |mut x: u64| {
            x ^= x >> 33;
            x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
            x ^= x >> 33;
            x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
            x ^ (x >> 33)
        };
        let a = fmix(self.a ^ self.n);
        let b = fmix(self.b ^ self.n.rotate_left(32) ^ a);
        let mut out = [0u8; 16];
        out[0..8].copy_from_slice(&a.to_le_bytes());
        out[8..16].copy_from_slice(&b.to_le_bytes());
        out
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

/// Read the main executable's ELF `NT_GNU_BUILD_ID` note directly from its
/// mapped `PT_NOTE` program headers via `dl_iterate_phdr` (zero filesystem
/// syscalls, identical across `cp` / `tar -xzf`, unique per linked binary).
#[cfg(target_os = "linux")]
#[cold]
#[inline(never)]
fn gnu_build_id() -> Option<Vec<u8>> {
    struct State {
        id: Option<Vec<u8>>,
    }
    extern "C" fn each(info: *mut libc::dl_phdr_info, _size: libc::size_t, data: *mut libc::c_void) -> libc::c_int {
        // SAFETY: `dl_iterate_phdr` passes valid `info` and our `State` pointer.
        unsafe {
            let st = &mut *data.cast::<State>();
            let info = &*info;
            // Only inspect the main executable (empty `dlpi_name`). If a loader
            // ever reports a non-empty `dlpi_name` for the main executable, all
            // entries are skipped and `build_id_bytes` falls back cleanly to
            // the executable-stat identity.
            if !info.dlpi_name.is_null() && *info.dlpi_name != 0 {
                return 0;
            }
            let phdrs = std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize);
            for ph in phdrs {
                if ph.p_type != libc::PT_NOTE || ph.p_memsz == 0 {
                    continue;
                }
                let base = (info.dlpi_addr as usize).wrapping_add(ph.p_vaddr as usize);
                let len = ph.p_memsz as usize;
                let align = (ph.p_align as usize).max(4);
                let align = if align == 8 { 8 } else { 4 };
                let mut off = 0usize;
                while off + 12 <= len {
                    let p = (base + off) as *const u32;
                    let namesz = p.read_unaligned() as usize;
                    let descsz = p.add(1).read_unaligned() as usize;
                    let ntype = p.add(2).read_unaligned();
                    let name_off = off + 12;
                    let name_aligned = (namesz + align - 1) & !(align - 1);
                    let desc_off = match name_off.checked_add(name_aligned) {
                        Some(v) => v,
                        None => break,
                    };
                    let desc_aligned = (descsz + align - 1) & !(align - 1);
                    let next = match desc_off.checked_add(desc_aligned) {
                        Some(v) if v <= len => v,
                        _ => break,
                    };
                    if ntype == 3
                        && namesz == 4
                        && descsz > 0
                        && descsz <= 64
                        && name_off.checked_add(4).is_some_and(|end| end <= len)
                        && desc_off.checked_add(descsz).is_some_and(|end| end <= len)
                    {
                        let name = std::slice::from_raw_parts((base + name_off) as *const u8, 4);
                        if name == b"GNU\0" {
                            let desc = std::slice::from_raw_parts((base + desc_off) as *const u8, descsz);
                            st.id = Some(desc.to_vec());
                            return 1;
                        }
                    }
                    off = next;
                }
            }
            1
        }
    }
    let mut st = State { id: None };
    // SAFETY: `each` reads only mapped ELF note headers and writes `st`.
    unsafe { libc::dl_iterate_phdr(Some(each), (&raw mut st).cast()) };
    st.id
}

/// 32-byte build identity for this binary (combines `CliMeta.build_id`,
/// package version, `ISOLATE_PERSIST_VERSION`, and the binary's ELF
/// `NT_GNU_BUILD_ID` so copies / unpacked tarballs of the exact same binary
/// share one build ID while local rebuilds never reuse stale images).
pub fn build_id_bytes(build_id_str: &str) -> [u8; 32] {
    #[cfg(target_os = "linux")]
    let elf_id = gnu_build_id();
    let mut h1 = Hasher128::new(0x726f_6269_676f_3031, 0x7374_6172_7469_6d67);
    let mut h2 = Hasher128::new(0x6275_696c_6469_6432, 0x3230_3236_3132_3230);
    let feed = |h: &mut Hasher128| {
        h.write_bytes(build_id_str.as_bytes());
        h.write_bytes(env!("CARGO_PKG_VERSION").as_bytes());
        h.write_u64(u64::from(robigo_rtcore::ISOLATE_PERSIST_VERSION));
        #[cfg(target_os = "linux")]
        {
            if let Some(ref id) = elf_id {
                h.write_bytes(b"elf-build-id");
                h.write_bytes(id);
            } else {
                #[allow(clippy::disallowed_methods)] // inputs: fallback build-id fingerprint when ELF build-id absent
                let exe_meta = std::env::current_exe().and_then(std::fs::metadata);
                if let Ok(m) = exe_meta {
                    h.write_u64(m.dev());
                    h.write_u64(m.ino());
                    h.write_u64(m.size());
                    h.write_u64(m.mtime() as u64);
                    h.write_u64(m.mtime_nsec() as u64);
                }
            }
        }
    };
    feed(&mut h1);
    feed(&mut h2);
    let mut out = [0u8; 32];
    out[0..16].copy_from_slice(&h1.finish());
    out[16..32].copy_from_slice(&h2.finish());
    out
}

/// Boundary-independent prefix hash of settled start inputs so `try_load_any`
/// hashes `home`, locales, `given`, and `received_env` once across all
/// candidate boundaries.
#[allow(clippy::too_many_arguments)]
fn lookup_key_base(
    home: &Path,
    numeric: NumericPolicy,
    engine: Engine,
    no_echo: bool,
    quiet: bool,
    interactive: bool,
    loc_utf8: bool,
    loc_names: &robigo_rtcore::clib::LocaleNames,
    given: &[(String, Vec<u8>)],
    received_env: &robigo_inputs::ReceivedEnv,
) -> Hasher128 {
    let mut h = Hasher128::new(0x6b65_795f_626e_6431, 0x6d65_7468_6f64_7300);
    h.write_bytes(home.as_os_str().as_bytes());
    h.write_bytes(numeric.name().as_bytes());
    let eng_tag: u64 = match engine {
        Engine::FromEnv => 0,
        Engine::Forced(None) => 1,
        Engine::Forced(Some(robigo_rt::Profile::Eval)) => 2,
        Engine::Forced(Some(robigo_rt::Profile::Bc)) => 3,
    };
    h.write_u64(eng_tag);
    h.write_u64(
        u64::from(no_echo) | (u64::from(quiet) << 1) | (u64::from(interactive) << 2) | (u64::from(loc_utf8) << 3),
    );
    use robigo_rtcore::clib::category as cat;
    for c in [cat::LC_CTYPE, cat::LC_COLLATE, cat::LC_TIME, cat::LC_MESSAGES, cat::LC_MONETARY, cat::LC_NUMERIC] {
        h.write_bytes(&loc_names.get(c));
    }
    for (k, v) in given {
        if k == "argv" {
            continue;
        }
        h.write_bytes(k.as_bytes());
        h.write_bytes(v);
    }
    // Always read from `received_env` (immutable snapshot from before
    // `stage0`/`Rprofile` mutations) so `try_load_any` and `capture_forked`
    // compute the exact same lookup key.
    for var in [
        "R_DEFAULT_PACKAGES",
        "R_ENABLE_JIT",
        "R_COMPILE_PKGS",
        "R_JIT_STRATEGY",
        "LANGUAGE",
        "TZ",
        "R_LIBS",
        "R_LIBS_USER",
        "R_LIBS_SITE",
        "R_PROFILE",
        "R_PROFILE_USER",
        "R_ENVIRON",
        "R_ENVIRON_USER",
        "ROBIGO_RT_PROFILE",
        "ROBIGO_GC_LATE_FREEZE",
        "ROBIGO_GC_GEN",
        "ROBIGO_JIT",
        "ROBIGO_NO_INLINE",
        "ROBIGO_NO_INPLACE",
        "ROBIGO_REF_EVAL",
        "ROBIGO_MATERIALIZE",
        "ROBIGO_RT_COMPILER",
        "ROBIGO_OPT_LEVEL",
        "ROBIGO_THREADS",
        "ROBIGO_PAR_MIN",
    ] {
        h.write_bytes(var.as_bytes());
        if let Some(v) = received_env.get(var.as_bytes()) {
            h.write_u64(1);
            h.write_bytes(v);
        } else {
            h.write_u64(0);
        }
    }
    h
}

fn lookup_key_for_boundary(mut base: Hasher128, boundary: Boundary) -> String {
    base.write_bytes(b"boundary:");
    base.write_bytes(boundary.name().as_bytes());
    hex_encode(&base.finish())
}

/// Lookup key hex string (`<key>.rsi` stem) from settled boundary inputs.
/// Correctness is always checked against the full authenticated `StartInputs`
/// manifest; the key keeps distinct configurations in separate files.
#[allow(clippy::too_many_arguments)]
fn lookup_key_hex(
    boundary: Boundary,
    home: &Path,
    numeric: NumericPolicy,
    engine: Engine,
    no_echo: bool,
    quiet: bool,
    interactive: bool,
    loc_utf8: bool,
    loc_names: &robigo_rtcore::clib::LocaleNames,
    given: &[(String, Vec<u8>)],
    received_env: &robigo_inputs::ReceivedEnv,
) -> String {
    lookup_key_for_boundary(
        lookup_key_base(home, numeric, engine, no_echo, quiet, interactive, loc_utf8, loc_names, given, received_env),
        boundary,
    )
}

// ---- cache directory, 0700 trust checks, .key, and pruning -----------------

/// Resolve the start-image cache root (`${XDG_CACHE_HOME:-~/.cache}/robigo/start`)
/// from the pre-start received environment so lookup and capture always agree
/// even if Renviron or startup R code mutates `XDG_CACHE_HOME` or `HOME`.
pub fn cache_root_from_received_env(received_env: &robigo_inputs::ReceivedEnv) -> Option<PathBuf> {
    if let Some(base) = received_env.get(b"XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(OsStr::from_bytes(base)).join("robigo").join("start"));
    }
    let home = received_env.get(b"HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(OsStr::from_bytes(home)).join(".cache").join("robigo").join("start"))
}

/// Resolve the read-only tree start-image cache root (`<R_HOME>-cache/start`),
/// sitting beside `<R_HOME>-cache/<pkg>.rtc` (`docs/namespace-snapshot.md`, Stage 4).
pub fn tree_cache_root(home: &Path) -> PathBuf {
    let mut base = home.as_os_str().to_os_string();
    base.push("-cache");
    PathBuf::from(base).join("start")
}

/// Verify `<R_HOME>` itself is a real (non-symlink), non-group/world-writable
/// directory and return its owner UID. This owner UID (along with `geteuid()`
/// and `0`) defines the trust boundary for `<R_HOME>-cache/start/`.
fn trusted_tree_home_uid(home: &Path) -> Option<u32> {
    #[allow(clippy::disallowed_methods)] // inputs: tree start-image R_HOME trust check
    let meta = std::fs::symlink_metadata(home).ok()?;
    if meta.is_dir() && !meta.file_type().is_symlink() && (meta.mode() & 0o022) == 0 { Some(meta.uid()) } else { None }
}

/// Whether `uid` is trusted to own a read-only tree cache directory or image
/// file: the invoking user (`euid`), `root` (`0`), or the verified owner of
/// `<R_HOME>` (`home_uid`).
fn is_trusted_tree_owner(uid: u32, home_uid: u32) -> bool {
    #[allow(clippy::disallowed_methods)] // inputs: owner check on tree start-image path
    // SAFETY: `geteuid` has no safety preconditions.
    let euid = unsafe { libc::geteuid() };
    uid == euid || uid == 0 || uid == home_uid
}

/// Check that `dir` is a real directory (not a symlink), owned by a trusted
/// tree owner (`euid`, `0`, or `<R_HOME>`'s verified owner), and neither
/// group-writable nor world-writable (`(mode & 0o022) == 0`).
fn is_trusted_tree_dir(dir: &Path, home_uid: u32) -> bool {
    #[allow(clippy::disallowed_methods)] // inputs: tree start-image cache directory trust check
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    meta.is_dir()
        && !meta.file_type().is_symlink()
        && (meta.mode() & 0o022) == 0
        && is_trusted_tree_owner(meta.uid(), home_uid)
}

/// Check that `file` is a regular file (not a symlink), owned by a trusted
/// tree owner (`euid`, `0`, or `<R_HOME>`'s verified owner), and neither
/// group-writable nor world-writable (`(mode & 0o022) == 0`).
fn is_trusted_tree_file(file: &Path, home_uid: u32) -> bool {
    #[allow(clippy::disallowed_methods)] // inputs: tree start-image file trust check
    let Ok(meta) = std::fs::symlink_metadata(file) else {
        return false;
    };
    meta.file_type().is_file()
        && !meta.file_type().is_symlink()
        && (meta.mode() & 0o022) == 0
        && is_trusted_tree_owner(meta.uid(), home_uid)
}

/// Read `<R_HOME>/.rt-home-db` stamp bytes (trailing newlines stripped).
fn read_tree_stamp(home: &Path) -> Option<Vec<u8>> {
    #[allow(clippy::disallowed_methods)] // inputs: tree stamp for tree-built start-image key
    let mut bytes = std::fs::read(home.join(".rt-home-db")).ok()?;
    while bytes.last().is_some_and(|&b| b == b'\n' || b == b'\r') {
        bytes.pop();
    }
    (!bytes.is_empty()).then_some(bytes)
}

/// Deterministic 16-byte integrity and domain-separation key for read-only
/// tree-built start images under `<R_HOME>-cache/start/`, bound to `build_id`
/// (ELF `NT_GNU_BUILD_ID`) and `<R_HOME>/.rt-home-db`.
///
/// Security note: both inputs are publicly readable, so `tree_key` is NOT a
/// secret and only provides corruption detection and build/tree domain
/// separation. The actual trust boundary for tree images is filesystem
/// ownership and non-writability across `<R_HOME>`, `<R_HOME>-cache`,
/// `start/`, `<build_hex>/`, and `<key>.rsi` (enforced by
/// [`trusted_tree_home_uid`], [`is_trusted_tree_dir`], and
/// [`is_trusted_tree_file`]).
fn tree_key(build_id: &[u8; 32], home: &Path) -> Option<[u8; 16]> {
    let stamp = read_tree_stamp(home)?;
    let mut h = Hasher128::new(0x7472_6565_5f6b_6579, 0x726f_6269_676f_7334);
    h.write_bytes(b"robigo-tree-start-key-v1");
    h.write_bytes(build_id);
    h.write_bytes(&stamp);
    Some(h.finish())
}

/// Prefix roots (`<R_HOME>`, `<R_HOME>-cache`, running executable path) passed
/// to `Now::with_tree_roots` when validating a read-only tree-built start image.
fn tree_roots_for_compare(home: &Path) -> Vec<Vec<u8>> {
    let mut roots = Vec::with_capacity(3);
    roots.push(home.as_os_str().as_bytes().to_vec());
    let mut cache = home.as_os_str().to_os_string();
    cache.push("-cache");
    roots.push(cache.as_bytes().to_vec());
    #[allow(clippy::disallowed_methods)] // inputs: executable path for tree-image root check
    if let Ok(exe) = std::env::current_exe() {
        roots.push(exe.as_os_str().as_bytes().to_vec());
    }
    roots
}

/// Validate `<R_HOME>`, `<R_HOME>-cache`, `<R_HOME>-cache/start`, and
/// `<R_HOME>-cache/start/<build_hex>` as real (non-symlink), trusted-owner,
/// non-group/world-writable directories (`0755` when creating).
fn ensure_tree_cache_dirs(home: &Path, root: &Path, build_hex: &str, create: bool) -> Option<(PathBuf, u32)> {
    let home_uid = trusted_tree_home_uid(home)?;
    let cache_parent = root.parent()?;
    let build_dir = root.join(build_hex);
    if !create {
        return (is_trusted_tree_dir(cache_parent, home_uid)
            && is_trusted_tree_dir(root, home_uid)
            && is_trusted_tree_dir(&build_dir, home_uid))
        .then_some((build_dir, home_uid));
    }
    use std::os::unix::fs::PermissionsExt;
    #[allow(clippy::disallowed_methods)] // inputs: creating <R_HOME>-cache parent dir for tree start images
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o755).create(cache_parent);
    if !is_trusted_tree_dir(cache_parent, home_uid) {
        return None;
    }
    #[allow(clippy::disallowed_methods)] // inputs: creating <R_HOME>-cache/start dir
    let _ = std::fs::DirBuilder::new().mode(0o755).create(root);
    // Validate non-symlink / trusted owner BEFORE touching permissions so a
    // planted symlink is never chmodded through to its target.
    if !is_trusted_tree_dir(root, home_uid) {
        return None;
    }
    #[allow(clippy::disallowed_methods)] // inputs: tightening permissions on <R_HOME>-cache/start dir
    let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o755));
    if !is_trusted_tree_dir(root, home_uid) {
        return None;
    }
    #[allow(clippy::disallowed_methods)] // inputs: creating per-build tree start-image dir
    let _ = std::fs::DirBuilder::new().mode(0o755).create(&build_dir);
    if !is_trusted_tree_dir(&build_dir, home_uid) {
        return None;
    }
    #[allow(clippy::disallowed_methods)] // inputs: tightening permissions on per-build tree start-image dir
    let _ = std::fs::set_permissions(&build_dir, std::fs::Permissions::from_mode(0o755));
    if !is_trusted_tree_dir(&build_dir, home_uid) {
        return None;
    }
    Some((build_dir, home_uid))
}

/// Atomically publish a world-readable (`0644`) tree-built start image under
/// `<R_HOME>-cache/start/<build-id>/<key>.rsi` and fsync the parent directory.
#[cold]
#[inline(never)]
fn publish_tree_image(dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = dest.parent().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no parent dir"))?;
    let mut nonce = [0u8; 8];
    let _ = fill_random(&mut nonce);
    #[allow(clippy::disallowed_methods)] // inputs: unique temp filename for tree start image
    // SAFETY: `getpid` has no safety preconditions.
    let pid = unsafe { libc::getpid() };
    let tmp = dir.join(format!(".tree.tmp.{pid}.{}", hex_encode(&nonce)));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true).mode(0o644);
    #[allow(clippy::disallowed_methods)] // inputs: creating temp tree start-image file
    let mut f = opts.open(&tmp)?;
    let write_res = f
        .write_all(bytes)
        .and_then(|()| f.sync_data())
        .and_then(|()| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)));
    drop(f);
    if let Err(e) = write_res {
        #[allow(clippy::disallowed_methods)] // inputs: cleanup failed temp tree start image
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    #[allow(clippy::disallowed_methods)] // inputs: publish tree start image in writer child
    if let Err(e) = std::fs::rename(&tmp, dest) {
        #[allow(clippy::disallowed_methods)] // inputs: cleanup failed temp tree start image
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    #[allow(clippy::disallowed_methods)] // inputs: fsync tree start-image directory after atomic publish
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Check that `dir` exists as a real directory (not a symlink), owned by
/// `geteuid()`, with mode `0700` (no group or world bits set).
fn is_trusted_dir(dir: &Path) -> bool {
    #[allow(clippy::disallowed_methods)] // inputs: start-image cache directory trust check
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return false;
    }
    #[allow(clippy::disallowed_methods)] // inputs: owner check on start-image cache dir
    // SAFETY: `geteuid` has no safety preconditions.
    let euid = unsafe { libc::geteuid() };
    meta.uid() == euid && (meta.mode() & 0o077) == 0
}

/// Ensure `<root>` (`.../robigo/start`) and `<root>/<build_hex>` exist as
/// user-owned `0700` directories. Returns `None` silently on any permission,
/// ownership, symlink, or I/O failure.
fn ensure_cache_dirs(root: &Path, build_hex: &str, create: bool) -> Option<PathBuf> {
    let build_dir = root.join(build_hex);
    if !create {
        return (is_trusted_dir(root) && is_trusted_dir(&build_dir)).then_some(build_dir);
    }
    // Create parent `.../robigo` if needed (mode 0700 when freshly created).
    if let Some(parent) = root.parent() {
        #[allow(clippy::disallowed_methods)] // inputs: creating start-image cache parent directory
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(parent);
    }
    // Create `<root>` with mode 0700 if absent.
    #[allow(clippy::disallowed_methods)] // inputs: creating start-image cache root directory
    let _ = std::fs::DirBuilder::new().mode(0o700).create(root);
    if !is_trusted_dir(root) {
        return None;
    }
    #[allow(clippy::disallowed_methods)] // inputs: creating per-build start-image cache subdirectory
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&build_dir);
    if !is_trusted_dir(&build_dir) {
        return None;
    }
    Some(build_dir)
}

fn fill_random(buf: &mut [u8]) -> bool {
    #[cfg(target_os = "linux")]
    {
        let mut off = 0;
        while off < buf.len() {
            #[allow(clippy::disallowed_methods)] // inputs: random bytes for per-user HMAC key
            // SAFETY: valid mutable slice pointer and remaining length.
            let n = unsafe { libc::getrandom(buf[off..].as_mut_ptr().cast(), buf.len() - off, 0) };
            if n > 0 {
                off += n as usize;
            } else if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return false;
            } else {
                return false;
            }
        }
        true
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = buf;
        false
    }
}

/// Read `<root>/.key` if valid (regular file, `O_NOFOLLOW`, owned by `euid`,
/// mode `0600` / no group-or-world bits, length 16).
fn read_key(key_path: &Path) -> Option<[u8; 16]> {
    use std::io::Read;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).custom_flags(libc::O_NOFOLLOW);
    #[allow(clippy::disallowed_methods)] // inputs: reading per-user start-image HMAC key
    let mut f = opts.open(key_path).ok()?;
    #[allow(clippy::disallowed_methods)] // inputs: validating per-user start-image key metadata
    let meta = f.metadata().ok()?;
    #[allow(clippy::disallowed_methods)] // inputs: owner check on per-user start-image key
    // SAFETY: `geteuid` has no safety preconditions.
    let euid = unsafe { libc::geteuid() };
    if !meta.is_file() || meta.uid() != euid || (meta.mode() & 0o077) != 0 || meta.len() != 16 {
        return None;
    }
    let mut key = [0u8; 16];
    f.read_exact(&mut key).ok()?;
    Some(key)
}

/// Load `<root>/.key`, creating it atomically (mode `0600`, `create_new` +
/// `hard_link`) when `create` is true and it does not exist yet.
fn load_or_create_key(root: &Path, create: bool) -> Option<[u8; 16]> {
    let key_path = root.join(".key");
    if let Some(k) = read_key(&key_path) {
        return Some(k);
    }
    if !create {
        return None;
    }
    // If `.key` exists but failed validation (wrong mode/owner/symlink/len),
    // do not overwrite or trust it: silently skip caching.
    #[allow(clippy::disallowed_methods)] // inputs: checking whether start-image key file already exists
    if std::fs::symlink_metadata(&key_path).is_ok() {
        return None;
    }
    let mut key = [0u8; 16];
    if !fill_random(&mut key) {
        return None;
    }
    let mut nonce = [0u8; 8];
    let _ = fill_random(&mut nonce);
    #[allow(clippy::disallowed_methods)] // inputs: unique temp filename for start-image key
    // SAFETY: `getpid` has no safety preconditions.
    let pid = unsafe { libc::getpid() };
    let tmp_path = root.join(format!(".key.tmp.{pid}.{}", hex_encode(&nonce)));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true).mode(0o600);
    #[allow(clippy::disallowed_methods)] // inputs: creating per-user start-image HMAC key file
    let Ok(mut f) = opts.open(&tmp_path) else {
        return None;
    };
    if f.write_all(&key).is_err() {
        #[allow(clippy::disallowed_methods)] // inputs: cleaning up temp start-image key file
        let _ = std::fs::remove_file(&tmp_path);
        return None;
    }
    drop(f);
    let link_res = std::fs::hard_link(&tmp_path, &key_path);
    #[allow(clippy::disallowed_methods)] // inputs: cleaning up temp start-image key file
    let _ = std::fs::remove_file(&tmp_path);
    match link_res {
        Ok(()) => read_key(&key_path),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read_key(&key_path),
        Err(_) => None,
    }
}

/// Prune stale `<build-id>` subdirectories under `root`, keeping `current_hex`
/// and `.key`. Only directories whose name is a 64-char lowercase hex build ID
/// are removed so unrelated user data under the cache root is never touched.
/// Errors are silently ignored.
fn prune_other_build_ids(root: &Path, current_hex: &str) {
    #[allow(clippy::disallowed_methods)] // inputs: pruning stale build-id subdirectories in start-image cache
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let bytes = name.as_bytes();
        if bytes == current_hex.as_bytes()
            || bytes.len() != 64
            || !bytes.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            continue;
        }
        #[allow(clippy::disallowed_methods)] // inputs: checking stale cache subdir entry type
        let is_dir = entry.file_type().is_ok_and(|ft| ft.is_dir());
        if is_dir {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

// ---- SIGBUS handler for mapped start-image truncation ----------------------

struct SigbusPath {
    buf: [u8; 4096],
    len: usize,
}

static MAPPED_START: AtomicUsize = AtomicUsize::new(0);
static MAPPED_END: AtomicUsize = AtomicUsize::new(0);
/// Immutable published path for the active mapped start image (leaked `Box`
/// swapped via `AtomicPtr`; never mutated after publish so the signal handler
/// reads it without `static mut` or data races).
static MAPPED_PATH: AtomicPtr<SigbusPath> = AtomicPtr::new(std::ptr::null_mut());
/// Previous `SIGBUS` `sigaction` captured on first install (leaked `Box`).
static PREV_SIGBUS: AtomicPtr<libc::sigaction> = AtomicPtr::new(std::ptr::null_mut());
/// 0 = not installed, 1 = installed, 2 = restored previous disposition on out-of-range fault.
static SIGBUS_STATE: AtomicUsize = AtomicUsize::new(0);

extern "C" fn sigbus_handler(sig: libc::c_int, info: *mut libc::siginfo_t, _ucontext: *mut libc::c_void) {
    let end = MAPPED_END.load(Ordering::Acquire);
    let start = MAPPED_START.load(Ordering::Acquire);
    if start < end && !info.is_null() {
        // SAFETY: `info` is the kernel-provided `siginfo_t` for `SIGBUS`.
        let addr = unsafe { (*info).si_addr() as usize };
        if addr >= start && addr < end {
            let p = MAPPED_PATH.load(Ordering::Acquire);
            let prefix = b"robigo: the start image ";
            let suffix = b" was truncated while in use\n";
            // SAFETY: `libc::write` and `libc::_exit` are async-signal-safe;
            // `p` points to an immutable `SigbusPath` published before `MAPPED_END`.
            unsafe {
                let _ = libc::write(2, prefix.as_ptr().cast(), prefix.len());
                if !p.is_null() {
                    let len = (*p).len.min(4096);
                    let _ = libc::write(2, (*p).buf.as_ptr().cast(), len);
                }
                let _ = libc::write(2, suffix.as_ptr().cast(), suffix.len());
                libc::_exit(2);
            }
        }
    }
    // Not in our mapped start-image range: restore previous disposition at most
    // once (CAS 1 -> 2) and re-raise.
    if SIGBUS_STATE.compare_exchange(1, 2, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        let prev = PREV_SIGBUS.load(Ordering::Acquire);
        // SAFETY: `prev` was populated before `PREV_SIGBUS` was published; fall
        // back to `SIG_DFL` if a fault arrived before publication finished.
        unsafe {
            if !prev.is_null() {
                libc::sigaction(sig, prev, std::ptr::null_mut());
            } else {
                libc::signal(sig, libc::SIG_DFL);
            }
        }
    }
    // SAFETY: `libc::raise` is async-signal-safe.
    unsafe {
        libc::raise(sig);
    }
}

fn install_sigbus_guard(range: (usize, usize), path: &Path) {
    if range.0 >= range.1 {
        return;
    }
    let bytes = path.as_os_str().as_bytes();
    let len = bytes.len().min(4096);
    let mut buf = [0u8; 4096];
    buf[..len].copy_from_slice(&bytes[..len]);
    // Leaked immutable box (allocated at most once per warm image load) so a
    // concurrent SIGBUS handler can never observe a freed or torn path buffer.
    let path_ptr = Box::into_raw(Box::new(SigbusPath { buf, len }));

    // Clear active range before swapping path, then publish start then end.
    MAPPED_END.store(0, Ordering::Release);
    MAPPED_START.store(0, Ordering::Release);
    MAPPED_PATH.store(path_ptr, Ordering::Release);
    MAPPED_START.store(range.0, Ordering::Release);
    MAPPED_END.store(range.1, Ordering::Release);

    if SIGBUS_STATE.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        // SAFETY: `libc::sigaction` is a plain C struct valid when zero-initialized;
        // installing an async-signal-safe `SA_SIGINFO` handler for `SIGBUS`.
        unsafe {
            let prev = Box::into_raw(Box::new(std::mem::zeroed::<libc::sigaction>()));
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = sigbus_handler as *const () as usize;
            sa.sa_flags = libc::SA_SIGINFO;
            libc::sigemptyset(&raw mut sa.sa_mask);
            libc::sigaction(libc::SIGBUS, &raw const sa, prev);
            PREV_SIGBUS.store(prev, Ordering::Release);
        }
    }
}

/// Unregister the active start-image `SIGBUS` range (called when a warm-loaded
/// isolate is dropped or when restore/verify finishes or fails).
pub(crate) fn clear_sigbus_guard() {
    MAPPED_END.store(0, Ordering::Release);
    MAPPED_START.store(0, Ordering::Release);
}

/// Stack RAII guard that clears the `SIGBUS` range on early return / error.
struct SigbusScope(bool);

impl SigbusScope {
    fn activate(range: Option<(usize, usize)>, path: &Path) -> Self {
        if let Some(r) = range {
            install_sigbus_guard(r, path);
            Self(true)
        } else {
            Self(false)
        }
    }

    fn disarm(&mut self) -> bool {
        let was = self.0;
        self.0 = false;
        was
    }
}

impl Drop for SigbusScope {
    fn drop(&mut self) {
        if self.0 {
            clear_sigbus_guard();
        }
    }
}

/// Rebuilt per-isolate extension installed on warm-loaded isolates so dropping
/// the isolate (including on `StartError::ProcessRuntime` / `StartError::TempDir`
/// or session exit) automatically clears the `SIGBUS` mapped-range guard.
struct SigbusGuardExt(bool);
robigo_rtcore::impl_rebuilt_ext!(SigbusGuardExt);

impl Drop for SigbusGuardExt {
    fn drop(&mut self) {
        if self.0 {
            clear_sigbus_guard();
        }
    }
}

// ---- manifest encoding/comparison & isolate restore ------------------------

#[cold]
#[inline(never)]
fn encode_manifest(boundary: Boundary, record: &Record) -> Vec<u8> {
    robigo_inputs::record::to_text(&[(String::from(boundary.name()), record.clone())]).into_bytes()
}

#[cold]
#[inline(never)]
fn accept_authenticated_meta(
    boundary: Boundary,
    meta: &[u8],
    received_env: &robigo_inputs::ReceivedEnv,
    given: &[(String, Vec<u8>)],
    tree_roots: Option<&[Vec<u8>]>,
) -> bool {
    let Ok((manifest_bytes, _isolate_payload)) = robigo_rtcore::split_image_meta(meta) else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(manifest_bytes) else {
        return false;
    };
    let Ok(sections) = robigo_inputs::record::parse(text) else {
        return false;
    };
    let Some((name, record)) = sections.into_iter().next() else {
        return false;
    };
    if name != boundary.name() || record.blocked() {
        return false;
    }
    // Authenticated cache file (keyed HMAC over header + tables passed before
    // this callback ran): safe to replay recorded probes/exec checks.
    let mut now = Now::new(received_env.to_pairs(), given.to_vec()).with_allow_exec(true);
    if let Some(roots) = tree_roots {
        now = now.with_tree_roots(roots.to_vec());
    }
    record.compare(&now).same()
}

/// Restore a complete `OwnedIsolate` (heap + `Isolate`/`Roots` + all layer
/// extensions + rebuilt `rdynload` DLLs/extptrs + `define_builtins` + base
/// stubs + `tcache` registry) from a `robigo_heap::image::Loaded` image.
#[cold]
#[inline(never)]
fn restore_isolate_from_loaded(loaded: Loaded) -> Result<(OwnedIsolate, Option<(usize, usize)>), PersistError> {
    let mapped_range = loaded.report.mapped_range;
    // SAFETY: `loaded` came from an authenticated start-image file whose header
    // and tables passed keyed verification.
    let (mut iso, extra_bytes, mut restored) =
        unsafe { OwnedIsolate::from_image(loaded, robigo_rtcore::Options::default()) }?;
    let extra: ExtraPayload = restored.decode_extra(&extra_bytes)?;
    {
        let cx = iso.cx();
        // Restore `robigo-rt` FIRST so `RtState` stays at `Isolate::ext_index[0]`
        // on warm starts, matching the cold `boot::begin` installation order.
        robigo_rt::restore_after_load(cx, &mut restored)?;
        robigo_rtcore::altrep::restore_after_load(cx, &mut restored)?;
        robigo_rtbuiltins::restore_after_load(cx, &mut restored)?;
        crate::restore_after_load(cx, &mut restored, extra.dlls)?;
        robigo_rt::base::restore_stubs(cx);
        robigo_rt::finish_restore_defs(cx)?;
        restored.finish()?;
        if let Err(idx) = robigo_rt::restore_tcache_registry(&extra.tcache) {
            if debug_enabled() {
                eprintln!("robigo start-image: tcache registry slot alignment failed at index {idx}");
            }
            return Err(PersistError::Invalid("tcache registry slot alignment failed"));
        }
    }
    Ok((iso, mapped_range))
}

/// Resolved cache coordinates for the current start.
pub(crate) struct Location {
    pub(crate) root: PathBuf,
    pub(crate) build_hex: String,
    pub(crate) path: PathBuf,
    pub(crate) spec: Spec,
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_location(
    boundary: Boundary,
    cfg: &Config,
    home: &Path,
    numeric: NumericPolicy,
    engine: Engine,
    no_echo: bool,
    quiet: bool,
    interactive: bool,
    loc_utf8: bool,
    loc_names: &robigo_rtcore::clib::LocaleNames,
    create: bool,
) -> Option<Location> {
    let root = cfg.cache_root.clone()?;
    if !create && !is_trusted_dir(&root) {
        return None;
    }
    let build_id = build_id_bytes(&cfg.build_id);
    let build_hex = hex_encode(&build_id);
    let build_dir = ensure_cache_dirs(&root, &build_hex, create)?;
    let key = load_or_create_key(&root, create)?;
    let key_hex = lookup_key_hex(
        boundary,
        home,
        numeric,
        engine,
        no_echo,
        quiet,
        interactive,
        loc_utf8,
        loc_names,
        &cfg.given,
        &cfg.received_env,
    );
    let path = build_dir.join(format!("{key_hex}.rsi"));
    let spec = Spec::new(build_id, key, numeric);
    Some(Location { root, build_hex, path, spec })
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_tree_location(
    boundary: Boundary,
    cfg: &Config,
    home: &Path,
    numeric: NumericPolicy,
    engine: Engine,
    no_echo: bool,
    quiet: bool,
    interactive: bool,
    loc_utf8: bool,
    loc_names: &robigo_rtcore::clib::LocaleNames,
    create: bool,
) -> Option<(Location, u32)> {
    let root = tree_cache_root(home);
    let build_id = build_id_bytes(&cfg.build_id);
    let build_hex = hex_encode(&build_id);
    let (build_dir, home_uid) = ensure_tree_cache_dirs(home, &root, &build_hex, create)?;
    let key = tree_key(&build_id, home)?;
    let key_hex = lookup_key_hex(
        boundary,
        home,
        numeric,
        engine,
        no_echo,
        quiet,
        interactive,
        loc_utf8,
        loc_names,
        &cfg.given,
        &cfg.received_env,
    );
    let path = build_dir.join(format!("{key_hex}.rsi"));
    let spec = Spec::new(build_id, key, numeric);
    Some((Location { root, build_hex, path, spec }, home_uid))
}

#[cold]
#[inline(never)]
fn finish_loaded(loaded: Loaded, path: &Path, source: &str, debug: bool) -> Option<OwnedIsolate> {
    // Install the SIGBUS truncation guard as soon as the file is mapped (before
    // `restore_isolate_from_loaded` touches the body); `SigbusScope` clears it
    // automatically if restore fails, and transfers ownership to `SigbusGuardExt`
    // on the restored isolate if restore succeeds.
    let mut sigbus = SigbusScope::activate(loaded.report.mapped_range, path);
    let (mut iso, _) = match restore_isolate_from_loaded(loaded) {
        Ok(r) => r,
        Err(e) => {
            if debug {
                eprintln!("robigo start-image: restore failed from {source} ({e})");
            }
            return None;
        }
    };
    if sigbus.disarm() {
        iso.cx().set_ext(SigbusGuardExt(true));
    }
    if debug {
        eprintln!("robigo start-image: hit {source} {}", path.display());
    }
    Some(iso)
}

/// Attempt a warm start-image load at startup (before `stage0`) across
/// `boundaries` in priority order, checking the user cache
/// (`${XDG_CACHE_HOME:-~/.cache}/robigo/start/`) before the read-only tree
/// cache (`<R_HOME>-cache/start/`) for each boundary. Computes `build_id`,
/// cache directory/key validation, and the boundary-independent lookup-key
/// prefix once so a cold miss avoids redundant ELF/filesystem/hashing work.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_load_any(
    boundaries: &[Boundary],
    cfg: &Config,
    home: &Path,
    numeric: NumericPolicy,
    engine: Engine,
    no_echo: bool,
    quiet: bool,
    interactive: bool,
    loc_utf8: bool,
    loc_names: &robigo_rtcore::clib::LocaleNames,
) -> Option<(Boundary, OwnedIsolate)> {
    let debug = debug_enabled();
    let user_root = cfg.cache_root.as_deref().filter(|r| is_trusted_dir(r));
    let tree_root = tree_cache_root(home);
    let tree_home_uid = trusted_tree_home_uid(home).filter(|&uid| is_trusted_tree_dir(&tree_root, uid));
    if user_root.is_none() && tree_home_uid.is_none() {
        if debug {
            eprintln!("robigo start-image: miss (no user or tree cache directory)");
        }
        return None;
    }

    let build_id = build_id_bytes(&cfg.build_id);
    let build_hex = hex_encode(&build_id);

    let user_ctx = user_root.and_then(|root| {
        let build_dir = ensure_cache_dirs(root, &build_hex, false)?;
        let key = load_or_create_key(root, false)?;
        Some((build_dir, Spec::new(build_id, key, numeric)))
    });
    if user_ctx.is_none() && debug {
        eprintln!("robigo start-image: miss (no user cache location)");
    }

    let tree_ctx = tree_home_uid.and_then(|_| {
        let (build_dir, home_uid) = ensure_tree_cache_dirs(home, &tree_root, &build_hex, false)?;
        let key = tree_key(&build_id, home)?;
        Some((build_dir, Spec::new(build_id, key, numeric), home_uid))
    });

    if user_ctx.is_none() && tree_ctx.is_none() {
        return None;
    }

    let key_base = lookup_key_base(
        home,
        numeric,
        engine,
        no_echo,
        quiet,
        interactive,
        loc_utf8,
        loc_names,
        &cfg.given,
        &cfg.received_env,
    );
    let mut tree_roots: Option<Vec<Vec<u8>>> = None;

    for &boundary in boundaries {
        let key_hex = lookup_key_for_boundary(key_base, boundary);
        let filename = format!("{key_hex}.rsi");

        // 1. User cache (${XDG_CACHE_HOME:-~/.cache}/robigo/start/<build-id>/<key>.rsi).
        if let Some((ref build_dir, ref spec)) = user_ctx {
            let path = build_dir.join(&filename);
            // SAFETY: `path` lives in the user-owned mode-0700 cache directory and
            // is authenticated by `spec.key` before its body is mapped.
            match unsafe {
                robigo_heap::image::load_checked(&path, spec, |meta| {
                    accept_authenticated_meta(boundary, meta, &cfg.received_env, &cfg.given, None)
                })
            } {
                Ok(loaded) => {
                    if let Some(iso) = finish_loaded(loaded, &path, "user", debug) {
                        return Some((boundary, iso));
                    }
                }
                Err(m) if debug => {
                    eprintln!("robigo start-image: miss at {} ({m})", path.display());
                }
                Err(_) => {}
            }
        }

        // 2. Read-only tree cache (<R_HOME>-cache/start/<build-id>/<key>.rsi).
        if let Some((ref build_dir, ref spec, home_uid)) = tree_ctx {
            let path = build_dir.join(&filename);
            if !is_trusted_tree_file(&path, home_uid) {
                if debug {
                    eprintln!("robigo start-image: miss tree at {} (missing or untrusted file)", path.display());
                }
                continue;
            }
            let roots = tree_roots.get_or_insert_with(|| tree_roots_for_compare(home));
            // SAFETY: the trust boundary for read-only tree images is filesystem
            // ownership and non-writability: `<R_HOME>`, `<R_HOME>-cache`, `start`,
            // `<build_hex>`, and `path` were all verified non-symlink, owned by
            // `euid`, `0`, or `<R_HOME>`'s owner, and mode `& 0o022 == 0`.
            // `spec.key` (`tree_key`) provides integrity and build/tree domain
            // separation before the image body is mapped.
            match unsafe {
                robigo_heap::image::load_checked(&path, spec, |meta| {
                    accept_authenticated_meta(boundary, meta, &cfg.received_env, &cfg.given, Some(roots))
                })
            } {
                Ok(loaded) => {
                    if let Some(iso) = finish_loaded(loaded, &path, "tree", debug) {
                        return Some((boundary, iso));
                    }
                }
                Err(m) if debug => {
                    eprintln!("robigo start-image: miss tree at {} ({m})", path.display());
                }
                Err(_) => {}
            }
        }
    }

    None
}

/// Synchronously write a canonical tree-built start image into
/// `<R_HOME>-cache/start/<build-id>/<key>.rsi` (mode `0644`, inside mode `0755`
/// directories), used by `scripts/rt-home-db.sh` and `scripts/dist.sh` under
/// `ROBIGO_START_IMAGE=1 ROBIGO_START_IMAGE_WRITE_TREE=1`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_tree_at_boundary(
    boundary: Boundary,
    cx: &mut Cx,
    cfg: &Config,
    home: &Path,
    numeric: NumericPolicy,
    engine: Engine,
    no_echo: bool,
    quiet: bool,
    interactive: bool,
    loc_utf8: bool,
    loc_names: &robigo_rtcore::clib::LocaleNames,
) -> Result<(), String> {
    if !is_single_threaded() {
        return Err("start-image write-tree: process is not single-threaded".into());
    }
    crate::can_snapshot(cx).map_err(|e| format!("start-image write-tree: cannot snapshot: {e}"))?;
    let record = cx
        .start_inputs()
        .and_then(|i| i.snapshot_record())
        .ok_or_else(|| "start-image write-tree: start-inputs recording not active".to_string())?;
    if record.blocked() {
        return Err("start-image write-tree: start inputs contain a blocking volatile entry".into());
    }
    let (loc, _) = resolve_tree_location(
        boundary,
        cfg,
        home,
        numeric,
        engine,
        no_echo,
        quiet,
        interactive,
        loc_utf8,
        loc_names,
        true,
    )
    .ok_or_else(|| format!("start-image write-tree: cannot prepare {}", tree_cache_root(home).display()))?;
    let manifest = encode_manifest(boundary, &record);

    // SAFETY: flush C stdio before fork.
    unsafe { libc::fflush(std::ptr::null_mut()) };
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();

    // Re-check thread count immediately before forking to narrow the TOCTOU
    // window (same pattern as `capture_forked`).
    if !is_single_threaded() {
        return Err("start-image write-tree: thread appeared before fork".into());
    }
    // Fork a synchronous child so freezing/collecting for the image does not
    // disturb the parent's remaining startup tail.
    // SAFETY: single-threaded re-verified immediately above.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err("start-image write-tree: fork() failed".into());
    }
    if pid == 0 {
        let res = serialize_boundary1(cx, &loc.spec, &manifest, true)
            .and_then(|bytes| publish_tree_image(&loc.path, &bytes).map_err(|e| format!("publish failed: {e}")));
        let ok = match res {
            Ok(()) => {
                if debug_enabled() {
                    eprintln!("robigo start-image: wrote tree {}", loc.path.display());
                    let _ = std::io::stderr().flush();
                }
                true
            }
            Err(e) => {
                eprintln!("robigo: start-image write-tree failed: {e}");
                let _ = std::io::stderr().flush();
                false
            }
        };
        // SAFETY: child exits immediately without running parent destructors.
        unsafe { libc::_exit(if ok { 0 } else { 1 }) };
    }
    let mut status: libc::c_int = 0;
    let mut waited = false;
    // SAFETY: waiting for our direct child PID.
    unsafe {
        loop {
            let rc = libc::waitpid(pid, &raw mut status, 0);
            if rc >= 0 {
                waited = true;
                break;
            }
            if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                break;
            }
        }
    }
    if !waited {
        return Err("start-image write-tree: writer child waitpid failed".into());
    }
    if libc::WIFSIGNALED(status) {
        return Err(format!("start-image write-tree: writer child killed by signal {}", libc::WTERMSIG(status)));
    }
    if !libc::WIFEXITED(status) || libc::WEXITSTATUS(status) != 0 {
        return Err(format!("start-image write-tree: writer child failed (exit {})", libc::WEXITSTATUS(status)));
    }
    Ok(())
}

/// Serialize `cx`'s current boundary-1 state into heap-image bytes.
/// When `freeze_in_child` is true (called only inside a forked writer child),
/// runs a pre-freeze collection, captures `DllSnapshot` + `RebuiltAdmit`,
/// detaches `SymbolEptrs` so its rebuilt weakrefs are not frozen into
/// `Core::frozen`, freezes the boot heap, collects, and writes the image.
#[cold]
#[inline(never)]
fn serialize_boundary1(cx: &mut Cx, spec: &Spec, manifest: &[u8], freeze_in_child: bool) -> Result<Vec<u8>, String> {
    crate::can_snapshot(cx).map_err(|e| format!("cannot snapshot: {e}"))?;
    if freeze_in_child {
        cx.collect();
        robigo_rt::fin::run_pending_finalizers(cx);
        cx.collect();
    }
    let (dlls, admit, exclude_globals) =
        rdynload::prepare_snapshot(cx).map_err(|e| format!("rdynload snapshot refused: {e}"))?;
    if freeze_in_child {
        rdynload::detach_symbol_eptrs_for_child(cx);
        let late = robigo_heap::env_bool_default_on("ROBIGO_GC_LATE_FREEZE", "the late freeze on");
        if late {
            cx.enable_late_freeze();
        }
        cx.freeze_boot_heap();
        cx.collect();
    }
    let tcache = robigo_rt::snapshot_tcache_registry().ok_or_else(|| "tcache registry lock poisoned".to_string())?;
    let extra = ExtraPayload { dlls, tcache };
    cx.snapshot_image(spec, &admit, &exclude_globals, manifest, |_cx, enc| {
        extra.persist_encode(enc);
    })
    .map_err(|e| format!("isolate snapshot refused: {e}"))
}

/// Capture the boundary-1 start image in a forked child process while the
/// parent continues immediately. Silently skips if not single-threaded,
/// not snapshottable, or cache directory is unavailable/untrusted.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn capture_forked(
    boundary: Boundary,
    cx: &mut Cx,
    cfg: &Config,
    home: &Path,
    numeric: NumericPolicy,
    engine: Engine,
    no_echo: bool,
    quiet: bool,
    interactive: bool,
    loc_utf8: bool,
    loc_names: &robigo_rtcore::clib::LocaleNames,
) {
    #[allow(clippy::disallowed_methods)] // inputs: opt-in start-image capture diagnostic, not an R start input
    let debug = std::env::var_os("ROBIGO_START_IMAGE_DEBUG").is_some_and(|v| v == "1");
    if let Err(reason) = crate::can_snapshot(cx) {
        if debug {
            eprintln!("robigo start-image: capture skipped ({reason})");
        }
        return;
    }
    if cx.start_inputs().is_none_or(|i| !i.records()) {
        if debug {
            eprintln!("robigo start-image: capture skipped (start-inputs recording not active)");
        }
        return;
    }
    // Flush C stdio streams before forking so buffered output is not duplicated.
    // SAFETY: `fflush(NULL)` flushes all open C stdio output streams.
    unsafe { libc::fflush(std::ptr::null_mut()) };
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();

    // Check thread count once immediately before forking (single `/proc/self/status`
    // read, minimizing both the TOCTOU window and cold-miss syscall/Ir overhead).
    if !is_single_threaded() {
        if debug {
            eprintln!("robigo start-image: capture skipped (process is not single-threaded)");
        }
        return;
    }
    // Double-fork so the parent reaps the short-lived intermediate child
    // immediately (leaving zero zombies for the session) while the detached
    // grandchild writes the image and calls `_exit(0)`.
    // SAFETY: verified single-threaded above (`Threads: 1`), and `robigo-heap`
    // registered `pthread_atfork` handlers for its locks.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return;
    }
    if pid > 0 {
        let mut status: libc::c_int = 0;
        // SAFETY: reaping our immediate intermediate child PID.
        unsafe {
            while libc::waitpid(pid, &raw mut status, 0) < 0 {
                if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                    break;
                }
            }
        }
        return;
    }

    // ---- intermediate child ----
    // Detach standard fds BEFORE forking the grandchild so that once `waitpid`
    // returns in the parent, no background process still holds the caller's
    // stdout/stderr pipes open (preventing `subprocess.run(..., stdout=PIPE)`
    // or shell command substitutions from waiting for the grandchild). Keep
    // stderr attached when `ROBIGO_START_IMAGE_DEBUG=1` for diagnostics.
    // SAFETY: `/dev/null` is a valid C string; `dup2` replaces inherited stdio
    // descriptors in the child before spawning the detached writer grandchild.
    unsafe {
        #[allow(clippy::disallowed_methods)] // inputs: detaching stdio in forked start-image writer child
        let devnull = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
        if devnull >= 0 {
            let _ = libc::dup2(devnull, libc::STDIN_FILENO);
            let _ = libc::dup2(devnull, libc::STDOUT_FILENO);
            if !debug {
                let _ = libc::dup2(devnull, libc::STDERR_FILENO);
            }
            if devnull > libc::STDERR_FILENO {
                let _ = libc::close(devnull);
            }
        } else {
            let _ = libc::close(libc::STDIN_FILENO);
            let _ = libc::close(libc::STDOUT_FILENO);
            if !debug {
                let _ = libc::close(libc::STDERR_FILENO);
            }
        }
    }

    // SAFETY: fork detached grandchild writer and exit immediately without
    // running parent destructors.
    let gpid = unsafe { libc::fork() };
    if gpid != 0 {
        // SAFETY: intermediate child terminates immediately.
        unsafe { libc::_exit(0) };
    }

    // ---- detached writer grandchild ----
    // Do all manifest formatting, cache directory/key setup, freezing,
    // serialization, publish, and pruning in the grandchild so the parent pays
    // minimal cold-miss overhead.
    match cx.start_inputs().and_then(|i| i.snapshot_record()) {
        None => {
            if debug {
                eprintln!("robigo start-image: capture skipped (no start-inputs record)");
            }
        }
        Some(record) if record.blocked() => {
            if debug {
                eprintln!("robigo start-image: capture skipped (start inputs contain blocking volatile entry)");
            }
        }
        Some(record) => {
            match resolve_location(
                boundary,
                cfg,
                home,
                numeric,
                engine,
                no_echo,
                quiet,
                interactive,
                loc_utf8,
                loc_names,
                true,
            ) {
                None => {
                    if debug {
                        eprintln!("robigo start-image: capture skipped (untrusted or unavailable cache directory)");
                    }
                }
                Some(loc) => {
                    let manifest = encode_manifest(boundary, &record);
                    match serialize_boundary1(cx, &loc.spec, &manifest, true) {
                        Ok(bytes) => match robigo_heap::image::publish(&loc.path, &bytes) {
                            Ok(()) => {
                                prune_other_build_ids(&loc.root, &loc.build_hex);
                                if debug {
                                    eprintln!("robigo start-image: wrote {}", loc.path.display());
                                }
                            }
                            Err(e) if debug => {
                                eprintln!("robigo start-image: publish failed at {}: {e}", loc.path.display());
                            }
                            Err(_) => {}
                        },
                        Err(e) if debug => {
                            eprintln!("robigo start-image: serialize failed: {e}");
                        }
                        Err(_) => {}
                    }
                }
            }
        }
    }
    if debug {
        let _ = std::io::stderr().flush();
    }
    // SAFETY: grandchild terminates immediately without running `atexit`/destructors
    // (preserving the parent's `R_TempDir` and open handles).
    unsafe { libc::_exit(0) };
}

/// Compare two boundary-1 isolates (`fresh` vs `loaded`), returning `Ok(())`
/// if their `Persist` state, heap graph, `Dlls`, and `tcache` are structurally
/// identical, or `Err(description)` naming the first differing path.
#[cold]
#[inline(never)]
pub(crate) fn compare_boundary1_isolates(fresh: &Cx, loaded: &Cx) -> Result<(), String> {
    let excl_a = rdynload::rebuilt_global_indices(fresh);
    let excl_b = rdynload::rebuilt_global_indices(loaded);
    if let Some(diff) = robigo_rtcore::diff_isolates(fresh, loaded, &excl_a, &excl_b, &|a, b| {
        rdynload::extptr_logical_eq(fresh, a, loaded, b)
    }) {
        return Err(diff);
    }
    // Verify rebuilt DLL tables and built-in C-callables match logically.
    let dlls_a = rdynload::loaded_dlls(fresh);
    let dlls_b = rdynload::loaded_dlls(loaded);
    if dlls_a.len() != dlls_b.len() {
        return Err(format!("rtapi.dlls.len: {} vs {}", dlls_a.len(), dlls_b.len()));
    }
    for (i, (a, b)) in dlls_a.iter().zip(dlls_b.iter()).enumerate() {
        if a.0 != b.0 || a.1 != b.1 {
            return Err(format!("rtapi.dlls[{i}]: {a:?} vs {b:?}"));
        }
    }
    let cc_a = rdynload::ccallable_names(fresh);
    let cc_b = rdynload::ccallable_names(loaded);
    if cc_a != cc_b {
        return Err(format!("rtapi.ccallables: {cc_a:?} vs {cc_b:?}"));
    }
    Ok(())
}

/// Run `ROBIGO_START_IMAGE=verify` at boundary 1: load the cached image (or
/// capture one first) into a second isolate and structurally compare it against
/// the freshly booted `cx`, returning `Err` naming the first differing path on
/// any mismatch.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_at_boundary(
    boundary: Boundary,
    cx: &mut Cx,
    cfg: &Config,
    home: &Path,
    numeric: NumericPolicy,
    engine: Engine,
    no_echo: bool,
    quiet: bool,
    interactive: bool,
    command_args: Option<&[Vec<u8>]>,
    loc_utf8: bool,
    loc_names: &robigo_rtcore::clib::LocaleNames,
) -> Result<(), String> {
    crate::can_snapshot(cx).map_err(|e| format!("start-image verify: cannot snapshot: {e}"))?;
    let record = cx
        .start_inputs()
        .and_then(|i| i.snapshot_record())
        .ok_or_else(|| "start-image verify: start-inputs recording not active".to_string())?;
    if record.blocked() {
        return Err("start-image verify: start inputs contain a blocking volatile entry".into());
    }
    let manifest = encode_manifest(boundary, &record);

    // Prefer an existing cached image when present and valid; otherwise write
    // one (via a forked child when single-threaded so `cx` stays untouched, or
    // directly in memory when multi-threaded in tests).
    let maybe_loc =
        resolve_location(boundary, cfg, home, numeric, engine, no_echo, quiet, interactive, loc_utf8, loc_names, true);

    let loaded = if let Some(ref loc) = maybe_loc {
        // SAFETY: `loc.path` is in the user-owned 0700 cache directory and
        // authenticated by `loc.spec.key`.
        match unsafe {
            robigo_heap::image::load_checked(&loc.path, &loc.spec, |meta| {
                accept_authenticated_meta(boundary, meta, &cfg.received_env, &cfg.given, None)
            })
        } {
            Ok(l) => l,
            Err(_) => {
                if is_single_threaded() {
                    // Fork a child to freeze/collect/publish so the parent's
                    // fresh isolate stays completely untouched for comparison.
                    // SAFETY: `fflush(NULL)` before fork.
                    unsafe { libc::fflush(std::ptr::null_mut()) };
                    let _ = std::io::stdout().flush();
                    let _ = std::io::stderr().flush();
                    // SAFETY: verified single-threaded above.
                    let pid = unsafe { libc::fork() };
                    if pid == 0 {
                        let res = serialize_boundary1(cx, &loc.spec, &manifest, true).and_then(|b| {
                            robigo_heap::image::publish(&loc.path, &b).map_err(|e| format!("publish failed: {e}"))
                        });
                        let ok = match res {
                            Ok(()) => {
                                prune_other_build_ids(&loc.root, &loc.build_hex);
                                true
                            }
                            Err(e) => {
                                eprintln!("robigo: start-image verify child capture failed: {e}");
                                let _ = std::io::stderr().flush();
                                false
                            }
                        };
                        // SAFETY: child exits immediately.
                        unsafe { libc::_exit(if ok { 0 } else { 1 }) };
                    } else if pid > 0 {
                        let mut status: libc::c_int = 0;
                        let mut waited = false;
                        // SAFETY: waiting for our direct child PID.
                        unsafe {
                            loop {
                                let rc = libc::waitpid(pid, &raw mut status, 0);
                                if rc >= 0 {
                                    waited = true;
                                    break;
                                }
                                if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                                    break;
                                }
                            }
                        }
                        if !waited {
                            return Err("start-image verify: waitpid failed for capture child".into());
                        }
                        if !libc::WIFEXITED(status) || libc::WEXITSTATUS(status) != 0 {
                            return Err(format!(
                                "start-image verify: capture child failed (status {status}; see stderr above)"
                            ));
                        }
                        // SAFETY: file just published by our own child with `loc.spec.key`.
                        unsafe {
                            robigo_heap::image::load_checked(&loc.path, &loc.spec, |meta| {
                                accept_authenticated_meta(boundary, meta, &cfg.received_env, &cfg.given, None)
                            })
                        }
                        .map_err(|m| format!("start-image verify: failed to load newly written image: {m}"))?
                    } else {
                        let bytes = serialize_boundary1(cx, &loc.spec, &manifest, false)?;
                        // SAFETY: `bytes` just serialized by this process.
                        unsafe {
                            robigo_heap::image::load_bytes_checked(&bytes, &loc.spec, |meta| {
                                accept_authenticated_meta(boundary, meta, &cfg.received_env, &cfg.given, None)
                            })
                        }
                        .map_err(|m| format!("start-image verify: failed to load in-memory image: {m}"))?
                    }
                } else {
                    let bytes = serialize_boundary1(cx, &loc.spec, &manifest, false)?;
                    // SAFETY: `bytes` just serialized by this process.
                    unsafe {
                        robigo_heap::image::load_bytes_checked(&bytes, &loc.spec, |meta| {
                            accept_authenticated_meta(boundary, meta, &cfg.received_env, &cfg.given, None)
                        })
                    }
                    .map_err(|m| format!("start-image verify: failed to load in-memory image: {m}"))?
                }
            }
        }
    } else {
        // Untrusted/unwritable cache dir: verify in memory with an ephemeral key.
        let mut key = [0u8; 16];
        let _ = fill_random(&mut key);
        let spec = Spec::new(build_id_bytes(&cfg.build_id), key, numeric);
        let bytes = serialize_boundary1(cx, &spec, &manifest, false)?;
        // SAFETY: `bytes` just serialized by this process.
        unsafe {
            robigo_heap::image::load_bytes_checked(&bytes, &spec, |meta| {
                accept_authenticated_meta(boundary, meta, &cfg.received_env, &cfg.given, None)
            })
        }
        .map_err(|m| format!("start-image verify: failed to load in-memory image: {m}"))?
    };

    let verify_path = maybe_loc.as_ref().map(|l| l.path.as_path()).unwrap_or_else(|| Path::new("<memory>"));
    let mut sigbus = SigbusScope::activate(loaded.report.mapped_range, verify_path);
    let (mut iso_loaded, _) =
        restore_isolate_from_loaded(loaded).map_err(|e| format!("start-image verify: restore failed: {e}"))?;
    if sigbus.disarm() {
        iso_loaded.cx().set_ext(SigbusGuardExt(true));
    }
    {
        let lcx = iso_loaded.cx();
        lcx.set_startup_locale_names(loc_names.clone());
        lcx.set_no_echo(no_echo);
        lcx.set_quiet(quiet);
        if let Some(args) = command_args {
            robigo_rtbuiltins::sysutils::set_command_args(lcx, args.to_vec());
        }
        robigo_rtbuiltins::sysutils::set_interactive(lcx, interactive);
    }

    compare_boundary1_isolates(cx, iso_loaded.cx()).map_err(|m| format!("start-image verify mismatch: {m}"))?;

    // Also exercise the read-only tree-cache load + `Now::with_tree_roots`
    // comparison path whenever a trusted tree image exists for this start, so
    // `ROBIGO_START_IMAGE=verify` covers both user-cache and tree-cache loads.
    if let Some((tree_loc, home_uid)) = resolve_tree_location(
        boundary,
        cfg,
        home,
        numeric,
        engine,
        no_echo,
        quiet,
        interactive,
        loc_utf8,
        loc_names,
        false,
    ) && is_trusted_tree_file(&tree_loc.path, home_uid)
    {
        let roots = tree_roots_for_compare(home);
        // SAFETY: `<R_HOME>`, `<R_HOME>-cache`, `start`, `<build_hex>`, and
        // `tree_loc.path` passed non-symlink / trusted-owner / non-writable
        // checks above; `tree_loc.spec.key` checks integrity and domain binding.
        if let Ok(tree_loaded) = unsafe {
            robigo_heap::image::load_checked(&tree_loc.path, &tree_loc.spec, |meta| {
                accept_authenticated_meta(boundary, meta, &cfg.received_env, &cfg.given, Some(&roots))
            })
        } {
            let mut tree_sigbus = SigbusScope::activate(tree_loaded.report.mapped_range, &tree_loc.path);
            let (mut iso_tree, _) = restore_isolate_from_loaded(tree_loaded)
                .map_err(|e| format!("start-image verify (tree): restore failed: {e}"))?;
            if tree_sigbus.disarm() {
                iso_tree.cx().set_ext(SigbusGuardExt(true));
            }
            {
                let tcx = iso_tree.cx();
                tcx.set_startup_locale_names(loc_names.clone());
                tcx.set_no_echo(no_echo);
                tcx.set_quiet(quiet);
                if let Some(args) = command_args {
                    robigo_rtbuiltins::sysutils::set_command_args(tcx, args.to_vec());
                }
                robigo_rtbuiltins::sysutils::set_interactive(tcx, interactive);
            }
            compare_boundary1_isolates(cx, iso_tree.cx())
                .map_err(|m| format!("start-image verify (tree) mismatch: {m}"))?;
        }
    }
    Ok(())
}

/// Public in-process helper for integration tests: snapshot `cx` at boundary 1
/// (in-memory), restore into a fresh `OwnedIsolate`, and run
/// [`compare_boundary1_isolates`], optionally running `mutate_loaded` on the
/// restored isolate before diffing (to test that `verify` catches mismatches).
pub fn verify_round_trip_for_test(cx: &mut Cx, mutate_loaded: impl FnOnce(&mut Cx)) -> Result<(), String> {
    let spec = Spec::new(build_id_bytes("test"), [0x42; 16], cx.numeric_policy());
    let bytes = serialize_boundary1(cx, &spec, b"", false)?;
    // SAFETY: `bytes` just serialized by this process.
    let loaded = unsafe { robigo_heap::image::load_bytes_checked(&bytes, &spec, |_| true) }
        .map_err(|m| format!("load failed: {m}"))?;
    let (mut iso_loaded, _) = restore_isolate_from_loaded(loaded).map_err(|e| format!("restore failed: {e}"))?;
    mutate_loaded(iso_loaded.cx());
    compare_boundary1_isolates(cx, iso_loaded.cx()).map_err(|m| format!("mismatch: {m}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct CleanDir(PathBuf);
    impl Drop for CleanDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn tree_trust_checks_reject_symlinks_and_writable_components_without_chmodding_targets() {
        let base = std::env::temp_dir().join(format!("robigo-tree-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let _clean = CleanDir(base.clone());

        let home = base.join("rhome");
        let cache = base.join("rhome-cache");
        let start = cache.join("start");
        let build_hex = "a".repeat(64);
        let build_dir = start.join(&build_hex);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Happy path: create=true creates 0755 dirs and validates every component.
        let (dir, home_uid) = ensure_tree_cache_dirs(&home, &start, &build_hex, true).expect("trusted tree dirs");
        assert_eq!(dir, build_dir);
        assert!(ensure_tree_cache_dirs(&home, &start, &build_hex, false).is_some());

        // Regular 0644 file passes; group/world-writable or symlink file rejected.
        let rsi = build_dir.join("img.rsi");
        std::fs::write(&rsi, b"x").unwrap();
        std::fs::set_permissions(&rsi, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(is_trusted_tree_file(&rsi, home_uid));
        std::fs::set_permissions(&rsi, std::fs::Permissions::from_mode(0o664)).unwrap();
        assert!(!is_trusted_tree_file(&rsi, home_uid));
        let rsi_link = build_dir.join("link.rsi");
        symlink(&rsi, &rsi_link).unwrap();
        assert!(!is_trusted_tree_file(&rsi_link, home_uid));

        // Group-writable `<R_HOME>-cache` rejects the entire tree path.
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(ensure_tree_cache_dirs(&home, &start, &build_hex, false).is_none());
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ensure_tree_cache_dirs(&home, &start, &build_hex, false).is_some());

        // Planted symlink at `<R_HOME>-cache/start` must be rejected WITHOUT chmodding its target!
        let victim = base.join("victim");
        std::fs::create_dir_all(&victim).unwrap();
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&start).unwrap();
        symlink(&victim, &start).unwrap();
        assert!(ensure_tree_cache_dirs(&home, &start, &build_hex, true).is_none());
        assert_eq!(
            std::fs::symlink_metadata(&victim).unwrap().mode() & 0o777,
            0o700,
            "create=true must never chmod through a planted symlink"
        );
    }
}
