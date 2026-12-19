//! `dyn.load`, `dyn.unload` and the foreign interfaces over robigo-rt
//! (Rdynload.c, dotcode.c), with a package's own shared object
//! (`tests/support/dynload_test.c`, built as packages are) in a session with
//! base started GNU R's way, each test in a child process of its own
//! (`common::booted`):
//!
//! - its `R_init_<pkg>` registers its routines (`R_registerRoutines`), and
//!   `getDLLRegisteredRoutines` lists them;
//! - `.Call`, `.External` and `.External2` find a routine by name (checking
//!   its registered argument count) or through a native symbol reference;
//!   an object that forces symbols (as tools' does) is reached only through
//!   references; a call from a namespace looks in that namespace's DLL;
//! - `dyn.unload` calls `R_unload_<pkg>` as `R_dlsym` finds it and clears
//!   every reference handed out for the object.
//!
//! The object is built twice: `dl_plain`, whose init only registers, and
//! `dl_force`, whose init also turns dynamic lookup off and forces symbols.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]

mod common;
use common::*;
use robigo_rt::Profile;

const PROFILES: [Profile; 2] = [Profile::Eval, Profile::Bc];

fn plain() -> std::path::PathBuf {
    support_object("dynload_test.c", "dl_plain", &["-DDL_NAME=dl_plain"])
}

fn force() -> std::path::PathBuf {
    support_object("dynload_test.c", "dl_force", &["-DDL_NAME=dl_force", "-DDL_FORCE"])
}

/// A session with both objects loaded: `dp` and `df` their "DLLInfo"s.
fn session(p: Profile) -> Session {
    let mut s = Session::new(p);
    let _ = s.stdout();
    s.val(&format!("dp <- dyn.load({})", lit(&plain())));
    assert_eq!(s.stdout(), "R_init_dl_plain\n");
    s.val(&format!("df <- dyn.load({})", lit(&force())));
    assert_eq!(s.stdout(), "R_init_dl_force\n");
    s
}

fn lgl(x: bool) -> Val {
    Val::Lgl(vec![x as i32])
}

#[test]
fn r_init_registers_the_routines() {
    booted(|| {
        for p in PROFILES {
            let mut s = session(p);
            // R_registerRoutines turns dynamic lookup on for an object with a
            // handle; dl_force's init then turns it off and forces symbols
            assert_eq!(s.val("dp[[\"dynamicLookup\"]]"), lgl(true), "{p:?}");
            assert_eq!(s.val("dp[[\"forceSymbols\"]]"), lgl(false), "{p:?}");
            assert_eq!(s.val("df[[\"dynamicLookup\"]]"), lgl(false), "{p:?}");
            assert_eq!(s.val("df[[\"forceSymbols\"]]"), lgl(true), "{p:?}");
            s.val("r <- getDLLRegisteredRoutines(dp)");
            assert_eq!(
                s.val("names(r)"),
                Val::Str(vec![".C".into(), ".Call".into(), ".Fortran".into(), ".External".into()])
            );
            assert_eq!(
                s.val("names(r$.Call)"),
                Val::Str(vec!["dl_add1".into(), "dl_nargs".into(), "dl_force_now".into()]),
                "{p:?}"
            );
            assert_eq!(
                s.val("names(r$.External)"),
                Val::Str(vec!["dl_ext".into(), "dl_ext2".into(), "dl_ext2_error".into()]),
                "{p:?}"
            );
            assert_eq!(s.val("sapply(r$.Call, `[[`, \"numParameters\")"), Val::Int(vec![1, -1, 0]), "{p:?}");
            assert_eq!(s.val("r$.External$dl_ext2$numParameters"), int(2), "{p:?}");
            assert_eq!(s.val("r$.C$dl_c$numParameters"), int(1), "{p:?}");
            assert_eq!(s.val("length(r$.Fortran)"), int(0), "{p:?}");
            assert_eq!(
                s.val("class(r$.Call$dl_add1)"),
                Val::Str(vec!["CallRoutine".into(), "NativeSymbolInfo".into()])
            );
            // a path loaded already is not initialized again
            s.val(&format!("dyn.load({})", lit(&plain())));
            assert_eq!(s.stdout(), "", "{p:?}");
        }
    });
}

