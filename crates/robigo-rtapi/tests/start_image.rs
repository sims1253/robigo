//! Start image capture, warm load, `ROBIGO_START_IMAGE=verify`, cache trust
//! checks, invalidation, pruning, `ROBIGO_GC_MOVE` refusal, and multi-thread
//! no-fork guard (G6 stage 2, #1221).

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

#[path = "common/db_tree.rs"]
mod db_tree;

fn rt_bin() -> PathBuf {
    std::fs::canonicalize(env!("CARGO_BIN_EXE_robigo-rt")).expect("resolving robigo-rt's path")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("robigo-start-img-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("create temp dir");
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_rt(cache: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = db_tree::command_for(&rt_bin());
    db_tree::without_modes(&mut cmd);
    for v in [
        "R_HOME",
        "R_SHARE_DIR",
        "R_INCLUDE_DIR",
        "R_DOC_DIR",
        "ROBIGO_BOOT_VERBOSE",
        "ROBIGO_RT_BOOT",
        "ROBIGO_START_INPUTS",
        "ROBIGO_START_INPUTS_COMPARE",
        "ROBIGO_START_IMAGE",
        "ROBIGO_START_IMAGE_DEBUG",
        "ROBIGO_GC_MOVE",
        "R_DEFAULT_PACKAGES",
        "R_ENABLE_JIT",
        "R_ENVIRON_USER",
        "R_PROFILE_USER",
        "PAGER",
        "LANG",
        "LANGUAGE",
        "LC_ALL",
        "LC_CTYPE",
        "LC_COLLATE",
        "LC_TIME",
        "LC_MESSAGES",
        "LC_MONETARY",
        "LC_NUMERIC",
        "TZ",
    ] {
        cmd.env_remove(v);
    }
    cmd.env("LC_ALL", "C.UTF-8").env("LANG", "C.UTF-8").env("R_DEFAULT_PACKAGES", "NULL").env("XDG_CACHE_HOME", cache);
    cmd.args(args);
    cmd.envs(env.iter().copied());
    cmd.output().expect("running robigo-rt")
}

fn find_rsi_files(cache: &Path) -> Vec<PathBuf> {
    let start_dir = cache.join("robigo").join("start");
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(&start_dir) else { return out };
    for entry in rd.flatten() {
        if entry.file_type().is_ok_and(|ft| ft.is_dir())
            && let Ok(sub) = std::fs::read_dir(entry.path())
        {
            for f in sub.flatten() {
                if f.path().extension().is_some_and(|e| e == "rsi") {
                    out.push(f.path());
                }
            }
        }
    }
    out
}

fn wait_for_rsi(cache: &Path) -> PathBuf {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        let files = find_rsi_files(cache);
        if let Some(p) = files.into_iter().next() {
            return p;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for .rsi start image under {}", cache.display());
}

fn wait_for_inode_change(path: &Path, old_ino: u64) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Ok(m) = std::fs::metadata(path)
            && m.ino() != old_ino
        {
            return m.ino();
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {} inode to change from {old_ino}", path.display());
}

#[test]
fn round_trip_capture_warm_hit_and_verify() {
    let tmp = TempDir::new("roundtrip");
    let expr = concat!(
        "cat(1+1, length(getLoadedDLLs()), ",
        "length(getDLLRegisteredRoutines('base')$Call), ",
        "qr(matrix(c(1,2,3,4),2))$rank, ",
        "paste(search(), collapse=','), ",
        "getOption('OutDec'), ",
        "dir.exists(tempdir()), '\\n')"
    );

    // Baseline with start images off.
    let off = run_rt(tmp.path(), &["--vanilla", "-e", expr], &[("ROBIGO_START_IMAGE", "0")]);
    assert!(off.status.success(), "off failed: {}", String::from_utf8_lossy(&off.stderr));
    let expected = String::from_utf8_lossy(&off.stdout).into_owned();
    assert!(find_rsi_files(tmp.path()).is_empty(), "ROBIGO_START_IMAGE=0 must not write images");

    // Cold miss + forked capture.
    let cold = run_rt(
        tmp.path(),
        &["--vanilla", "-e", expr],
        &[("ROBIGO_START_IMAGE", "1"), ("ROBIGO_START_IMAGE_DEBUG", "1")],
    );
    assert!(cold.status.success(), "cold failed: {}", String::from_utf8_lossy(&cold.stderr));
    assert_eq!(String::from_utf8_lossy(&cold.stdout), expected);
    assert!(
        String::from_utf8_lossy(&cold.stderr).contains("miss"),
        "cold run should report miss: {}",
        String::from_utf8_lossy(&cold.stderr)
    );

    let rsi = wait_for_rsi(tmp.path());
    let start_meta = std::fs::metadata(tmp.path().join("robigo").join("start")).unwrap();
    assert_eq!(start_meta.mode() & 0o777, 0o700, "cache root must be mode 0700");
    let key_meta = std::fs::metadata(tmp.path().join("robigo").join("start").join(".key")).unwrap();
    assert_eq!(key_meta.mode() & 0o777, 0o600, ".key must be mode 0600");
    assert_eq!(key_meta.len(), 16, ".key must be 16 bytes");
    let rsi_meta = std::fs::metadata(&rsi).unwrap();
    assert_eq!(rsi_meta.mode() & 0o777, 0o600, ".rsi must be mode 0600");
    let orig_ino = rsi_meta.ino();

    // Warm hit: exact same output, hits cached image without rewriting it.
    let warm = run_rt(
        tmp.path(),
        &["--vanilla", "-e", expr],
        &[("ROBIGO_START_IMAGE", "1"), ("ROBIGO_START_IMAGE_DEBUG", "1")],
    );
    assert!(warm.status.success(), "warm failed: {}", String::from_utf8_lossy(&warm.stderr));
    assert_eq!(String::from_utf8_lossy(&warm.stdout), expected);
    assert!(
        String::from_utf8_lossy(&warm.stderr).contains("hit "),
        "warm run must hit cached image: {}",
        String::from_utf8_lossy(&warm.stderr)
    );
    assert_eq!(std::fs::metadata(&rsi).unwrap().ino(), orig_ino, "warm hit must not rewrite image");

    // Verify mode on both Boundary 2 (--vanilla) and Boundary 1 (with user profile).
    let ver2 = run_rt(tmp.path(), &["--vanilla", "-e", expr], &[("ROBIGO_START_IMAGE", "verify")]);
    assert!(ver2.status.success(), "verify (boundary 2) failed: {}", String::from_utf8_lossy(&ver2.stderr));
    assert_eq!(String::from_utf8_lossy(&ver2.stdout), expected);

    let prof = tmp.path().join("user.Rprofile");
    std::fs::write(&prof, "FROM_PROFILE <- 99L\n").unwrap();
    let ver1 = run_rt(
        tmp.path(),
        &["--no-environ", "--no-site-file", "--no-restore", "-e", "cat(FROM_PROFILE, '\\n')"],
        &[("ROBIGO_START_IMAGE", "verify"), ("R_PROFILE_USER", prof.to_str().unwrap())],
    );
    assert!(ver1.status.success(), "verify (boundary 1) failed: {}", String::from_utf8_lossy(&ver1.stderr));
    assert_eq!(String::from_utf8_lossy(&ver1.stdout), "99 \n");
}

#[test]
fn invalidation_on_env_var_and_file_change() {
    let tmp = TempDir::new("invalidate");
    let renv = tmp.path().join("Renviron.user");
    std::fs::write(&renv, "ROBIGO_TEST_VAR=one\n").unwrap();

    // Capture with PAGER=cat and Renviron.user=one (neither PAGER nor
    // Renviron.user's contents are in lookup_key_hex: invalidation MUST come
    // from the authenticated StartInputs manifest!).
    let base_env = [
        ("ROBIGO_START_IMAGE", "1"),
        ("ROBIGO_START_IMAGE_DEBUG", "1"),
        ("PAGER", "cat"),
        ("R_ENVIRON_USER", renv.to_str().unwrap()),
    ];
    let args = ["--no-site-file", "--no-init-file", "--no-restore", "-e", "cat(Sys.getenv('ROBIGO_TEST_VAR'), '\\n')"];
    let r1 = run_rt(tmp.path(), &args, &base_env);
    assert!(r1.status.success(), "r1 failed: {}", String::from_utf8_lossy(&r1.stderr));
    assert_eq!(String::from_utf8_lossy(&r1.stdout), "one \n");
    let rsi = wait_for_rsi(tmp.path());
    let ino1 = std::fs::metadata(&rsi).unwrap().ino();

    // Same inputs -> warm hit.
    let r2 = run_rt(tmp.path(), &args, &base_env);
    assert!(r2.status.success());
    assert!(
        String::from_utf8_lossy(&r2.stderr).contains("hit "),
        "expected hit: {}",
        String::from_utf8_lossy(&r2.stderr)
    );

    // Change PAGER (same lookup key, different StartInputs manifest env entry) -> miss + rewrite!
    let pager_env = [
        ("ROBIGO_START_IMAGE", "1"),
        ("ROBIGO_START_IMAGE_DEBUG", "1"),
        ("PAGER", "more"),
        ("R_ENVIRON_USER", renv.to_str().unwrap()),
    ];
    let r3 = run_rt(tmp.path(), &args, &pager_env);
    assert!(r3.status.success());
    assert!(
        String::from_utf8_lossy(&r3.stderr).contains("miss"),
        "changing PAGER must invalidate cached image: {}",
        String::from_utf8_lossy(&r3.stderr)
    );
    let ino2 = wait_for_inode_change(&rsi, ino1);

    // Modify Renviron.user file content (different size/mtime) -> miss + new value!
    std::fs::write(&renv, "ROBIGO_TEST_VAR=two_longer\n").unwrap();
    let r4 = run_rt(tmp.path(), &args, &pager_env);
    assert!(r4.status.success());
    assert_eq!(String::from_utf8_lossy(&r4.stdout), "two_longer \n");
    assert!(
        String::from_utf8_lossy(&r4.stderr).contains("miss"),
        "modifying Renviron.user must invalidate cached image: {}",
        String::from_utf8_lossy(&r4.stderr)
    );
    let _ = wait_for_inode_change(&rsi, ino2);
}

#[test]
fn corrupt_header_and_wrong_hmac_key_miss_and_rewrite() {
    let tmp = TempDir::new("corrupt");
    let env = [("ROBIGO_START_IMAGE", "1"), ("ROBIGO_START_IMAGE_DEBUG", "1")];
    let r1 = run_rt(tmp.path(), &["--vanilla", "-e", "1"], &env);
    assert!(r1.status.success());
    let rsi = wait_for_rsi(tmp.path());
    let ino1 = std::fs::metadata(&rsi).unwrap().ino();

    // 1. Corrupt header magic/bytes in place -> miss + rewrite cleanly.
    {
        let mut bytes = std::fs::read(&rsi).unwrap();
        bytes[16] ^= 0xff;
        std::fs::write(&rsi, &bytes).unwrap();
    }
    let r2 = run_rt(tmp.path(), &["--vanilla", "-e", "1"], &env);
    assert!(r2.status.success(), "corrupt header should fall back cleanly: {}", String::from_utf8_lossy(&r2.stderr));
    assert_eq!(String::from_utf8_lossy(&r2.stdout), "[1] 1\n");
    assert!(String::from_utf8_lossy(&r2.stderr).contains("miss"));
    let ino2 = wait_for_inode_change(&rsi, ino1);

    // 2. Replace `.key` with a different 16-byte key (mode 0600) -> HMAC miss + rewrite!
    let key_path = tmp.path().join("robigo").join("start").join(".key");
    let mut k = std::fs::read(&key_path).unwrap();
    k[0] ^= 0xa5;
    std::fs::write(&key_path, &k).unwrap();
    let r3 = run_rt(tmp.path(), &["--vanilla", "-e", "1"], &env);
    assert!(r3.status.success());
    assert!(
        String::from_utf8_lossy(&r3.stderr).contains("miss"),
        "wrong HMAC key must cause miss: {}",
        String::from_utf8_lossy(&r3.stderr)
    );
    let _ = wait_for_inode_change(&rsi, ino2);
}

#[test]
fn untrusted_cache_dir_silently_skips_caching() {
    let tmp = TempDir::new("untrusted");
    let start_dir = tmp.path().join("robigo").join("start");
    std::fs::create_dir_all(&start_dir).unwrap();
    // Group/world writable mode 0777 must be rejected silently.
    std::fs::set_permissions(&start_dir, std::fs::Permissions::from_mode(0o777)).unwrap();

    let out = run_rt(tmp.path(), &["--vanilla", "-e", "cat(42, '\\n')"], &[("ROBIGO_START_IMAGE", "1")]);
    assert!(out.status.success(), "bad-mode cache dir must not fail start: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "42 \n");
    assert!(
        out.stderr.is_empty(),
        "untrusted cache dir must skip silently, got: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(find_rsi_files(tmp.path()).is_empty(), "must not write .rsi into untrusted dir");
    assert!(!start_dir.join(".key").exists(), "must not write .key into untrusted dir");
}

#[test]
fn prunes_stale_build_id_subdirectories() {
    let tmp = TempDir::new("prune");
    let start_dir = tmp.path().join("robigo").join("start");
    let stale_dir = start_dir.join("0".repeat(64));
    let user_dir = start_dir.join("user-notes");
    std::fs::create_dir_all(&stale_dir).unwrap();
    std::fs::create_dir_all(&user_dir).unwrap();
    std::fs::set_permissions(&start_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&stale_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&user_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(stale_dir.join("old.rsi"), b"stale").unwrap();
    std::fs::write(user_dir.join("keep.txt"), b"keep").unwrap();

    let out = run_rt(tmp.path(), &["--vanilla", "-e", "1"], &[("ROBIGO_START_IMAGE", "1")]);
    assert!(out.status.success());
    let _ = wait_for_rsi(tmp.path());

    // Wait briefly for post-publish pruning in the child.
    let deadline = Instant::now() + Duration::from_secs(5);
    while stale_dir.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(!stale_dir.exists(), "stale 64-hex build-id subdirectory should have been pruned");
    assert!(user_dir.join("keep.txt").exists(), "non-build-id directory must not be deleted");
}

#[test]
fn gc_move_and_invalid_env_refused() {
    let tmp = TempDir::new("refused");
    for mode in ["1", "verify"] {
        let out =
            run_rt(tmp.path(), &["--vanilla", "-e", "1"], &[("ROBIGO_START_IMAGE", mode), ("ROBIGO_GC_MOVE", "1")]);
        assert_eq!(out.status.code(), Some(2), "ROBIGO_START_IMAGE={mode} + ROBIGO_GC_MOVE=1 must exit 2");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("ROBIGO_GC_MOVE"), "expected ROBIGO_GC_MOVE refusal, got: {err}");
    }

    let bad = run_rt(tmp.path(), &["--vanilla", "-e", "1"], &[("ROBIGO_START_IMAGE", "bogus")]);
    assert_eq!(bad.status.code(), Some(2), "invalid ROBIGO_START_IMAGE must exit 2");
    let err = String::from_utf8_lossy(&bad.stderr);
    assert!(err.contains("ROBIGO_START_IMAGE"), "expected ROBIGO_START_IMAGE error, got: {err}");
}

#[test]
fn multi_thread_guard_disables_forking() {
    let ready = Arc::new(Barrier::new(2));
    let done = Arc::new(Barrier::new(2));
    let r2 = Arc::clone(&ready);
    let d2 = Arc::clone(&done);
    let handle = std::thread::spawn(move || {
        r2.wait();
        d2.wait();
    });
    ready.wait();
    assert!(
        !robigo_rtapi::start_image::is_single_threaded(),
        "is_single_threaded() must return false when another OS thread is running"
    );
    done.wait();
    handle.join().unwrap();
}

#[test]
fn in_process_verify_catches_injected_mismatches_and_refuses_user_weakref() {
    let mut iso = robigo_rtcore::OwnedIsolate::new();
    let cx = iso.cx();
    robigo_rt::install_with(cx, None);
    robigo_rtapi::install(cx);

    if std::env::var_os("ROBIGO_GC_MOVE").is_some_and(|v| !v.is_empty() && v != "0") {
        // Under the moving-collector CI step (`ROBIGO_GC_MOVE=1`), in-process
        // heap snapshotting is intentionally refused.
        let err = robigo_rtapi::start_image::verify_round_trip_for_test(cx, |_| {})
            .expect_err("snapshotting under ROBIGO_GC_MOVE must be refused");
        assert!(err.contains("moving collector"), "expected moving collector refusal, got: {err}");
        return;
    }

    // 1. Clean round-trip passes.
    robigo_rtapi::start_image::verify_round_trip_for_test(cx, |_| {}).expect("clean round-trip must verify equal");

    // 2. Injected Persist scalar field mismatch is caught with its exact path.
    let err = robigo_rtapi::start_image::verify_round_trip_for_test(cx, |lcx| {
        lcx.set_warn_partial_match_dollar(true);
    })
    .expect_err("injected Persist mismatch must fail verify");
    assert!(err.contains("warn_partial_match_dollar"), "expected path to name warn_partial_match_dollar, got: {err}");

    // 3. Injected heap object mismatch (new binding in .GlobalEnv) is caught!
    let err = robigo_rtapi::start_image::verify_round_trip_for_test(cx, |lcx| {
        lcx.scope(|cx, s| {
            let sym = cx.install_rooted(s, b"injected_var").unwrap();
            let val = s.capture(cx, |cx, o| cx.build_scalar(o, 123i32)).unwrap();
            let g = s.root(cx, cx.global_env());
            cx.define_var(sym, val, g).unwrap();
        });
    })
    .expect_err("injected heap mismatch must fail verify");
    assert!(err.contains("mismatch"), "expected heap mismatch error, got: {err}");

    // 4. Unknown user weak reference (not from rdynload) is still refused!
    cx.scope(|cx, s| {
        let key = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.empty_env(), false, 0))).unwrap();
        let nil = cx.nil().sexp();
        // SAFETY: live objects of this isolate.
        let _ = unsafe { cx.new_weak_ref_raw(key.bind(cx).sexp(), nil, nil, false) }.unwrap();
    });
    let err = robigo_rtapi::start_image::verify_round_trip_for_test(cx, |_| {})
        .expect_err("arbitrary user weakref must be refused");
    assert!(err.contains("weak reference"), "expected weak reference refusal, got: {err}");
}
