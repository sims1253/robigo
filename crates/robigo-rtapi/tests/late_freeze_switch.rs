//! `ROBIGO_GC_LATE_FREEZE` is read as `ROBIGO_GC_FREEZE` is: unset, empty or
//! `1` turns the late freeze on, `0` turns it off, and anything else stops
//! the start with its message, so a typo never leaves it on unseen (a
//! measurement with it off would then measure it on).

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#[path = "common/db_tree.rs"]
mod db_tree;

fn start(value: &str) -> std::process::Output {
    let mut cmd = db_tree::rt_command();
    db_tree::without_modes(&mut cmd);
    cmd.args(["-e", "cat(1L, '\\n')"])
        .env("ROBIGO_GC_LATE_FREEZE", value)
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("R_DEFAULT_PACKAGES", "NULL");
    cmd.output().expect("run robigo-rt")
}

#[test]
fn the_late_freeze_switch_takes_1_or_0_and_refuses_anything_else() {
    for v in ["", "1", "0"] {
        let o = start(v);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success(), "ROBIGO_GC_LATE_FREEZE={v:?}: {err}");
        assert_eq!(String::from_utf8_lossy(&o.stdout), "1 \n", "ROBIGO_GC_LATE_FREEZE={v:?}");
    }
    for v in ["off", "false", "0 ", "2"] {
        let o = start(v);
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success(), "ROBIGO_GC_LATE_FREEZE={v:?} started: {err}");
        assert!(
            err.contains(&format!("ROBIGO_GC_LATE_FREEZE is 1 (the late freeze on) or 0, not {v:?}")),
            "ROBIGO_GC_LATE_FREEZE={v:?}: {err}"
        );
    }
}