#[test]
fn call_by_name_checks_the_registered_argument_count() {
    booted(|| {
        for p in PROFILES {
            let mut s = session(p);
            assert_eq!(s.val(".Call(\"dl_add1\", 41L, PACKAGE = \"dl_plain\")"), int(42), "{p:?}");
            assert_eq!(s.val(".Call(\"dl_add1\", 41L)"), int(42), "{p:?}");
            assert_eq!(
                s.err(".Call(\"dl_add1\", 1L, 2L, PACKAGE = \"dl_plain\")"),
                "Incorrect number of arguments (2), expecting 1 for 'dl_add1'",
                "{p:?}"
            );
            assert_eq!(s.val(".Call(\"dl_nargs\", 1, 2, 3, PACKAGE = \"dl_plain\")"), int(3), "{p:?}");
            // not registered: dlsym's, while the object allows dynamic lookup
            assert_eq!(s.val(".Call(\"dl_unregistered\", PACKAGE = \"dl_plain\")"), str1("unregistered"), "{p:?}");
        }
    });
}

/// Lookup settings changed after calls by name (robigo caches `.Call`'s
/// lookups; GNU R on Linux looks up every call): the next call by name
/// sees them.
#[test]
fn a_later_lookup_setting_holds_for_the_next_call() {
    booted(|| {
        for p in PROFILES {
            let mut s = session(p);
            assert_eq!(s.val(".Call(\"dl_add1\", 1L, PACKAGE = \"dl_plain\")"), int(2), "{p:?}");
            assert_eq!(s.val(".Call(\"dl_force_now\", PACKAGE = \"dl_plain\")"), Val::Null, "{p:?}");
            assert_eq!(s.val("getLoadedDLLs()[[\"dl_plain\"]][[\"forceSymbols\"]]"), lgl(true), "{p:?}");
            assert_eq!(
                s.err(".Call(\"dl_add1\", 1L, PACKAGE = \"dl_plain\")"),
                "\"dl_add1\" not available for .Call() for package \"dl_plain\"",
                "{p:?}"
            );
        }
    });
}

#[test]
fn forced_symbols_are_reached_only_through_references() {
    booted(|| {
        for p in PROFILES {
            let mut s = session(p);
            assert_eq!(
                s.err(".Call(\"dl_add1\", 1L, PACKAGE = \"dl_force\")"),
                "\"dl_add1\" not available for .Call() for package \"dl_force\"",
                "{p:?}"
            );
            assert_eq!(
                s.err(".External2(\"dl_ext2\", 1, 2, PACKAGE = \"dl_force\")"),
                "\"dl_ext2\" not available for .External() for package \"dl_force\"",
                "{p:?}"
            );
            s.val("sym <- getNativeSymbolInfo(\"dl_add1\", df)");
            assert_eq!(s.val(".Call(sym, 1L)"), int(2), "{p:?}");
            assert_eq!(s.val(".Call(sym$address, 1L)"), int(2), "{p:?}");
            s.val("reg <- getNativeSymbolInfo(\"dl_add1\", df, withRegistrationInfo = TRUE)");
            assert_eq!(s.val("class(reg$address)"), str1("RegisteredNativeSymbol"), "{p:?}");
            assert_eq!(s.val(".Call(reg, 1L)"), int(2), "{p:?}");
            assert_eq!(
                s.err(".Call(reg, 1L, 2L)"),
                "Incorrect number of arguments (2), expecting 1 for 'dl_add1'",
                "{p:?}"
            );
            // a .Call routine's registration does not serve .External
            assert_eq!(s.err(".External(reg, 1)"), "NULL value passed as symbol address", "{p:?}");
            assert_eq!(
                s.err(".Call(1, 2)"),
                "first argument must be a string (of length 1) or native symbol reference",
                "{p:?}"
            );
        }
    });
}

