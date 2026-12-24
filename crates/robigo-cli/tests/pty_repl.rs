//! Real POSIX PTY-driven interactive REPL conformance transcript harness (`#1193`).
//!
//! Spawns `robigo` attached to a real pseudo-terminal (`posix_openpt`) so
//! `isatty(0)` is true, exercising:
//! - `> ` prompts and `+ ` continuation prompts
//! - VT100/ANSI line editing (Backspace, Delete, arrows, Ctrl-A/E/K/U/W)
//! - Up/Down history recall, `addhistory`/`loadhistory`/`savehistory`,
//!   `R_HISTFILE`, `--no-restore-history`, and `capabilities("cledit")`
//! - Runtime & syntax error recovery to `> `
//! - `SIGINT` (`Ctrl-C`) interrupting both continuation prompts and busy loops
//! - `.Last` / `save="ask"` quit recovery and `Ctrl-D` EOF clearing on a TTY
//! - Start Image (`ROBIGO_START_IMAGE=1` & `verify`) compatibility

#![cfg(unix)]
#![allow(unsafe_code)]

mod common;

use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct PtySession {
    master: OwnedFd,
    child: Child,
    transcript: Vec<u8>,
}

impl PtySession {
    fn spawn(args: &[&str], extra_env: &[(&str, &str)]) -> Self {
        let (master, slave) = open_pty();
        let slave_fd = slave.as_raw_fd();
        let master_fd = master.as_raw_fd();

        let robigo = common::robigo_bin();
        let mut cmd = common::command(&robigo);
        cmd.args(args)
            .env("R_DEFAULT_PACKAGES", "NULL")
            .env("LANGUAGE", "en")
            .env("LC_ALL", "C.UTF-8")
            .env("TZ", "UTC")
            .env("TERM", "xterm-256color")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for &(k, v) in extra_env {
            cmd.env(k, v);
        }

        // SAFETY: `pre_exec` runs async-signal-safe POSIX syscalls only (`setsid`,
        // `ioctl(TIOCSCTTY)`, `dup2`, `close`) to attach the child to the slave PTY.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                #[allow(clippy::cast_lossless)]
                if libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                for target in [0, 1, 2] {
                    if libc::dup2(slave_fd, target) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                if slave_fd > 2 {
                    libc::close(slave_fd);
                }
                if master_fd > 2 {
                    libc::close(master_fd);
                }
                Ok(())
            });
        }

        let child = cmd.spawn().expect("spawn robigo on PTY");
        drop(slave);
        Self { master, child, transcript: Vec::new() }
    }

    fn send(&mut self, bytes: &[u8]) {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut written = 0;
        while written < bytes.len() {
            let now = Instant::now();
            if now >= deadline {
                panic!("timed out writing to PTY master\ntranscript so far:\n{}", self.text());
            }
            let rem_ms = (deadline - now).as_millis().min(200) as i32;
            let mut pfd = libc::pollfd { fd: self.master.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
            // SAFETY: `pfd` is a valid single-element `pollfd`.
            let rc = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
            if rc <= 0 {
                continue;
            }
            // SAFETY: `self.master` is a live open fd and slice pointer is valid.
            let n = unsafe {
                libc::write(self.master.as_raw_fd(), bytes[written..].as_ptr().cast(), bytes.len() - written)
            };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                panic!("PTY write failed: {err}\ntranscript so far:\n{}", self.text());
            }
            written += n as usize;
        }
    }

    /// Read from the PTY master until `needle` appears in `transcript[from..]`
    /// and return the new offset right after `needle`.
    fn wait_for(&mut self, from: usize, needle: &str) -> usize {
        let deadline = Instant::now() + Duration::from_secs(20);
        let needle_bytes = needle.as_bytes();
        loop {
            if let Some(pos) = find_subslice(&self.transcript[from..], needle_bytes) {
                return from + pos + needle_bytes.len();
            }
            let now = Instant::now();
            if now >= deadline {
                panic!("timed out waiting for {needle:?} from offset {from}\ntranscript:\n{}", self.text());
            }
            let rem_ms = (deadline - now).as_millis().min(200) as i32;
            let mut pfd = libc::pollfd { fd: self.master.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: `pfd` is a valid single-element `pollfd`.
            let rc = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
            if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
                let mut buf = [0u8; 4096];
                // SAFETY: `self.master` is a live open fd.
                let n = unsafe { libc::read(self.master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                if n > 0 {
                    self.transcript.extend_from_slice(&buf[..n as usize]);
                } else if n == 0 {
                    break;
                }
            } else if rc > 0 && (pfd.revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
                break;
            }
        }
        if let Some(pos) = find_subslice(&self.transcript[from..], needle_bytes) {
            return from + pos + needle_bytes.len();
        }
        panic!("PTY closed before seeing {needle:?}\ntranscript:\n{}", self.text());
    }

    fn wait_exit(mut self) -> (i32, String) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            // Drain any remaining PTY output so the child never blocks on write.
            let mut pfd = libc::pollfd { fd: self.master.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: `pfd` is a valid single-element `pollfd`.
            let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
            if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
                let mut buf = [0u8; 4096];
                // SAFETY: `self.master` is a live open fd.
                let n = unsafe { libc::read(self.master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                if n > 0 {
                    self.transcript.extend_from_slice(&buf[..n as usize]);
                }
            }
            if let Some(status) = self.child.try_wait().expect("try_wait child") {
                return (status.code().unwrap_or(-1), self.text());
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!("timed out waiting for PTY child exit\ntranscript:\n{}", self.text());
            }
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.transcript).into_owned()
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn open_pty() -> (OwnedFd, OwnedFd) {
    static PTSNAME_LOCK: Mutex<()> = Mutex::new(());
    // SAFETY: Standard POSIX PTY allocation (`posix_openpt` -> `grantpt` -> `unlockpt` -> `ptsname`).
    // `PTSNAME_LOCK` serializes `ptsname` because glibc/macOS return a static buffer;
    // `FD_CLOEXEC`/`O_CLOEXEC` prevents parallel test children from inheriting PTY fds.
    unsafe {
        let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        assert!(master >= 0, "posix_openpt failed: {}", std::io::Error::last_os_error());
        let master_fd = OwnedFd::from_raw_fd(master);
        assert_eq!(libc::fcntl(master_fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC), 0, "fcntl FD_CLOEXEC failed");
        assert_eq!(libc::grantpt(master_fd.as_raw_fd()), 0, "grantpt failed");
        assert_eq!(libc::unlockpt(master_fd.as_raw_fd()), 0, "unlockpt failed");
        let slave_name = {
            let _guard = PTSNAME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let name_ptr = libc::ptsname(master_fd.as_raw_fd());
            assert!(!name_ptr.is_null(), "ptsname failed");
            CString::from(CStr::from_ptr(name_ptr))
        };
        let slave = libc::open(slave_name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        assert!(slave >= 0, "open slave PTY {:?} failed: {}", slave_name, std::io::Error::last_os_error());
        let slave_fd = OwnedFd::from_raw_fd(slave);
        let ws = libc::winsize { ws_row: 24, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 };
        #[allow(clippy::cast_lossless)]
        let _ = libc::ioctl(master_fd.as_raw_fd(), libc::TIOCSWINSZ as _, &ws);
        (master_fd, slave_fd)
    }
}

fn unique_temp(tag: &str) -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("robigo-pty-{tag}-{}-{n}", std::process::id()))
}

#[test]
fn pty_prompts_continuations_and_errors() {
    let mut s = PtySession::spawn(&["--vanilla", "--quiet"], &[]);
    let mut off = s.wait_for(0, "> ");

    // Multi-line continuation prompt `+ `
    s.send(b"1 +\r");
    off = s.wait_for(off, "+ ");
    s.send(b"2\r");
    off = s.wait_for(off, "[1] 3");
    off = s.wait_for(off, "> ");

    // Runtime error returns to `> `
    s.send(b"stop(\"boom-pty\")\r");
    off = s.wait_for(off, "Error: boom-pty");
    off = s.wait_for(off, "> ");

    // Parse error returns to `> `
    s.send(b"1 + + )\r");
    off = s.wait_for(off, "Error: unexpected ')'");
    off = s.wait_for(off, "> ");

    // Subsequent evaluation works cleanly
    s.send(b"6 * 7\r");
    off = s.wait_for(off, "[1] 42");
    let _ = s.wait_for(off, "> ");

    s.send(b"q(\"no\", 0, FALSE)\r");
    let (code, text) = s.wait_exit();
    assert_eq!(code, 0, "transcript:\n{text}");
    assert!(!text.contains("Execution halted"), "transcript:\n{text}");
}

#[test]
fn pty_line_editing_and_history_roundtrip() {
    let hist_out = unique_temp("hist-out");
    let mut s = PtySession::spawn(&["--vanilla", "--quiet"], &[]);
    let mut off = s.wait_for(0, "> ");

    // Type `10 + 99`, Backspace x2, `23`, Left x2, `1`, Enter => `10 + 123` = 133
    s.send(b"10 + 99\x7f\x7f23\x1b[D\x1b[D1\r");
    off = s.wait_for(off, "[1] 133");
    off = s.wait_for(off, "> ");

    // Type `xjunk`, Ctrl-A, Delete, Ctrl-E, Ctrl-U, `8 * 9`, Enter => 72
    s.send(b"xjunk\x01\x1b[3~\x05\x158 * 9\r");
    off = s.wait_for(off, "[1] 72");
    off = s.wait_for(off, "> ");

    // Up arrow recalls `8 * 9` and re-executes it
    s.send(b"\x1b[A\r");
    off = s.wait_for(off, "[1] 72");
    off = s.wait_for(off, "> ");

    // capabilities("cledit") is TRUE on TTY with line editing enabled
    s.send(b"cat(\"CLEDIT=\", capabilities(\"cledit\"), \"\\n\", sep=\"\")\r");
    off = s.wait_for(off, "CLEDIT=TRUE");
    off = s.wait_for(off, "> ");

    // addhistory (via timestamp) + savehistory + loadhistory round-trip
    let cmd = format!(
        "utils::timestamp(prefix=\"# TS: \", suffix=\"\", quiet=TRUE); utils::savehistory({:?}); cat(\"SAVED\", \"_OK\\n\", sep=\"\")\r",
        hist_out.to_string_lossy()
    );
    s.send(cmd.as_bytes());
    off = s.wait_for(off, "SAVED_OK");
    off = s.wait_for(off, "> ");

    let saved = std::fs::read_to_string(&hist_out).expect("saved history file");
    assert!(saved.contains("10 + 123"), "saved history:\n{saved}");
    assert!(saved.contains("8 * 9"), "saved history:\n{saved}");
    assert!(saved.contains("# TS: "), "timestamp entry missing from saved history:\n{saved}");

    // loadhistory reloads entries cleanly
    let reload_cmd =
        format!("utils::loadhistory({:?}); cat(\"LOADED\", \"_OK\\n\", sep=\"\")\r", hist_out.to_string_lossy());
    s.send(reload_cmd.as_bytes());
    off = s.wait_for(off, "LOADED_OK");
    let _ = s.wait_for(off, "> ");
    s.send(b"q(\"no\", 0, FALSE)\r");
    let (code, text) = s.wait_exit();
    let _ = std::fs::remove_file(&hist_out);
    assert_eq!(code, 0, "transcript:\n{text}");
}

#[test]
fn pty_no_readline_disables_cledit_and_history() {
    let mut s = PtySession::spawn(&["--vanilla", "--quiet", "--no-readline"], &[]);
    let mut off = s.wait_for(0, "> ");

    s.send(b"cat(\"CLEDIT=\", capabilities(\"cledit\"), \"\\n\", sep=\"\")\n");
    off = s.wait_for(off, "CLEDIT=FALSE");
    off = s.wait_for(off, "> ");

    s.send(b"utils::savehistory(tempfile())\n");
    off = s.wait_for(off, "no history available to save");
    off = s.wait_for(off, "> ");

    s.send(b"utils::loadhistory(tempfile())\n");
    off = s.wait_for(off, "no history mechanism available");
    let _ = s.wait_for(off, "> ");

    s.send(b"q(\"no\", 0, FALSE)\n");
    let (code, text) = s.wait_exit();
    assert_eq!(code, 0, "transcript:\n{text}");
}

#[test]
fn pty_sigint_interrupts_continuation_and_busy_loop() {
    let mut s = PtySession::spawn(&["--vanilla", "--quiet"], &[]);
    let mut off = s.wait_for(0, "> ");

    // Ctrl-C during continuation prompt resets to fresh `> `
    s.send(b"1 +\r");
    off = s.wait_for(off, "+ ");
    s.send(b"\x03");
    off = s.wait_for(off, "> ");
    s.send(b"100 + 23\r");
    off = s.wait_for(off, "[1] 123");
    off = s.wait_for(off, "> ");

    // Ctrl-C during busy loop returns cleanly to `> `
    s.send(b"{ cat(\"IN_\", \"LOOP\\n\", sep=\"\"); flush(stdout()); while (TRUE) {} }\r");
    off = s.wait_for(off, "IN_LOOP");
    s.send(b"\x03");
    off = s.wait_for(off, "> ");
    s.send(b"200 + 34\r");
    off = s.wait_for(off, "[1] 234");
    let _ = s.wait_for(off, "> ");

    s.send(b"q(\"no\", 0, FALSE)\r");
    let (code, text) = s.wait_exit();
    assert_eq!(code, 0, "transcript:\n{text}");
}

#[test]
fn pty_quit_recovery_and_ctrl_d_after_last_error() {
    let mut s = PtySession::spawn(&["--quiet", "--no-init-file", "--no-site-file", "--no-restore"], &[]);
    let mut off = s.wait_for(0, "> ");

    // Failing .Last on Ctrl-D + 'n' recovers to prompt and clears TTY EOF
    s.send(b".Last <- function() stop(\"last-pty-fail\")\r");
    off = s.wait_for(off, "> ");
    s.send(b"\x04");
    off = s.wait_for(off, "Save workspace image? [y/n/c]: ");
    s.send(b"n\n");
    off = s.wait_for(off, "Error in .Last() : last-pty-fail");
    off = s.wait_for(off, "> ");

    s.send(b"7 * 8\r");
    off = s.wait_for(off, "[1] 56");
    off = s.wait_for(off, "> ");

    // q("ask") answered 'c' returns to prompt
    s.send(b"q(\"ask\")\r");
    off = s.wait_for(off, "Save workspace image? [y/n/c]: ");
    s.send(b"c\n");
    off = s.wait_for(off, "> ");

    s.send(b"8 * 9\r");
    off = s.wait_for(off, "[1] 72");
    let _ = s.wait_for(off, "> ");

    s.send(b"q(\"no\", 0, FALSE)\r");
    let (code, text) = s.wait_exit();
    assert_eq!(code, 0, "transcript:\n{text}");
}

#[test]
fn pty_startup_restores_r_histfile_and_respects_no_restore_history() {
    let hist_in = unique_temp("hist-in");
    let hist_out = unique_temp("hist-no-restore");
    std::fs::write(&hist_in, "111 + 222\n").expect("write seed R_HISTFILE");
    let hist_in_s = hist_in.to_string_lossy().into_owned();

    // Default startup restores R_HISTFILE: Up arrow recalls `111 + 222`.
    {
        let mut s = PtySession::spawn(
            &["--quiet", "--no-save", "--no-init-file", "--no-site-file", "--no-restore-data"],
            &[("R_HISTFILE", &hist_in_s)],
        );
        let mut off = s.wait_for(0, "> ");
        s.send(b"\x1b[A\r");
        off = s.wait_for(off, "[1] 333");
        let _ = s.wait_for(off, "> ");
        s.send(b"q(\"no\", 0, FALSE)\r");
        let (code, text) = s.wait_exit();
        assert_eq!(code, 0, "transcript:\n{text}");
    }

    // `--no-restore-history` skips loading R_HISTFILE.
    {
        let mut s = PtySession::spawn(
            &["--quiet", "--no-save", "--no-init-file", "--no-site-file", "--no-restore-data", "--no-restore-history"],
            &[("R_HISTFILE", &hist_in_s)],
        );
        let off = s.wait_for(0, "> ");
        let cmd = format!(
            "utils::savehistory({:?}); cat(\"SAVED_NO_\", \"RESTORE\\n\", sep=\"\")\r",
            hist_out.to_string_lossy()
        );
        s.send(cmd.as_bytes());
        let off = s.wait_for(off, "SAVED_NO_RESTORE");
        let _ = s.wait_for(off, "> ");
        s.send(b"q(\"no\", 0, FALSE)\r");
        let (code, text) = s.wait_exit();
        assert_eq!(code, 0, "transcript:\n{text}");
        let saved = std::fs::read_to_string(&hist_out).expect("read saved history");
        assert!(!saved.contains("111 + 222"), "history must not have been restored:\n{saved}");
    }

    let _ = std::fs::remove_file(&hist_in);
    let _ = std::fs::remove_file(&hist_out);
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn interactive_start_image_hit_and_verify() {
    use std::io::Write;

    let img_dir = unique_temp("start-image-dir");
    std::fs::create_dir_all(&img_dir).expect("create start image dir");
    let img_dir_s = img_dir.to_string_lossy().into_owned();
    let robigo = common::robigo_bin();

    let run_once = |mode: &str| {
        let mut cmd: Command = common::command(&robigo);
        let mut child = cmd
            .args(["--vanilla", "--quiet", "--interactive"])
            .env("R_DEFAULT_PACKAGES", "NULL")
            .env("LANGUAGE", "en")
            .env("LC_ALL", "C.UTF-8")
            .env("TZ", "UTC")
            .env("PAGER", "cat")
            .env("XDG_CACHE_HOME", &img_dir_s)
            .env("ROBIGO_START_IMAGE", mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn robigo");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"cat(\"CLEDIT=\", capabilities(\"cledit\"), \"\\n\", sep=\"\")\nq(\"no\", 0, FALSE)\n")
            .unwrap();
        child.wait_with_output().unwrap()
    };

    // Cold write, warm hit, and verify pass must all succeed with identical output.
    let cold = run_once("1");
    let warm = run_once("1");
    let verify = run_once("verify");
    let _ = std::fs::remove_dir_all(&img_dir);

    for (label, out) in [("cold", &cold), ("warm", &warm), ("verify", &verify)] {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{label} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}");
        assert!(stdout.contains("CLEDIT=TRUE"), "{label} stdout:\n{stdout}");
    }
    assert_eq!(cold.stdout, warm.stdout);
    assert_eq!(cold.stdout, verify.stdout);
}
