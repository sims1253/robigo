//! Integration tests for pure-Rust `splines`, `stats4`, and `parallel` base packages,
//! including default PSOCK cluster launch via `$R_HOME/bin/Rscript`, built-in DLL loading
//! after `Sys.unsetenv("R_HOME")`, and prompt `SIGINT` handling during `mccollect()`.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]
#![allow(unsafe_code)]

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "common/db_tree.rs"]
mod db_tree;

fn run_r(script: &str) -> std::process::Output {
    let mut cmd = db_tree::rt_command();
    db_tree::without_modes(&mut cmd);
    cmd.args(["--vanilla", "--no-echo", "-e", script])
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .env_remove("R_HOME")
        .env_remove("ROBIGO_RT_BIN")
        .env_remove("ROBIGO");
    cmd.output().expect("robigo-rt runs")
}

#[test]
fn psock_default_cluster_and_unset_r_home() {
    let out1 = run_r(
        r#"
Sys.unsetenv("R_HOME")
library(splines)
stopifnot(all(dim(bs(1:8, df = 4)) == c(8L, 4L)))
cat("UNSET_OK\n")
"#,
    );
    assert!(
        out1.status.success(),
        "unset R_HOME splines failed (status={:?})\nstdout:\n{}\nstderr:\n{}",
        out1.status.code(),
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&out1.stdout), "UNSET_OK\n");

    let out = run_r(
        r#"
library(stats4)
y <- c(26, 17, 13, 12, 20, 5, 9, 8, 5, 4, 8)
fit <- mle(function(lambda) -sum(dpois(y, lambda, log = TRUE)), start = list(lambda = 5), nobs = length(y))
stopifnot(abs(coef(fit) - mean(y)) < 1e-4)
library(parallel)
local({
    cl <- makeCluster(2L)
    on.exit(stopCluster(cl), add = TRUE)
    res <- parLapply(cl, 1:4, function(x) x * x)
    stopifnot(identical(res, as.list(as.integer((1:4)^2))))
})
cat("OK\n")
"#,
    );
    assert!(
        out.status.success(),
        "robigo-rt failed (status={:?})\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "OK\n");
}

#[test]
fn mccollect_delivers_sigint_promptly() {
    let script = r#"
library(parallel)
job <- mcparallel({ Sys.sleep(4); 42L })
res <- tryCatch({
    cat("ready\n")
    mccollect(job, wait = TRUE)
}, interrupt = function(c) "caught")
cat("res=", res, "\n", sep = "")
"#;
    let mut cmd = db_tree::rt_command();
    db_tree::without_modes(&mut cmd);
    cmd.args(["--vanilla", "--no-echo", "-e", script])
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .env_remove("R_HOME")
        .env_remove("ROBIGO_RT_BIN")
        .env_remove("ROBIGO")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    // SAFETY: `signal()` is async-signal-safe in pre_exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        });
    }
    let mut child = cmd.spawn().expect("robigo-rt runs");
    let pid = child.id() as libc::pid_t;
    let out = Arc::new(Mutex::new(Vec::new()));
    let mut so = child.stdout.take().unwrap();
    let o = Arc::clone(&out);
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = so.read(&mut buf) {
            if n == 0 {
                break;
            }
            o.lock().unwrap().extend_from_slice(&buf[..n]);
        }
    });

    let mut se = child.stderr.take().unwrap();
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = se.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if String::from_utf8_lossy(&out.lock().unwrap()).contains("ready\n") {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(String::from_utf8_lossy(&out.lock().unwrap()).contains("ready\n"), "timed out waiting for ready marker");

    let sent_at = Instant::now();
    // Give mccollect a moment to enter select(), then send SIGINT.
    std::thread::sleep(Duration::from_millis(100));
    // SAFETY: `kill` on the spawned child pid.
    unsafe { libc::kill(pid, libc::SIGINT) };

    let status = child.wait().expect("wait");
    let elapsed = sent_at.elapsed();
    reader.join().unwrap();
    let stderr_bytes = err_reader.join().unwrap();
    let stdout = String::from_utf8_lossy(&out.lock().unwrap()).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    assert!(
        status.success(),
        "expected clean exit after caught SIGINT, got {status:?}, stdout={stdout:?}, stderr={stderr:?}"
    );
    assert!(stdout.contains("res=caught\n"), "expected caught interrupt, got stdout={stdout:?}");
    assert!(elapsed < Duration::from_secs(2), "expected prompt interrupt delivery (<2s), took {elapsed:?}");
}