#[test]
fn external_gets_the_arguments_as_a_pairlist() {
    booted(|| {
        for p in PROFILES {
            let mut s = session(p);
            s.val("x <- .External(\"dl_ext\", 1, b = \"two\", PACKAGE = \"dl_plain\")");
            assert_eq!(s.val("x"), Val::List(vec![str1("dl_ext"), Val::Real(vec![1.0]), str1("two")]), "{p:?}");
            assert_eq!(s.val("names(x)"), Val::Str(vec!["".into(), "".into(), "b".into()]), "{p:?}");
            assert_eq!(s.err(".External(\"dl_ext\", PACKAGE = \"\")"), "PACKAGE = \"\" is invalid", "{p:?}");
            assert_eq!(s.err(".External(.NAME = \"dl_ext\")"), "the first argument should not be named", "{p:?}");
        }
    });
}

#[test]
fn external2_gets_the_call_the_builtin_the_arguments_and_the_frame() {
    booted(|| {
        for p in PROFILES {
            let mut s = session(p);
            s.val(
                "f <- function() { e <- environment(); \
             r <- .External2(\"dl_ext2\", 1, 2, PACKAGE = \"dl_plain\"); \
             c(identical(r[[1]], quote(.External2(\"dl_ext2\", 1, 2, PACKAGE = \"dl_plain\"))), \
               identical(r[[2]], .External2), \
               identical(r[[3]], list(\"dl_ext2\", 1, 2)), \
               identical(r[[4]], e)) }",
            );
            assert_eq!(s.val("f()"), Val::Lgl(vec![1, 1, 1, 1]), "{p:?}");
            assert_eq!(
                s.err(".External2(\"dl_ext2\", 1, 2, 3, PACKAGE = \"dl_plain\")"),
                "Incorrect number of arguments (3), expecting 2 for 'dl_ext2'",
                "{p:?}"
            );
            assert_eq!(
                s.err(".External2(\"dl_ext2_error\", PACKAGE = \"dl_plain\")"),
                "dl_ext2_error was called",
                "{p:?}"
            );
        }
    });
}

#[test]
fn a_call_from_a_namespace_looks_in_its_dll() {
    booted(|| {
        for p in PROFILES {
            let mut s = session(p);
            // namespaces as R_IsNamespaceEnv sees them: `.__NAMESPACE__.` holds
            // an environment with a character `spec` (and the DLLs)
            s.val(
                "ns <- function(name, dlls) { e <- new.env(); i <- new.env(parent = baseenv()); \
             assign(\"spec\", c(name = name, version = \"1.0\"), envir = i); \
             if (!is.null(dlls)) assign(\"DLLs\", dlls, envir = i); \
             assign(\".__NAMESPACE__.\", i, envir = e); e }",
            );
            s.val("f <- function() .Call(\"dl_add1\", 1L)");
            s.val("environment(f) <- ns(\"withdll\", list(dl_plain = dp))");
            assert_eq!(s.val("f()"), int(2), "{p:?}");
            s.val("environment(f) <- ns(\"nodll\", NULL)");
            assert_eq!(s.err("f()"), "\"dl_add1\" not resolved from current namespace (nodll)", "{p:?}");
            s.val("environment(f) <- ns(\"forced\", list(dl_force = df))");
            assert_eq!(s.err("f()"), "DLL requires the use of native symbols", "{p:?}");
            // GNU R 4.6.2 too: base's namespace has no DLL to look in
            s.val("environment(f) <- .BaseNamespaceEnv");
            assert_eq!(s.err("f()"), "\"dl_add1\" not resolved from current namespace (base)", "{p:?}");
            // PACKAGE wins over the namespace
            s.val("g <- function() .Call(\"dl_add1\", 1L, PACKAGE = \"dl_plain\")");
            s.val("environment(g) <- ns(\"nodll\", NULL)");
            assert_eq!(s.val("g()"), int(2), "{p:?}");
        }
    });
}

