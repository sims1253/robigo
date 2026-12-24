#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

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
    // `R CMD`'s forwarded `--numeric=` (cli.rs's NUMERIC_OPTION_VAR)
    "ROBIGO_NUMERIC_OPTION",
];

pub const MODE_VARS: &[&str] = &[
    "R_GCTORTURE",
    "R_GCTORTURE_WAIT",
    "ROBIGO_GCTORTURE",
    "ROBIGO_TORTURE_AFTER_START",
    "ROBIGO_TORTURE_BUDGET",
    "ROBIGO_RETRY_TORTURE",
    "ROBIGO_REQUIRE_RETRY_TORTURE",
    "ROBIGO_GC_MOVE",
    "ROBIGO_GC_STATS",
    "ROBIGO_GC_PIN_REPORT",
    "ROBIGO_GC_FREEZE",
    "ROBIGO_GC_FREEZE_CHECK",
    "ROBIGO_GC_FREEZE_CHECK_REPORT",
    "ROBIGO_GC_LATE_FREEZE",
    "ROBIGO_FAIL_ALLOC_AT",
    "ROBIGO_NO_INPLACE",
    "ROBIGO_MATERIALIZE",
    "ROBIGO_FRAME_QUARANTINE",
    "ROBIGO_POISON_DEAD",
];

pub fn without_modes(cmd: &mut Command) -> &mut Command {
    for v in MODE_VARS {
        cmd.env_remove(v);
    }
    cmd
}

pub fn command_for(bin: &Path) -> Command {
    command_in(bin, &ensure_db_tree(bin))
}

pub fn command_in(bin: &Path, checkout: &Path) -> Command {
    let home = private_home();
    let mut cmd = Command::new(bin);
    cmd.env("ROBIGO_RT_CHECKOUT", checkout).env("HOME", home);
    for v in USER_VARS {
        cmd.env_remove(v);
    }
    if std::env::var_os("ROBIGO_RSRC").is_none() && std::env::var_os("ROBIGO_RESEARCH_CACHE").is_none() {
        if let Some(h) = std::env::var_os("HOME") {
            cmd.env("ROBIGO_RESEARCH_CACHE", Path::new(&h).join(".cache/robigo-research"));
        }
    }
    cmd
}

pub fn private_home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        // (cargo's `<name>-<hash>`: the name alone, which builds keep)
        let name = std::env::current_exe()
            .ok()
            .and_then(|e| e.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .map(|s| match s.rsplit_once('-') {
                Some((n, h)) if h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()) => n.to_string(),
                _ => s,
            })
            .unwrap_or_else(|| "test".into());
        home_in(&std::env::temp_dir(), &format!("robigo-rt-test-home-{name}"))
    })
}

pub fn home_in(tmp: &Path, prefix: &str) -> PathBuf {
    try_unique_dir(tmp, prefix).unwrap_or_else(|_| unique_dir(Path::new(env!("CARGO_TARGET_TMPDIR")), prefix))
}

pub fn unique_dir(parent: &Path, prefix: &str) -> PathBuf {
    try_unique_dir(parent, prefix).unwrap_or_else(|e| panic!("making a directory in {}: {e}", parent.display()))
}

pub fn try_unique_dir(parent: &Path, prefix: &str) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let parent = std::path::absolute(parent)?;
    let pid = std::process::id();
    for n in 0u32.. {
        let d = parent.join(format!("{prefix}-{pid}-{n}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&d) {
            Ok(()) => {
                std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))?;
                return Ok(d);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

pub fn shell_word(s: &str) -> String {
    let plain = !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+,:@%=".contains(&b));
    if plain { s.to_string() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

pub fn rt_command() -> Command {
    command_for(Path::new(env!("CARGO_BIN_EXE_robigo-rt")))
}

pub fn ensure_db_tree(bin: &Path) -> PathBuf {
    static DONE: Mutex<Option<HashMap<PathBuf, Result<PathBuf, String>>>> = Mutex::new(None);
    let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
    let r = done.get_or_insert_with(HashMap::new).entry(bin.to_path_buf()).or_insert_with(|| make(bin));
    match r {
        Ok(dir) => dir.clone(),
        Err(e) => panic!("{e}"),
    }
}

pub fn cc_is_path(v: &std::ffi::OsStr) -> bool {
    v.as_encoded_bytes().contains(&b'/')
}

fn make(bin: &Path) -> Result<PathBuf, String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = "scripts/rt-test-tree.sh";
    let mut cmd = Command::new(root.join(script));
    cmd.arg("--robigo-rt").arg(bin).current_dir(&root);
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
    if let Some(cc) = std::env::var_os("CC").filter(|c| cc_is_path(c)) {
        cmd.env("CC", std::path::absolute(&cc).map_err(|e| format!("CC: {e}"))?);
    }
    let o = cmd.output().map_err(|e| format!("running {script}: {e}"))?;
    if !o.status.success() {
        let err = String::from_utf8_lossy(&o.stderr);
        let tail: String = err.chars().rev().take(2000).collect::<Vec<_>>().into_iter().rev().collect();
        return Err(format!(
            "{script} failed ({}): the database tree for {} could not be made (run `{script} --robigo-rt {}` \
             to see why)\n{tail}",
            o.status,
            bin.display(),
            shell_word(&bin.to_string_lossy())
        ));
    }
    let dir = String::from_utf8_lossy(&o.stdout).lines().last().unwrap_or_default().to_string();
    if dir.is_empty() {
        return Err(format!("{script} --robigo-rt {} printed no directory", bin.display()));
    }
    Ok(PathBuf::from(dir))
}
