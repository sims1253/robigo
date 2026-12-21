#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

/// User start-up variables stripped from test spawns so developer dotfiles
/// (`~/.Rprofile`, `R_LIBS_USER`, etc.) never leak into test runs.
/// Mirrors `crates/robigo-rtapi/tests/common/db_tree.rs`.
pub const USER_VARS: &[&str] = &[
    "R_HOME",
    "R_ENVIRON",
    "R_ENVIRON_USER",
    "R_PROFILE",
    "R_PROFILE_USER",
    "R_LIBS",
    "R_LIBS_USER",
    "R_LIBS_SITE",
    "R_DEFAULT_PACKAGES",
    "R_HISTFILE",
    "R_HISTSIZE",
    "R_KEEP_PKG_SOURCE",
    "R_DEFAULT_SAVE_VERSION",
    "R_DEFAULT_SERIALIZE_VERSION",
    "R_TRANSLATIONS",
    "R_BATCH",
    "R_TESTS",
];

pub fn robigo_bin() -> PathBuf {
    std::env::var_os("ROBIGO_CONF_BIN").map_or_else(|| env!("CARGO_BIN_EXE_robigo").into(), PathBuf::from)
}

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn private_home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let name = std::env::current_exe()
            .ok()
            .and_then(|e| e.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .map(|s| match s.rsplit_once('-') {
                Some((n, h)) if h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()) => n.to_string(),
                _ => s,
            })
            .unwrap_or_else(|| "test".into());
        let prefix = format!("robigo-cli-test-home-{name}");
        try_unique_dir(&std::env::temp_dir(), &prefix).unwrap_or_else(|_| {
            try_unique_dir(Path::new(env!("CARGO_TARGET_TMPDIR")), &prefix)
                .unwrap_or_else(|e| panic!("making the private test home in {}: {e}", env!("CARGO_TARGET_TMPDIR")))
        })
    })
}

fn try_unique_dir(parent: &Path, prefix: &str) -> std::io::Result<PathBuf> {
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let parent = std::path::absolute(parent)?;
    let pid = std::process::id();
    for n in 0u32.. {
        let d = parent.join(format!("{prefix}-{pid}-{n}"));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        match builder.create(&d) {
            Ok(()) => {
                #[cfg(unix)]
                std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))?;
                return Ok(d);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// Ensure a database tree (`rt-home-db`) exists for `bin` via
/// `scripts/rt-test-tree.sh --robigo-rt <bin>`, cached once per binary path in
/// this test process. Returns the checkout-shaped directory to pass as
/// `ROBIGO_RT_CHECKOUT`.
///
/// When `ROBIGO_RT_PREBUILT_TREE=1` is set (used by cross-target runners such
/// as `wasm32-wasip1` under Wasmtime that boot from a host-built `rt-home-db`),
/// reuses `ROBIGO_RT_CHECKOUT` (or the repository root) directly once its
/// `base.rdb` is verified present.
pub fn ensure_db_tree(bin: &Path) -> PathBuf {
    if std::env::var_os("ROBIGO_RT_PREBUILT_TREE").is_some_and(|v| v == "1") {
        let dir = std::env::var_os("ROBIGO_RT_CHECKOUT").map(PathBuf::from).unwrap_or_else(root);
        let base_rdb = dir.join(".robigo/rt-home-db/library/base/R/base.rdb");
        assert!(
            base_rdb.is_file(),
            "ROBIGO_RT_PREBUILT_TREE=1: missing prebuilt database tree at {}",
            base_rdb.display()
        );
        return dir;
    }
    static TREES: Mutex<Option<HashMap<PathBuf, Result<PathBuf, String>>>> = Mutex::new(None);
    let key = bin.canonicalize().unwrap_or_else(|_| bin.to_path_buf());
    let mut done = TREES.lock().unwrap_or_else(|e| e.into_inner());
    let r = done.get_or_insert_with(HashMap::new).entry(key.clone()).or_insert_with(|| make_db_tree(&key));
    match r {
        Ok(dir) => dir.clone(),
        Err(e) => panic!("{e}"),
    }
}

fn make_db_tree(key: &Path) -> Result<PathBuf, String> {
    let root = root();
    let script = "scripts/rt-test-tree.sh";
    let mut cmd = Command::new(root.join(script));
    cmd.arg("--robigo-rt").arg(key).current_dir(&root);
    for (k, _) in std::env::vars_os() {
        let b = k.as_encoded_bytes();
        if (b.starts_with(b"ROBIGO_") && b != b"ROBIGO_RESEARCH_CACHE") || b.starts_with(b"R_GCTORTURE") {
            cmd.env_remove(&k);
        }
    }
    for v in USER_VARS {
        cmd.env_remove(v);
    }
    if let Some(c) = std::env::var_os("ROBIGO_RESEARCH_CACHE").filter(|c| !c.is_empty()) {
        let c = std::path::absolute(&c).map_err(|e| format!("ROBIGO_RESEARCH_CACHE: {e}"))?;
        cmd.env("ROBIGO_RESEARCH_CACHE", c);
    }
    if let Some(cc) = std::env::var_os("CC").filter(|c| c.as_encoded_bytes().contains(&b'/')) {
        cmd.env("CC", std::path::absolute(&cc).map_err(|e| format!("CC: {e}"))?);
    }
    let out = cmd.output().map_err(|e| format!("running {script}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let tail: String = err.chars().rev().take(2000).collect::<Vec<_>>().into_iter().rev().collect();
        return Err(format!("{script} --robigo-rt {} failed ({}):\n{tail}", key.display(), out.status));
    }
    let dir = String::from_utf8_lossy(&out.stdout).lines().last().unwrap_or_default().to_string();
    if dir.is_empty() {
        return Err(format!("{script} --robigo-rt {} printed no directory", key.display()));
    }
    Ok(PathBuf::from(dir))
}

/// Apply test isolation to `cmd`: set a private `HOME`, strip caller
/// `USER_VARS`, and preserve `ROBIGO_RESEARCH_CACHE` from the caller's `HOME`
/// so GNU R's cached sources stay reachable.
pub fn isolate(cmd: &mut Command) {
    cmd.env("HOME", private_home());
    for v in USER_VARS {
        cmd.env_remove(v);
    }
    // GNU R's sources stay where the caller's HOME has them, which the
    // private HOME would hide (see rtapi's db_tree.rs::command_in).
    if std::env::var_os("ROBIGO_RSRC").is_none() && std::env::var_os("ROBIGO_RESEARCH_CACHE").is_none() {
        if let Some(h) = std::env::var_os("HOME") {
            cmd.env("ROBIGO_RESEARCH_CACHE", Path::new(&h).join(".cache/robigo-research"));
        }
    }
}

/// `Command::new(bin)` configured with `ROBIGO_RT_CHECKOUT` pointing at
/// `bin`'s database tree, a private `HOME`, and caller `USER_VARS` stripped.
pub fn command(bin: &Path) -> Command {
    let checkout = ensure_db_tree(bin);
    let mut cmd = Command::new(bin);
    isolate(&mut cmd);
    cmd.env("ROBIGO_RT_CHECKOUT", checkout);
    cmd
}