#[test]
fn dyn_unload_calls_r_unload_and_clears_the_references() {
    booted(|| {
        for p in PROFILES {
            let mut s = session(p);
            s.val("s1 <- getNativeSymbolInfo(\"dl_add1\", dp)");
            s.val("s2 <- getNativeSymbolInfo(\"dl_add1\", dp, withRegistrationInfo = TRUE)");
            s.val("r <- getDLLRegisteredRoutines(dp)");
            assert_eq!(s.val(".Call(s1, 1L) + .Call(s2, 1L) + .Call(r$.Call$dl_add1, 1L)"), int(6), "{p:?}");
            s.val("dyn.unload(dp[[\"path\"]])");
            assert_eq!(s.stdout(), "R_unload_dl_plain\n", "{p:?}");
            for x in ["s1", "s2", "r$.Call$dl_add1", "s1$address", "s2$address"] {
                assert_eq!(s.err(&format!(".Call({x}, 1L)")), "NULL value passed as symbol address", "{p:?} {x}");
            }
            assert_eq!(s.err("getDLLRegisteredRoutines(dp)"), "NULL value passed for DllInfo", "{p:?}");
            assert_eq!(s.val("\"dl_plain\" %in% names(getLoadedDLLs())"), lgl(false), "{p:?}");
            assert_eq!(
                s.err(".Call(\"dl_add1\", 1L, PACKAGE = \"dl_plain\")"),
                "\"dl_add1\" not available for .Call() for package \"dl_plain\"",
                "{p:?}"
            );
            let path = plain().display().to_string();
            assert_eq!(s.err("dyn.unload(dp[[\"path\"]])"), format!("shared object '{path}' was not loaded"), "{p:?}");
            // the copies the references held are freed once, at the unload
            s.val("rm(s1, s2, r); invisible(gc())");
            // dl_force turned dynamic lookup off: R_dlsym does not find its
            // R_unload_dl_force, which is not called
            s.val("dyn.unload(df[[\"path\"]])");
            assert_eq!(s.stdout(), "", "{p:?}");
            // loaded again: initialized again
            s.val(&format!("dp <- dyn.load({})", lit(&plain())));
            assert_eq!(s.stdout(), "R_init_dl_plain\n", "{p:?}");
            assert_eq!(s.val(".Call(\"dl_add1\", 1L, PACKAGE = \"dl_plain\")"), int(2), "{p:?}");
        }
    });
}

