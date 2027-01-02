#![allow(dead_code)]

#[path = "../../../robigo-rtapi/tests/common/db_tree.rs"]
mod db_tree;

#[allow(unused_imports)]
pub use db_tree::{ensure_db_tree, isolate};

use std::path::{Path, PathBuf};
use std::process::Command;

pub fn robigo_bin() -> PathBuf {
    std::env::var_os("ROBIGO_CONF_BIN").map_or_else(|| env!("CARGO_BIN_EXE_robigo").into(), PathBuf::from)
}

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

pub fn command(bin: &Path) -> Command {
    db_tree::command_for(bin)
}
