#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

pub fn robigo_bin() -> PathBuf {
    std::env::var_os("ROBIGO_CONF_BIN").map_or_else(|| env!("CARGO_BIN_EXE_robigo").into(), PathBuf::from)
}

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// Ensure a database tree (`rt-home-db`) exists for `bin` via
/// `scripts/rt-test-tree.sh --robigo-rt <bin>`, cached once per binary path in
/// this test process. Returns the checkout-shaped directory to pass as
/// `ROBIGO_RT_CHECKOUT`.
pub fn ensure_db_tree(bin: &Path) -> PathBuf {
    static TREES: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();
    let key = bin.canonicalize().unwrap_or_else(|_| bin.to_path_buf());
    let mut map = TREES.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
    if let Some(p) = map.get(&key) {
        return p.clone();
    }
    let root = root();
    let mut cmd = Command::new(root.join("scripts/rt-test-tree.sh"));
    cmd.arg("--robigo-rt").arg(&key).current_dir(&root);
    for (k, _) in std::env::vars_os() {
        let k = k.to_string_lossy();
        if (k.starts_with("ROBIGO_") && k != "ROBIGO_RESEARCH_CACHE") || k.starts_with("R_GCTORTURE") {
            cmd.env_remove(&*k);
        }
    }
    for v in [
        "R_HOME",
        "R_ENVIRON",
        "R_ENVIRON_USER",
        "R_PROFILE",
        "R_PROFILE_USER",
        "R_LIBS",
        "R_LIBS_USER",
        "R_LIBS_SITE",
        "R_DEFAULT_PACKAGES",
    ] {
        cmd.env_remove(v);
    }
    let out = cmd.output().expect("run scripts/rt-test-tree.sh");
    assert!(
        out.status.success(),
        "scripts/rt-test-tree.sh --robigo-rt {} failed ({}):\n{}",
        key.display(),
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let tree = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    map.insert(key, tree.clone());
    tree
}

/// `Command::new(bin)` configured with `ROBIGO_RT_CHECKOUT` pointing at
/// `bin`'s database tree and `R_HOME` removed.
pub fn command(bin: &Path) -> Command {
    let checkout = ensure_db_tree(bin);
    let mut cmd = Command::new(bin);
    cmd.env("ROBIGO_RT_CHECKOUT", checkout).env_remove("R_HOME");
    cmd
}