/// `so`'s handshake (tests/support/dlinit_test.c) on another thread: wait
/// (60 s at most) for the object's constructor or destructor to signal from
/// inside `dlopen` or `dlclose`, read whether the environment's lock is held
/// then, and let it go on: `Some(held)`, or None when nothing signalled.
/// Neither side waits without a bound, so a failure on either never hangs
/// the test, and the thread never panics: one the test left behind (after
/// it failed elsewhere and its `Disarm` removed the markers) stays quiet.
///
/// It returns once the thread runs: a thread that starts while `dlopen` runs
/// a constructor waits for it, since a new thread registers its
/// thread-locals' destructors with glibc's `__cxa_thread_atexit_impl`, which
/// takes the loader's lock that `dlopen` holds across the constructors.
fn handshake(so: &std::path::Path) -> std::thread::JoinHandle<Option<bool>> {
    let ready = std::path::PathBuf::from(format!("{}.ready", so.display()));
    let go = std::path::PathBuf::from(format!("{}.go", so.display()));
    let (started, running) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || {
        started.send(()).unwrap();
        let t0 = std::time::Instant::now();
        while !ready.exists() {
            if t0.elapsed() > std::time::Duration::from_secs(60) {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        // held at each of 200 reads over about 200 ms: the object's code
        // holds it as long as this thread waits, and another test's brief
        // hold (this binary's tests share the process) is unlikely to
        // cover every read
        let held = (0..200).all(|_| {
            std::thread::sleep(std::time::Duration::from_millis(1));
            !robigo_rtcore::clib::env_lock_is_free()
        });
        let _ = std::fs::write(&go, b"");
        Some(held)
    });
    running.recv().unwrap();
    t
}

/// The object's markers, removed however the test ends: on a failed assert
/// or an R error (`s.val` panics) the object stays loaded, and without its
/// `.armed` its destructor returns at once at the process's exit instead of
/// waiting 60 s for a `.go`; `.go` is written too, for a handshake still
/// waiting.
struct Disarm {
    so: std::path::PathBuf,
    dir: std::path::PathBuf,
}

impl Drop for Disarm {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(format!("{}.armed", self.so.display()));
        let _ = std::fs::write(format!("{}.go", self.so.display()), b"");
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A library's initializers run inside `dyn.load`'s `dlopen`, and its
/// finalizers inside `dyn.unload`'s `dlclose`, with the environment's lock
/// held shared, so no isolate's `Sys.setenv` writes while they may read it
/// (clib::with_env_shared).
#[test]
fn a_librarys_initializers_and_finalizers_hold_env() {
    booted(|| {
        // a copy of its own, so that its marker files are this process's
        let built = support_object("dlinit_test.c", "dl_init", &[]);
        let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("dlinit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let so = dir.join("dl_init.so");
        std::fs::copy(&built, &so).unwrap();
        let _disarm = Disarm { so: so.clone(), dir };
        std::fs::write(format!("{}.armed", so.display()), b"").unwrap();
        let mut s = Session::new(Profile::Eval);
        // The two phases cannot overlap: the constructor and the destructor run
        // on this thread, inside `dlopen` and `dlclose`, and remove their
        // markers before they return (dlinit_test.c), so once `s.val` returns
        // the next `.ready` can only be the next phase's.
        let joined = |t: std::thread::JoinHandle<Option<bool>>, what: &str| {
            let held = t.join().unwrap_or_else(|e| std::panic::resume_unwind(e));
            assert!(held.is_some(), "the {what} never signalled (60 s)");
            assert!(held.unwrap(), "the {what} ran without the environment's lock");
        };
        let t = handshake(&so);
        s.val(&format!("invisible(dyn.load({}))", lit(&so)));
        joined(t, "constructor");
        let t = handshake(&so);
        s.val(&format!("dyn.unload({})", lit(&so)));
        joined(t, "destructor");
    });
}

/// A shared object whose C/C++ static constructor calls allocating R C API
/// functions (`Rf_install`, `Rf_allocVector`, `Rf_mkChar`, `R_PreserveObject`,
/// `SET_STRING_ELT`, as CRAN's `dplyr` does in `src/init.cpp`) during `dlopen`,
/// and whose destructor calls `R_ReleaseObject` during `dlclose`.
#[test]
fn a_librarys_constructor_and_destructor_can_call_r_c_api() {
    booted(|| {
        let built = support_object("dlctor_capi_test.c", "dl_ctor", &[]);
        for (idx, p) in PROFILES.into_iter().enumerate() {
            let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
                "dlctor-{}-{}",
                std::process::id(),
                idx
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let so = dir.join("dl_ctor.so");
            std::fs::copy(&built, &so).unwrap();
            let mut s = Session::new(p);
            s.val(&format!("invisible(dyn.load({}))", lit(&so)));
            s.val("invisible(gc())");
            assert_eq!(
                s.val(".Call(\"dlctor_vec\", PACKAGE = \"dl_ctor\")"),
                Val::Str(vec!["vctrs_list_of".into(), "vctrs_vctr".into(), "list".into()]),
                "{p:?}"
            );
            assert_eq!(
                s.val(".Call(\"dlctor_sym_name\", PACKAGE = \"dl_ctor\")"),
                Val::Str(vec!["dlctor_static_sym".into()]),
                "{p:?}"
            );
            s.val(&format!("dyn.unload({})", lit(&so)));
            s.val("invisible(gc())");
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}

/// A shared object constructor calling `date()`, `as.POSIXlt(..., tz=...)`,
/// `Sys.setenv(...)`, or `parallel:::mcfork()` fails cleanly under the loader
/// instead of deadlocking on `ENV` / `TzSessionLock` / atfork `prepare`, while
/// `Sys.getenv()` reuses the outer shared `ENV` hold and succeeds.
#[test]
fn a_librarys_constructor_refuses_tz_env_write_and_mcfork_and_allows_getenv() {
    booted(|| {
        let built = support_object("dlctor_guard_test.c", "dl_guard", &[]);
        let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("dlguard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let so = dir.join("dl_guard.so");
        std::fs::copy(&built, &so).unwrap();
        let mut s = Session::new(Profile::Eval);
        s.val("stopifnot(is.function(parallel:::mcfork))");
        s.val("Sys.setenv(ROBIGO_DLGUARD_PROBE = 'ok_from_env')");
        s.val(&format!("invisible(dyn.load({}))", lit(&so)));
        let Val::Str(msgs) = s.val(".Call(\"dlguard_results\", PACKAGE = \"dl_guard\")") else {
            let _ = s.val(&format!("dyn.unload({})", lit(&so)));
            panic!("expected character vector from dlguard_results");
        };
        s.val(&format!("dyn.unload({})", lit(&so)));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(msgs.len(), 5);
        assert!(msgs[0].contains("date() inside a shared library initializer or finalizer"), "date: {}", msgs[0]);
        assert!(
            msgs[1].contains("strptime() inside a shared library initializer or finalizer"),
            "posixlt: {}",
            msgs[1]
        );
        assert!(
            msgs[2].contains("Sys.setenv() inside a shared library initializer or finalizer"),
            "setenv: {}",
            msgs[2]
        );
        assert!(msgs[3].contains("mcfork() inside a shared library initializer or finalizer"), "mcfork: {}", msgs[3]);
        assert_eq!(msgs[4], "ok_from_env", "getenv: {}", msgs[4]);
    });
}

/// Same loader-guard verification on a second (non-home) isolate sharing a
/// thread with a live home isolate, proving `with_env_shared_for` and
/// `with_loader` track the loading isolate rather than the home isolate.
#[test]
fn a_non_home_isolates_constructor_uses_its_own_loader_and_env_hold() {
    booted(|| {
        let built = support_object("dlctor_guard_test.c", "dl_guard", &[]);
        let dir =
            std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("dlguard-nonhome-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let so = dir.join("dl_guard.so");
        std::fs::copy(&built, &so).unwrap();
        // Keep the home isolate live while loading on a second isolate.
        let mut _home = Session::new(Profile::Eval);
        _home.val("Sys.setenv(ROBIGO_DLGUARD_PROBE = 'ok_non_home')");
        let mut s = Session::new(Profile::Eval);
        s.val("stopifnot(is.function(parallel:::mcfork))");
        s.val(&format!("invisible(dyn.load({}))", lit(&so)));
        let Val::Str(msgs) = s.val(".Call(\"dlguard_results\", PACKAGE = \"dl_guard\")") else {
            let _ = s.val(&format!("dyn.unload({})", lit(&so)));
            panic!("expected character vector from dlguard_results");
        };
        s.val(&format!("dyn.unload({})", lit(&so)));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(msgs.len(), 5);
        assert!(msgs[0].contains("date() inside a shared library initializer or finalizer"), "date: {}", msgs[0]);
        assert!(
            msgs[1].contains("strptime() inside a shared library initializer or finalizer"),
            "posixlt: {}",
            msgs[1]
        );
        assert!(
            msgs[2].contains("Sys.setenv() inside a shared library initializer or finalizer"),
            "setenv: {}",
            msgs[2]
        );
        assert!(msgs[3].contains("mcfork() inside a shared library initializer or finalizer"), "mcfork: {}", msgs[3]);
        assert_eq!(msgs[4], "ok_non_home", "getenv: {}", msgs[4]);
    });
}

/// The support objects' cleanup (tests/common's `remove_stale_objects`): a
/// directory another test has just made for its object, still empty, is not
/// stale and stays (CI's cold runs lost such a directory to a parallel test's
/// cleanup, and the compiler then had nowhere to write, #955); an empty one
/// whose own mtime is over a day old, left by a crashed run, goes. (Here, in
/// one test binary, not in every one that declares `mod common`.)
#[test]
fn the_cleanup_keeps_a_new_empty_support_directory_and_removes_an_old_one() {
    let base = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cleanup-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let fresh = base.join("capi_test-fresh-0");
    let old = base.join("capi_test-old-0");
    std::fs::create_dir_all(&fresh).unwrap();
    std::fs::create_dir_all(&old).unwrap();
    let two_days = std::time::Duration::from_secs(2 * 24 * 60 * 60);
    std::fs::File::open(&old).unwrap().set_modified(std::time::SystemTime::now() - two_days).unwrap();
    let keep = base.join("capi_test-keep-0").join("keep.so");
    remove_stale_objects(&base, &keep);
    assert!(fresh.is_dir(), "the cleanup removed a directory made a moment ago");
    assert!(!old.exists(), "the cleanup kept an empty directory over a day old");
    let _ = std::fs::remove_dir_all(&base);
}
