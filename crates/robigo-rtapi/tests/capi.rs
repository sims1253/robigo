#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]
#![allow(clippy::undocumented_unsafe_blocks)]

mod common;
use common::*;
use robigo_rt::Profile;
use robigo_rtapi::{DATA_EXPORTS, EXPORTS, INTERNAL_ENTRIES, Kind, TLS_EXPORTS, libr_stubs};

const PROFILES: [Profile; 2] = [Profile::Eval, Profile::Bc];

// ---- the exports ------------------------------------------------------------

#[test]
fn api_c_reads_the_heaps_layout() {
    robigo_rtapi::check_layout();
}

/// `api.c`'s definitions against GNU R 4.6.2's declarations: compiled with
/// robigo's `Rinternals.h` (GNU R's, then the globals' macros) forced in, a
/// definition whose type differs from GNU R's prototype does not compile.
#[test]
fn api_c_defines_gnu_rs_declarations() {
    let api = root().join("crates/robigo-rtapi/src/api.c");
    let st = std::process::Command::new(std::env::var("CC").unwrap_or_else(|_| "cc".into()))
        .args(["-fsyntax-only", "-std=gnu11", "-Werror", "-DR_NO_REMAP"])
        .args(include_flags())
        .args(["-include", "R.h", "-include", "Rinternals.h", "-include", "R_ext/Rdynload.h"])
        .arg(&api)
        .status()
        .unwrap();
    assert!(st.success(), "api.c disagrees with GNU R's headers");
}

/// The foreman's rule (H2): every export that may collect or exit is
/// entered through a machine entry, whose first instructions push the
/// callee-saved registers C left in place. GNU R's allocating functions are
/// all such entries, or C whose collecting paths are.
#[test]
fn every_allocating_export_has_a_machine_entry() {
    let mut names = std::collections::HashSet::new();
    for e in EXPORTS.iter().chain(INTERNAL_ENTRIES.iter()) {
        assert!(names.insert(e.name), "{} is listed twice", e.name);
        if e.gnu_allocates {
            assert!(e.kind != Kind::Leaf, "{} allocates in GNU R: not a leaf", e.name);
        }
        if let Kind::Entry(n) = e.kind {
            assert!(n <= 5, "{}: class {n}", e.name);
            #[cfg(target_arch = "x86_64")]
            {
                // push rbp; push rbx; push r12; push r13; push r14; push r15
                const PROLOGUE: [u8; 10] = [0x55, 0x53, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57];
                let code = unsafe { std::slice::from_raw_parts(e.addr as *const u8, PROLOGUE.len()) };
                assert_eq!(code, PROLOGUE, "{} is not entered through a machine entry", e.name);
            }
        }
    }
    // the ones the capi cases and the probes call
    for n in [
        "Rf_allocVector",
        "Rf_cons",
        "Rf_lang2",
        "Rf_setAttrib",
        "Rf_eval",
        "R_tryEval",
        "Rf_install",
        "Rf_mkChar",
        "R_RegisterCFinalizerEx",
        "R_MakeWeakRef",
        "R_UnwindProtect",
        "Rf_error",
    ] {
        assert!(names.contains(n), "{n} is not exported");
    }
}

#[test]
fn every_export_is_a_dynamic_symbol() {
    for e in EXPORTS {
        let name = std::ffi::CString::new(e.name).unwrap();
        let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        assert_eq!(p as *const (), e.addr, "{} is not exported from the binary", e.name);
    }
    for &sym in DATA_EXPORTS.iter().chain(TLS_EXPORTS.iter()) {
        let name = std::ffi::CString::new(sym).unwrap();
        let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        assert!(!p.is_null(), "data/TLS symbol {sym} is not exported from the binary");
    }
    // On Linux, test binaries link with `--version-script=rtapi-exports.ver`
    // + `--undefined-version`, so `INTERNAL_ENTRIES` are hidden from `dlsym`
    // even in the test binary. On macOS, test binaries use `-export_dynamic`
    // (ld64 rejects dead-stripped names in `-exported_symbols_list`), while
    // the `robigo-rt` executable itself is gated below via `nm -gU`.
    #[cfg(target_os = "linux")]
    for e in INTERNAL_ENTRIES {
        let name = std::ffi::CString::new(e.name).unwrap();
        let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        assert!(p.is_null(), "internal entry {} leaked into dynamic symbol table", e.name);
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn robigo_rt_dynamic_symbols_match_export_allowlist() {
    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_robigo-rt"));
    let out = std::process::Command::new("python3")
        .arg(root().join("scripts/check-exports.py"))
        .arg("--binary")
        .arg(&bin)
        .args(["--target", "rtapi", "--stats"])
        .output()
        .expect("running scripts/check-exports.py");
    assert!(
        out.status.success(),
        "check-exports.py failed on {}:\n{}\n{}",
        bin.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The libR entries GNU R 4.6.2 offers packages (`crates/robigo-rtapi/libr-4.6.tsv`),
/// the exports and the stubs agree: every function of the table that an
/// installed header declares and no other track owns is a dynamic symbol,
/// which is either robigo's export of that name or its "not implemented yet"
/// stub, and the stubs are exactly those rows. A function no header declares
/// is never a stub. On ELF a stub has an address of its own, so a strong
/// definition missing from `EXPORTS` shows. Where there are no aliases
/// (Mach-O), the table names the symbol itself, which follows a strong
/// definition: there the test cannot tell such a definition from a stub.
#[test]
fn libr_table_exports_and_stubs_agree() {
    let text = std::fs::read_to_string(root().join("crates/robigo-rtapi/libr-4.6.tsv")).unwrap();
    let mut lines = text.lines().filter(|l| !l.starts_with('#'));
    let head: Vec<&str> = lines.next().expect("libr-4.6.tsv has no column header").split('\t').collect();
    let col = |n: &str| head.iter().position(|h| *h == n).unwrap_or_else(|| panic!("libr-4.6.tsv has no column {n}"));
    let (sym, kind, header, owner) = (col("symbol"), col("kind"), col("header"), col("owner"));
    let exports: std::collections::HashMap<&str, *const ()> = EXPORTS.iter().map(|e| (e.name, e.addr)).collect();
    let stubs: std::collections::HashMap<&str, *const ()> = libr_stubs().iter().map(|s| (s.name(), s.stub)).collect();
    let mut want = std::collections::HashSet::new();
    let mut unlisted = Vec::new();
    for line in lines {
        let f: Vec<&str> = line.split('\t').collect();
        assert!(f.len() == head.len(), "libr-4.6.tsv: {line:?} has {} columns", f.len());
        if f[kind] != "function" || f[header].is_empty() || !f[owner].is_empty() {
            assert!(
                !stubs.contains_key(f[sym]),
                "{} is stubbed, but not a header-declared function of no other track",
                f[sym]
            );
            continue;
        }
        want.insert(f[sym]);
        let name = std::ffi::CString::new(f[sym]).unwrap();
        let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) } as *const ();
        assert!(!p.is_null(), "{} is not a dynamic symbol", f[sym]);
        match (exports.get(f[sym]), stubs.get(f[sym])) {
            (Some(&e), _) => assert_eq!(p, e, "{} resolves to something other than its export", f[sym]),
            (None, Some(&s)) if p == s => {}
            (None, Some(_)) => unlisted.push(f[sym]),
            (None, None) => panic!("{} has neither an export nor a stub", f[sym]),
        }
    }
    assert!(unlisted.is_empty(), "defined, but not listed in EXPORTS: {}", unlisted.join(" "));
    for s in stubs.keys() {
        assert!(want.contains(s), "{s} is stubbed but not in the table");
    }
}

#[test]
fn a_libr_stub_raises_not_implemented_yet() {
    let exported: std::collections::HashSet<&str> = EXPORTS.iter().map(|e| e.name).collect();
    let stub = libr_stubs().iter().find(|s| !exported.contains(s.name())).expect("no stub left").name();
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        assert_eq!(
            s.err(&format!(".Call(\"rt_call_entry\", \"{stub}\")")),
            format!("robigo: '{stub}' is not implemented yet")
        );
    });
}

#[test]
fn child_libr_stub_without_isolate() {
    if !in_child() {
        return;
    }
    let exported: std::collections::HashSet<&str> = EXPORTS.iter().map(|e| e.name).collect();
    let stub = libr_stubs().iter().find(|s| !exported.contains(s.name())).expect("no stub left").name();
    let name = std::ffi::CString::new(stub).unwrap();
    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    assert!(!p.is_null(), "{stub} is not a dynamic symbol");
    let f: extern "C" fn() = unsafe { std::mem::transmute(p) };
    std::thread::spawn(move || f()).join().unwrap();
}

/// Where no R error can be raised (a package's own thread), a stub still
/// names its entry: on stderr, before the abort every export makes there.
#[test]
fn a_libr_stub_outside_any_isolate_names_itself() {
    if in_child() {
        return;
    }
    let exported: std::collections::HashSet<&str> = EXPORTS.iter().map(|e| e.name).collect();
    let stub = libr_stubs().iter().find(|s| !exported.contains(s.name())).expect("no stub left").name();
    let (ok, err) = child("child_libr_stub_without_isolate");
    assert!(!ok, "the call went unnoticed");
    assert!(
        err.contains(&format!(
            "robigo: '{stub}' is not implemented yet (called on a thread where no isolate runs C code)"
        )),
        "{err}"
    );
}

// ---- E8 across a C frame ---------------------------------------------------------

#[test]
fn e8_an_on_exit_that_catches_its_own_error_leaves_the_outer_condition_across_a_c_frame() {
    booted(|| {
        for p in PROFILES {
            let mut s = Session::new(p);
            s.val("f <- function() { on.exit(.Call(\"rt_catch_inner\")); .Call(\"rt_error\", \"outer\") }");
            assert_eq!(s.err(".Call(\"rt_eval_call\", f)"), "outer", "{p:?}");
            assert_eq!(s.log(), ["inner caught"], "{p:?}");
        }
    });
}

#[test]
fn e8_an_unwind_protect_cleanup_that_catches_resumes_the_original_continuation() {
    booted(|| {
        for p in PROFILES {
            let mut s = Session::new(p);
            assert_eq!(s.err(".Call(\"rt_unwind_catching_cleanup\")"), "original", "{p:?}");
            assert_eq!(s.log(), ["cleanup: jump", "cleanup: caught its own"], "{p:?}");
        }
    });
}

#[test]
fn e8_a_c_contexts_cend_runs_before_the_jump() {
    booted(|| {
        for p in PROFILES {
            let mut s = Session::new(p);
            assert_eq!(s.err(".Call(\"rt_exec_with_cleanup_fails\")"), "from the body", "{p:?}");
            assert_eq!(s.log(), ["cleanup: before the jump"], "{p:?}");
        }
    });
}

// ---- re-entry --------------------------------------------------------------------

#[test]
fn nested_native_reentry_keeps_every_levels_objects() {
    booted(|| {
        for torture in [false, true] {
            let mut s = Session::new(Profile::Eval);
            s.val("g <- function(n) .Call(\"rt_nested\", g, n)");
            if torture {
                s.cx().gc_torture(1, 0);
            }
            // each level sums 0..63 = 2016
            assert_eq!(s.val("g(30L)"), int(2016 * 31), "torture {torture}");
            s.cx().gc_torture(0, 0);
            assert_eq!(s.cx().pp_top(), 0, "the protect stack is balanced");
        }
    });
}

#[test]
fn vapply_of_a_package_altrep_result_dispatches_as_gnu_r_does() {
    booted(|| {
        for p in PROFILES {
            let mut s = Session::new(p);
            s.val("f <- function(i) .Call(\"rt_altrep_one\"); g <- function(...) .Internal(vapply(1:2, f, 0L, FALSE))");
            for src in ["vapply(1:2, f, 0L)", "g()"] {
                let m = s.err(src);
                assert!(
                    m.contains("cannot access data pointer for this ALTVEC object [class: rt_one, pkg: rtcapi]"),
                    "{p:?} {src}: {m}"
                );
            }
            s.val("fs <- function(i) .Call(\"rt_altrep_str\", as.character(i)); gs <- function(...) .Internal(vapply(1:2, fs, \"\", FALSE))");
            assert_eq!(s.val("vapply(1:2, fs, \"\")"), Val::Str(vec!["1".into(), "2".into()]), "{p:?}");
            assert_eq!(s.val("gs()"), Val::Str(vec!["1".into(), "2".into()]), "{p:?}");
        }
    });
}

#[test]
fn printing_deparsing_and_cat_of_a_package_altrep_vector_match_gnu_r() {
    booted(|| {
        for p in PROFILES {
            let mut s = Session::new(p);
            s.val("z <- .Call(\"rt_altrep_str\", c(\"ff\", \"10\"))");
            s.stdout();
            s.val("print(z)");
            assert_eq!(s.stdout(), "[1] \"ff\" \"10\"\n", "{p:?} print(z)");
            s.val("print(list(a = z))");
            assert_eq!(s.stdout(), "$a\n[1] \"ff\" \"10\"\n\n", "{p:?} print(list(a = z))");
            assert_eq!(s.val("deparse(z)"), Val::Str(vec!["c(\"ff\", \"10\")".into()]), "{p:?} deparse(z)");
            s.val("cat(z)");
            assert_eq!(s.stdout(), "ff 10", "{p:?} cat(z)");
            s.val("cat(\"x\", fill = 20, labels = z)");
            assert_eq!(s.stdout(), "ff x\n", "{p:?} cat labels");
            s.val("cat(\"x\", \"y\", sep = z)");
            assert_eq!(s.stdout(), "xffy", "{p:?} cat sep");
            assert_eq!(
                s.val(".Internal(encodeString(z, 0L, \"\", 0L, TRUE))"),
                Val::Str(vec!["ff".into(), "10".into()]),
                "{p:?} encodeString"
            );
            s.val("x <- c(1, 2); attr(x, \"w\") <- z; print(x)");
            assert_eq!(s.stdout(), "[1] 1 2\nattr(,\"w\")\n[1] \"ff\" \"10\"\n", "{p:?} print attr");
            assert_eq!(
                s.val("x <- c(1, 2); attr(x, \"w\") <- z; deparse(x)"),
                Val::Str(vec!["structure(c(1, 2), w = c(\"ff\", \"10\"))".into()]),
                "{p:?} deparse attr"
            );
            assert_eq!(
                s.val("f <- quote(function(x) x); f[[4]] <- z; deparse(f, control = \"useSource\")"),
                Val::Str(vec!["ff".into(), "10".into(), "".into()]),
                "{p:?} deparse useSource"
            );
            // an S4 object holding a package ALTREP vector in a slot prints as
            // GNU R prints it, without reading the slot
            // (robigo-rt has no asS4 yet: the bit is set from here)
            s.val("o <- 1; attr(o, \"slot\") <- z");
            s.cx()
                .scope(|cx, sc| {
                    let sym = sc.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"o")?.as_ref())))?;
                    let g = sc.root(cx, cx.global_env());
                    let v = sc.capture(cx, |cx, o| cx.find_var(sym, g, o))?;
                    cx.set_s4_bit(v, true);
                    Ok::<_, robigo_rtcore::RError>(())
                })
                .unwrap();
            s.val("print(o)");
            // Printing an environment with an ALTREP-valued attribute must not recurse.
            s.val("e <- new.env(parent = emptyenv()); attr(e, \"w\") <- z; print(e)");
            assert!(s.stdout().contains("attr(,\"w\")\n[1] \"ff\" \"10\"\n"), "{p:?} print env attr");
            // identical(z, z) short-circuits on pointer equality without calling Length/Elt.
            s.val(".Call(\"rt_altrep_length_calls\", z)");
            assert_eq!(s.val("identical(z, z)"), Val::Lgl(vec![1]), "{p:?} identical(z, z)");
            assert_eq!(s.val(".Call(\"rt_altrep_length_calls\", z)"), int(0), "{p:?} identical(z, z) calls");
        }
    });
}

#[test]
fn serialize_list_with_allocating_altrep_state_survives_moving_gc() {
    booted(|| {
        // SAFETY: isolated child process, single test thread, before isolate start.
        unsafe {
            std::env::set_var("ROBIGO_GC_MOVE", "1");
            std::env::set_var("ROBIGO_GC_FREEZE", "0");
        }
        let mut s = Session::new(Profile::Eval);
        s.val("a <- .Call(\"rt_altrep_ser_alloc\"); b <- list(a, c(3L, 4L))");
        s.cx().gc_torture(1, 0);
        assert_eq!(s.val("r <- serialize(b, NULL, version = 3L); u <- unserialize(r); u[[1]]"), Val::Int(vec![11, 22]));
        assert_eq!(s.val("u[[2]]"), Val::Int(vec![3, 4]));
        s.cx().gc_torture(0, 0);
        assert_eq!(s.val(".Call(\"rt_altrep_length_calls\", a)"), int(1), "Serialized_state called once");
    });
}

/// The attribute setters read a package ALTREP vector's length through its
/// class's Length method (GNU R's `xlength`, `ALTREP_LENGTH`), so `names<-`,
/// `dim<-`, `dimnames<-`, `comment<-` and `row.names` take one as GNU R
/// does; where GNU R would read its elements, robigo says it cannot.
#[test]
fn the_attribute_setters_read_a_package_altrep_length() {
    booted(|| {
        for p in PROFILES {
            let mut s = Session::new(p);
            // production identities: a setter writes an unshared package
            // ALTREP vector in place (under ROBIGO_NO_INPLACE it would copy it,
            // through its Duplicate method, which robigo refuses)
            s.cx().set_no_inplace(false);
            s.val("z <- .Call(\"rt_altrep_str\", c(\"ff\", \"10\"))");
            s.val("zi <- .Call(\"rt_altrep_int\", 5:6); zr <- .Call(\"rt_altrep_real\", c(1, 2, 1))");
            s.val("zl <- .Call(\"rt_altrep_list\", list(c(\"a\", \"b\"), NULL))");
            for (src, want) in [
                ("x <- c(1, 2); names(x) <- z; length(names(x))", int(2)),
                ("x <- c(1, 2); attr(x, \"names\") <- z; length(names(x))", int(2)),
                ("x <- c(1, 2); dim(x) <- 2L; names(x) <- z; length(dimnames(x)[[1]])", int(2)),
                ("m <- matrix(1:4, 2); dimnames(m) <- list(z, NULL); length(dimnames(m)[[1]])", int(2)),
                ("x <- c(1, 2); comment(x) <- z; length(attr(x, \"comment\"))", int(2)),
                ("x <- c(1, 2); class(x) <- character(0); length(x)", int(2)),
                ("d <- list(1:2); attr(d, \"row.names\") <- zi; length(attr(d, \"row.names\"))", int(2)),
                (
                    "y <- .Call(\"rt_altrep_str\", c(\"ff\", \"10\")); names(y) <- c(\"a\", \"b\"); length(names(y))",
                    int(2),
                ),
                ("y <- .Call(\"rt_altrep_str\", c(\"ff\", \"10\")); dim(y) <- 2L; dim(y)", int(2)),
                ("x <- c(1, 2); attr(x, \"names\") <- zi; names(x)", Val::Str(vec!["5".into(), "6".into()])),
                (
                    "m <- matrix(1:4, 2); dimnames(m) <- list(zi, NULL); dimnames(m)[[1]]",
                    Val::Str(vec!["5".into(), "6".into()]),
                ),
                ("y <- z; names(y) <- c(\"a\", \"b\"); names(y)", Val::Str(vec!["a".into(), "b".into()])),
                ("x <- c(1, 2); names(x) <- z; deparse(x)", Val::Str(vec!["c(ff = 1, \"10\" = 2)".into()])),
            ] {
                assert_eq!(s.val(src), want, "{p:?} {src}");
            }
            s.stdout();
            s.val(
                "dn <- list(c(\"a\", \"b\")); names(dn) <- .Call(\"rt_altrep_str\", \"axis\"); \
                 x <- 1:2; dim(x) <- 2L; dimnames(x) <- dn; print(x)",
            );
            assert_eq!(s.stdout(), "axis\na b \n1 2 \n", "{p:?} 1d dimnames with altrep names");
            s.val(
                "dn <- list(c(\"a\", \"b\"), NULL); names(dn) <- z; \
                 m <- matrix(1:4, 2); dimnames(m) <- dn; print(m)",
            );
            assert_eq!(
                s.stdout(),
                "   10\nff  [,1] [,2]\n  a    1    3\n  b    2    4\n",
                "{p:?} 2d dimnames with altrep names"
            );
            s.val("x <- c(1, 2); names(x) <- z; print(x)");
            assert_eq!(s.stdout(), "ff 10 \n 1  2 \n", "{p:?} print with altrep names");
            s.val("m <- matrix(1:4, 2); dimnames(m) <- list(z, NULL); print(m)");
            assert_eq!(s.stdout(), "   [,1] [,2]\nff    1    3\n10    2    4\n", "{p:?} print with altrep dimnames");
            for (src, want) in [
                ("x <- c(1, 2); attr(x, \"names\") <- pairlist(z)", "incompatible 'names' argument"),
                ("x <- c(1, 2, 3); names(x) <- z", "recycling package ALTREP names is not implemented yet"),
                ("x <- pairlist(a = 1, b = 2); names(x) <- z", "package ALTREP names of a pairlist or call"),
                ("x <- c(1, 2); class(x) <- z", "a package ALTREP class attribute is not implemented yet"),
                ("m <- matrix(1:4, 2); dimnames(m) <- zl", "a package ALTREP list as dimnames is not implemented yet"),
                ("x <- 1:3; attr(x, \"tsp\") <- zr", "a package ALTREP 'tsp' attribute is not implemented yet"),
                (
                    "d <- list(1:2); attr(d, \"row.names\") <- .Call(\"rt_altrep_real\", c(NA, -2))",
                    "row names from a package ALTREP double vector is not implemented yet",
                ),
                // the length GNU R reads, not 1
                ("x <- 1; names(x) <- z", "'names' attribute [2] must be the same length as the vector [1]"),
                (
                    "y <- .Call(\"rt_altrep_str\", c(\"ff\", \"10\")); dim(y) <- 3L",
                    "dims [product 3] do not match the length of object [2]",
                ),
                ("x <- 1:2; attr(x, \"tsp\") <- zi", "'tsp' attribute must be numeric of length three"),
            ] {
                let m = s.err(src);
                assert!(m.contains(want), "{p:?} {src}: {m}");
            }
        }
    });
}

/// datetime.c's builtins read a package ALTREP input (`x`, `tz`, `format`,
/// a component, the names, the `tzone` attribute) where GNU R runs its
/// class's methods: robigo says it cannot, at that point in GNU R's order
/// of checks; a numeric one GNU R's type check refuses first.
#[test]
fn the_datetime_builtins_refuse_a_package_altrep_input() {
    booted(|| {
        for p in PROFILES {
            let mut s = Session::new(p);
            s.cx().set_no_inplace(false);
            s.val("zi <- .Call(\"rt_altrep_int\", 5:6); zr <- .Call(\"rt_altrep_real\", c(1, 2, 1))");
            s.val("lt0 <- .Internal(as.POSIXlt(0, \"UTC\"))");
            for (src, want) in [
                // datetime.c's XLENGTH(x) after the time zone's checks
                (
                    ".Internal(as.POSIXlt(zr, \"UTC\"))",
                    "as.POSIXlt() of a package ALTREP vector is not implemented yet",
                ),
                (
                    ".Internal(Date2POSIXlt(zr, \"UTC\"))",
                    "Date2POSIXlt() of a package ALTREP vector is not implemented yet",
                ),
                (
                    "lt <- .Internal(as.POSIXlt(0, \"UTC\")); lt$min <- zi; .Internal(POSIXlt2Date(lt))",
                    "POSIXlt2Date() of a \"POSIXlt\" list with a package ALTREP component is not implemented yet",
                ),
                (
                    "lt <- .Internal(as.POSIXlt(0, \"UTC\")); lt$isdst <- zi; .Internal(as.POSIXct(lt, \"UTC\"))",
                    "as.POSIXct() of a \"POSIXlt\" list with a package ALTREP component is not implemented yet",
                ),
                (
                    ".Internal(Date2POSIXlt(0, .Call(\"rt_altrep_str\", \"UTC\")))",
                    "Date2POSIXlt() of a package ALTREP 'tz' is not implemented yet",
                ),
                (
                    ".Internal(as.POSIXlt(0, .Call(\"rt_altrep_str\", \"UTC\")))",
                    "a package ALTREP 'tz' is not implemented yet",
                ),
                // isString first: a numeric one is invalid, its methods not run
                (".Internal(as.POSIXlt(0, zi))", "invalid 'tz' value"),
                (".Internal(Date2POSIXlt(0, zi))", "invalid 'tz' value"),
                (
                    ".Internal(strptime(.Call(\"rt_altrep_str\", \"2000-01-01\"), \"%Y-%m-%d\", \"UTC\"))",
                    "strptime() of a package ALTREP 'x' is not implemented yet",
                ),
                (
                    ".Internal(strptime(\"2000-01-01\", .Call(\"rt_altrep_str\", \"%Y-%m-%d\"), \"UTC\"))",
                    "strptime() of a package ALTREP 'format' is not implemented yet",
                ),
                (
                    "lt <- .Internal(as.POSIXlt(0, \"UTC\")); attr(lt, \"tzone\") <- .Call(\"rt_altrep_str\", \"UTC\"); \
                 .Internal(as.POSIXct(lt, \"UTC\"))",
                    "a \"POSIXlt\" list whose 'tzone' is a package ALTREP vector is not implemented yet",
                ),
                (
                    ".Internal(as.POSIXct(.Call(\"rt_altrep_list\", unclass(lt0)), \"UTC\"))",
                    "a package ALTREP \"POSIXlt\" list is not implemented yet",
                ),
                (
                    "lt <- unclass(lt0); names(lt) <- .Call(\"rt_altrep_str\", names(lt)); .Internal(as.POSIXct(lt, \"UTC\"))",
                    "a \"POSIXlt\" list whose names are a package ALTREP vector is not implemented yet",
                ),
                (
                    "x <- \"2000-01-01\"; names(x) <- .Call(\"rt_altrep_str\", \"a\"); \
                 .Internal(strptime(x, c(\"%Y-%m-%d\", \"%Y\"), \"UTC\"))",
                    "recycling package ALTREP names is not implemented yet",
                ),
                (
                    ".Internal(format.POSIXlt(lt0, .Call(\"rt_altrep_str\", \"%Y\"), FALSE, 0L))",
                    "format.POSIXlt() of a package ALTREP 'format' is not implemented yet",
                ),
                (
                    "lt <- lt0; y <- lt$year; names(y) <- .Call(\"rt_altrep_str\", \"a\"); lt$year <- y; \
                 .Internal(format.POSIXlt(lt, \"%Y\", FALSE, 0L))",
                    "format.POSIXlt() of year names that are a package ALTREP vector is not implemented yet",
                ),
            ] {
                let m = s.err(src);
                assert!(m.contains(want), "{p:?} {src}: {m}");
            }
        }
    });
}

#[test]
fn the_attribute_setters_call_the_length_method_as_gnu_r_does() {
    booted(|| {
        for p in PROFILES {
            let mut s = Session::new(p);
            // production identities: a setter writes an unshared package
            // ALTREP vector in place (under ROBIGO_NO_INPLACE it would copy it,
            // through its Duplicate method, which robigo refuses)
            s.cx().set_no_inplace(false);
            for (setup, assign, calls) in [
                ("x <- c(1, 2); z <- .Call(\"rt_altrep_str\", c(\"a\", \"b\"))", "names(x) <- z", 2),
                ("x <- 1; z <- .Call(\"rt_altrep_str\", c(\"a\", \"b\"))", "names(x) <- z", 3),
                ("y <- .Call(\"rt_altrep_str\", c(\"a\", \"b\"))", "names(y) <- c(\"u\", \"v\")", 2),
                ("y <- .Call(\"rt_altrep_str\", c(\"a\", \"b\"))", "attr(y, \"names\") <- pairlist(\"u\", \"v\")", 6),
                ("y <- .Call(\"rt_altrep_str\", c(\"a\", \"b\"))", "dim(y) <- 2L", 1),
                (
                    "m <- matrix(1:4, 2); z <- .Call(\"rt_altrep_str\", c(\"a\", \"b\"))",
                    "dimnames(m) <- list(z, NULL)",
                    2,
                ),
                (
                    "m <- matrix(1:6, 3); z <- .Call(\"rt_altrep_str\", c(\"a\", \"b\"))",
                    "dimnames(m) <- list(z, NULL)",
                    2,
                ),
                ("x <- 1; z <- .Call(\"rt_altrep_str\", c(\"a\", \"b\"))", "comment(x) <- z", 2),
                ("d <- list(1:2); z <- .Call(\"rt_altrep_int\", 5:6)", "attr(d, \"row.names\") <- z", 0),
                ("x <- 1:2; z <- .Call(\"rt_altrep_int\", 5:6)", "attr(x, \"tsp\") <- z", 1),
                // isVectorizable stops at the first element longer than 1
                (
                    "x <- c(1, 2); z <- .Call(\"rt_altrep_str\", c(\"a\", \"b\"))",
                    "attr(x, \"names\") <- pairlist(z, z)",
                    1,
                ),
            ] {
                s.val(setup);
                let v = if setup.starts_with("y <-") { "y" } else { "z" };
                s.val(&format!(".Call(\"rt_altrep_length_calls\", {v})"));
                // (an error or not: GNU R's count is the same either way; NULL
                // last, so that describing the result reads no length)
                let _ = s.run(&format!("{assign}; NULL"));
                assert_eq!(
                    s.val(&format!(".Call(\"rt_altrep_length_calls\", {v})")),
                    int(calls),
                    "{p:?} {setup}; {assign}"
                );
            }
        }
    });
}

#[test]
fn cpp11s_cleanup_longjmp_past_r_unwind_protect() {
    booted(|| {
        for p in PROFILES {
            let mut s = Session::new(p);
            s.val("token <- .Call(\"rt_make_token\")");
            for i in 0..20 {
                assert_eq!(s.err(&format!(".Call(\"rt_cpp11\", token, \"cpp11 {i}\")")), format!("cpp11 {i}"), "{p:?}");
                assert_eq!(s.log(), ["longjmp landed, stack as before"], "{p:?}");
                assert_eq!(s.val(".Call(\"rt_collect\")"), int(1));
            }
            assert_eq!(s.cx().pp_top(), 0);
        }
    });
}

// ---- L8 ----------------------------------------------------------------------------

#[test]
fn pin_premature_no_argument_is_finalized_during_an_export() {
    booted(|| {
        for p in PROFILES {
            let mut s = Session::new(p);
            s.val("renv <- new.env()");
            s.cx().gc_torture(1, 0);
            let v = s.val(".Call(\"capi_pp_probe\", renv)");
            s.cx().gc_torture(0, 0);
            assert_eq!(v, Val::Lgl(vec![0; 7]), "{p:?}");
        }
    });
}

#[test]
fn pin_extbuf_is_finalized_as_gnu_r_finalizes_it() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        assert_eq!(s.val(".Call(\"capi_eb_probe\")"), Val::Lgl(vec![1, 1]));
    });
}

#[test]
fn quiet_reads_and_their_fallbacks_under_torture() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        s.val("df <- data.frame(x=1:3); a <- array(1:2, 2L, list(c('x','y'))); p <- pairlist(x=1,y=2)");
        s.cx().gc_torture(1, 0);
        let yes = Val::Lgl(vec![1]);
        for (src, expected) in [
            ("df, quote(row.names)", Val::Int(vec![1, 2, 3])),
            ("a, quote(names)", Val::Str(vec!["x".into(), "y".into()])),
            ("p, quote(names)", Val::Str(vec!["x".into(), "y".into()])),
            ("df, 'names'", str1("x")),
            ("df, quote(missing)", Val::Null),
            ("NULL, quote(names)", Val::Null),
            ("1:10, quote(names)", Val::Null),
        ] {
            assert_eq!(s.val(&format!(".Call('rt_quiet_attr', {src})")), expected, "{src}");
        }
        s.val("row.names(df) <- c('a','b','c')");
        assert_eq!(
            s.val(".Call('rt_quiet_attr', df, quote(row.names))"),
            Val::Str(vec!["a".into(), "b".into(), "c".into()])
        );
        assert_eq!(s.val(".Call('rt_quiet_mutate', 'probe', 42L)"), yes);
        assert_eq!(s.val(".Call('rt_quiet_cache', 4L)"), yes);
        for (i, msg) in [
            "attempt to use zero-length variable name",
            "variable names are limited to 10000 bytes",
            "embedded nul in string: 'a\\0b'",
            "negative length vectors are not allowed",
        ]
        .iter()
        .enumerate()
        {
            assert!(s.err(&format!(".Call('rt_quiet_cache', {i}L)")).contains(msg), "{i}");
        }
        assert_eq!(s.val(".Call('rt_quiet_coerce', TRUE, 0L)"), int(1));
        assert_eq!(s.val(".Call('rt_quiet_coerce', 1:10, 0L)"), int(1));
        assert_eq!(s.val(".Call('rt_quiet_coerce', -3L, 2L)"), yes);
        assert_eq!(s.val(".Call('rt_quiet_coerce', -3L, 3L)"), yes);
        assert_eq!(s.val("is.na(.Call('rt_quiet_coerce', NA_integer_, 1L))"), yes);
        assert_eq!(s.val("is.nan(.Call('rt_quiet_coerce', NA_integer_, 1L))"), Val::Lgl(vec![0]));
        assert_eq!(s.val("is.nan(.Call('rt_quiet_coerce', NaN, 1L))"), yes);
        assert!(s.err(".Call('rt_quiet_coerce', c(1L,2L), 3L)").contains("length = 2"));
        for x in ["NA_integer_", "NA_real_", "NaN", "logical(0)", "list(1)", "NULL"] {
            assert_eq!(s.val(&format!(".Call('rt_quiet_coerce', {x}, 2L)")), Val::Lgl(vec![i32::MIN]));
            assert!(s.err(&format!(".Call('rt_quiet_coerce', {x}, 3L)")).contains("NA in coercion to boolean"));
        }
        s.cx().gc_torture(0, 0);
    });
}

#[test]
fn paths_gnu_r_serves_without_allocating_never_collect() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        s.val(
            "bound <- 1; v <- c(a = 1); plain <- c(1L, 2L); d <- structure(list(), row.names = c(\"a\", \"b\")); \
             cls <- structure(1, class = \"mycls\"); cls2 <- structure(1, class = \"mycls\"); \
             kn <- \"names\"; r_cached <- 1.5; .tmp <- paste0(r_cached); \
             act_fn <- function(v) 1L; makeActiveBinding(\"act_bound\", act_fn, globalenv()); \
             .Call(\"rt_register_dummy_callable\"); n <- \"no.one.has.this.name\"",
        );
        s.cx().gc_torture(1, 0);
        for (what, x) in [
            ("install known", "1"),
            ("mkChar cached", "1"),
            ("mkCharLenCE cached", "1"),
            ("ScalarLogical", "1"),
            ("setAttrib existing", "v"),
            ("getAttrib row.names", "d"),
            ("getAttrib absent", "v"),
            ("defineVar bound", "v"),
            ("PROTECT", "v"),
            ("type2char known", "1"),
            ("type2rstr known", "1"),
            ("asChar string", "kn"),
            ("asChar cached real", "r_cached"),
            ("installChar known", "kn"),
            ("shallow dup no attrib", "plain"),
            ("classgets replace", "cls"),
            ("classgets remove null", "cls2"),
            ("namesgets replace", "v"),
            ("makeActiveBinding existing", "act_fn"),
            ("getCCallable hit", "1"),
            ("data_class single", "cls"),
            ("getBindingType", "1"),
            ("getRegisteredNamespace known", "1"),
            ("namespaceSpec base", "1"),
            ("getAttribCount", "v"),
            ("hasAttrib sym", "v"),
            ("expandFileName", "1"),
        ] {
            assert_eq!(
                s.val(&format!(".Call(\"rt_collects_in\", \"{what}\", {x})")),
                Val::Lgl(vec![0]),
                "{what} collected"
            );
        }
        for (what, x) in [
            ("new name", "n"),
            ("cons", "v"),
            ("tryEval constant", "1L"),
            ("namesgets null", "v"),
            ("allocResizable", "1"),
            ("duplicateAsResizable", "plain"),
            ("allocMatrix", "1"),
            ("mkNamed", "1"),
            ("list5", "v"),
            ("list6", "v"),
            ("lang5", "v"),
            ("lang6", "v"),
            ("ScalarRaw", "1"),
            ("ScalarComplex", "1"),
            ("mkClosure", "1"),
            ("getAttribNames", "v"),
        ] {
            assert_eq!(
                s.val(&format!(".Call(\"rt_collects_in\", \"{what}\", {x})")),
                Val::Lgl(vec![1]),
                "{what} did not"
            );
        }
        s.cx().gc_torture(0, 0);
    });
}

/// An `R_alloc` block is C's: its address stays valid across a full
/// collection (under `ROBIGO_GC_MOVE=1` the debug collector must not move
/// it).
#[test]
fn an_r_alloc_block_keeps_its_address_across_a_collection() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        assert_eq!(s.val(".Call(\"rt_r_alloc_survives\")"), Val::Lgl(vec![1]));
    });
}

/// An element C reads straight out of a payload (`DATAPTR_RO(x)[0]`, from
/// any of the three accessors) and keeps across a collection stays where
/// it was under `ROBIGO_GC_MOVE=1`: api.c marks each element of a list's,
/// a character vector's, an expression vector's or a weak reference's
/// payload as C's when it hands the payload out (#1073). The elements are made at run time, so they are ordinary
/// movable objects. The session moves from its heap's creation, the boot
/// heap's freeze off, as rt-ci's moving step runs (the mover cannot start
/// after the freeze).
#[test]
fn an_element_read_out_of_a_payload_does_not_move() {
    booted(|| {
        // SAFETY: the booted child runs this test alone, on its one test
        // thread, before the isolate reads the variables
        unsafe {
            std::env::set_var("ROBIGO_GC_MOVE", "1");
            std::env::set_var("ROBIGO_GC_FREEZE", "0");
        }
        let mut s = Session::new(Profile::Eval);
        // (a fresh vector and fresh elements for each call: an earlier
        // call's marks must not stand in for this accessor's)
        for how in 0..3 {
            for x in [
                format!("list(seq_len(3) + {how}, 2)"),
                format!("paste0(c(\"a{how}\", \"b\"), seq_len(2))"),
                format!("expression(f({how}, x))"),
            ] {
                assert_eq!(
                    s.val(&format!(".Call(\"rt_payload_element_stays\", {x}, {how}L)")),
                    Val::Lgl(vec![1]),
                    "{x}, accessor {how}"
                );
            }
            assert_eq!(
                s.val(&format!("v <- seq_len(3) + {how}; .Call(\"rt_weakref_value_stays\", v, {how}L)")),
                Val::Lgl(vec![1]),
                "a weak reference's value, accessor {how}"
            );
        }
    });
}

// ---- misuse --------------------------------------------------------------------------

fn child(name: &str) -> (bool, String) {
    child_with(name, &[])
}

fn child_with(name: &str, env: &[(&str, &str)]) -> (bool, String) {
    let (ok, _out, err) = child_with_output(name, env);
    (ok, err)
}

fn child_with_output(name: &str, env: &[(&str, &str)]) -> (bool, String, String) {
    // (libtest's name for it: with this file's module path in tests/all.rs)
    let module = module_path!().split_once("::").map_or("", |(_, m)| m);
    let name = if module.is_empty() { name.to_owned() } else { format!("{module}::{name}") };
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture", "--test-threads=1"])
        .env("ROBIGO_RTAPI_CHILD", "1")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn in_child() -> bool {
    std::env::var_os("ROBIGO_RTAPI_CHILD").is_some()
}

/// Child: isolate A's object handed by C to an export of isolate B. Two
/// isolates without base ([`Session::bare`]): two booted ones could not both
/// start where the C library is older than glibc 2.41 (CI's), whose second
/// start's system profile `Sys.setenv` is refused while the first lives.
#[test]
fn child_cross_isolate_object() {
    if !in_child() {
        return;
    }
    let mut a = Session::bare(Profile::Eval);
    let mut b = Session::bare(Profile::Eval);
    a.val(".Call(\"rt_stash\")");
    b.val(".Call(\"rt_use_stash\")");
}

/// An object of one isolate rooted by an export running in another is
/// caught in release builds, and stops the process (an export cannot
/// unwind into C).
#[test]
fn an_object_of_another_isolate_is_refused_by_the_exports() {
    if in_child() {
        return;
    }
    let (ok, err) = child("child_cross_isolate_object");
    assert!(!ok, "the misuse went unnoticed");
    assert!(err.contains("robigo: an object of another isolate"), "{err}");
}

#[test]
fn child_export_without_isolate() {
    if !in_child() {
        return;
    }
    let so = std::ffi::CString::new(support_so().display().to_string()).unwrap();
    let h = unsafe { libc::dlopen(so.as_ptr(), libc::RTLD_NOW) };
    assert!(!h.is_null());
    let f = unsafe { libc::dlsym(h, c"rt_outside".as_ptr()) };
    assert!(!f.is_null(), "rt_outside is not exported from the support library");
    let f: extern "C" fn() -> usize = unsafe { std::mem::transmute(f) };
    std::thread::spawn(move || f()).join().unwrap();
}

#[test]
fn an_export_outside_any_isolate_aborts_with_a_message() {
    if in_child() {
        return;
    }
    let (ok, err) = child("child_export_without_isolate");
    assert!(!ok);
    assert!(err.contains("no isolate runs C code"), "{err}");
}

#[test]
fn child_home_thread_outside_an_entry() {
    if !in_child() {
        return;
    }
    let name = std::env::var("ROBIGO_RTAPI_CHILD_FN").unwrap();
    let _s = Session::bare(Profile::Eval);
    let so = std::ffi::CString::new(support_so().display().to_string()).unwrap();
    let h = unsafe { libc::dlopen(so.as_ptr(), libc::RTLD_NOW) };
    assert!(!h.is_null());
    let sym = std::ffi::CString::new(name).unwrap();
    let f = unsafe { libc::dlsym(h, sym.as_ptr()) };
    assert!(!f.is_null(), "{sym:?} is not exported from the support library");
    let f: extern "C" fn() -> usize = unsafe { std::mem::transmute(f) };
    f();
}

#[test]
fn the_quiet_constructors_abort_outside_a_native_entry() {
    if in_child() {
        return;
    }
    for f in
        ["rt_home_alloc_vector", "rt_home_scalar_logical", "rt_home_interrupt", "rt_home_install", "rt_home_get_attrib"]
    {
        let (ok, err) = child_with("child_home_thread_outside_an_entry", &[("ROBIGO_RTAPI_CHILD_FN", f)]);
        assert!(!ok, "{f}: the call outside a native entry went unnoticed");
        assert!(err.contains("robigo: a C API function was called outside a native call"), "{f}: {err}");
    }
}

// ---- errors, warnings, the protect stack -----------------------------------------------

#[test]
fn accessor_errors_are_gnu_rs() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        assert_eq!(
            s.err(".Call(\"rt_integer_of\", \"a\")"),
            "INTEGER() can only be applied to a 'integer', not a 'character'"
        );
        assert_eq!(s.err(".Call(\"rt_over_unprotect\")"), "unprotect(): only 0 protected items");
        assert_eq!(s.err(".Call(\"nope\")"), "C symbol name \"nope\" not in load table");
        assert_eq!(
            s.err(".Call(\"rt_noop3\", 1, 2, 3, PACKAGE = \"other\")"),
            "\"rt_noop3\" not available for .Call() for package \"other\""
        );
        assert_eq!(s.val(".Call(\"rt_warn\")"), int(1));
        let many = vec!["1"; 66].join(", ");
        assert_eq!(s.err(&format!(".Call(\"rt_noop3\", {many})")), "too many arguments in foreign function call");
        assert_eq!(s.val(&format!(".Call(\"rt_noop3\", {})", vec!["1"; 65].join(", "))), Val::Null);
    });
}

/// `coerceVector` to a code no type names, below 256 too (30 is NEWSXP):
/// type2char's warning first wherever the error names the target, not for
/// an environment, whose error does not; and a pairlist that GNU R
/// allocates the target for first (allocVector's error, a named target's
/// too).
// R: coerce.c:coerceVector, coerce.c:coercePairList, memory.c:allocVector3
#[test]
fn coerce_vector_to_an_unnamed_type_warns_as_type2char_does() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        s.stderr();
        let run = |s: &mut Session, x: &str, t: u32| {
            s.val(&format!(
                "w <- character(); tryCatch(withCallingHandlers(.Call(\"rt_coerce_to\", {x}, {t}), \
             warning = function(c) {{ w <<- c(w, conditionMessage(c)); invokeRestart(\"muffleWarning\") }}), \
             error = function(e) c(w, conditionMessage(e)))"
            ))
        };
        assert_eq!(
            run(&mut s, "1:2", 30),
            Val::Str(vec![
                "type 30 is unimplemented in 'type2char'".into(),
                "cannot coerce type 'integer' to vector of type 'unknown type #30'".into(),
            ])
        );
        assert_eq!(
            run(&mut s, "new.env()", 30),
            Val::Str(vec!["environments cannot be coerced to other types".into()])
        );
        assert_eq!(
            run(&mut s, "pairlist(1, 2)", 30),
            Val::Str(vec![
                "type 30 is unimplemented in 'type2char'".into(),
                "invalid type/length (unknown type #30/2) in vector allocation".into(),
            ])
        );
        // intCHARSXP (73): allocVector allocates it, so coercePairList's own
        // error, without a warning; an atomic source still names it
        assert_eq!(
            run(&mut s, "pairlist(1)", 73),
            Val::Str(vec!["unimplemented type 'pairlist' in 'coercePairList'\n".into()])
        );
        assert_eq!(
            run(&mut s, "1:2", 73),
            Val::Str(vec![
                "type 73 is unimplemented in 'type2char'".into(),
                "cannot coerce type 'integer' to vector of type 'unknown type #73'".into(),
            ])
        );
        // a vectorizable list, as a pairlist: allocVector first
        assert_eq!(
            run(&mut s, "list(1)", 73),
            Val::Str(vec!["unimplemented type 'list' in 'coerceVectorList'\n".into()])
        );
        assert_eq!(
            run(&mut s, "list(1)", 30),
            Val::Str(vec![
                "type 30 is unimplemented in 'type2char'".into(),
                "invalid type/length (unknown type #30/1) in vector allocation".into(),
            ])
        );
        // a named type GNU R cannot allocate: allocVector's error, no warning
        assert_eq!(
            run(&mut s, "pairlist(1)", 3),
            Val::Str(vec!["invalid type/length (closure/1) in vector allocation".into()])
        );
    });
}

/// `allocVector` of a code no type names: type2char's warning, then GNU
/// R's "invalid type/length" naming the caller's code (30 is NEWSXP, in the
/// table without a name; 999 is past it, named as given).
// R: memory.c:allocVector3, util.c:type2char
#[test]
fn alloc_vector_of_an_unknown_type_names_the_callers_code() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        s.stderr();
        for t in [30, 999] {
            assert_eq!(
                s.val(&format!(
                    "w <- NULL; tryCatch(withCallingHandlers(.Call(\"rt_alloc_type\", {t}, 1), \
                 warning = function(c) {{ w <<- conditionMessage(c); invokeRestart(\"muffleWarning\") }}), \
                 error = function(e) c(w, conditionMessage(e)))"
                )),
                Val::Str(vec![
                    format!("type {t} is unimplemented in 'type2char'"),
                    format!("invalid type/length (unknown type #{t}/1) in vector allocation"),
                ])
            );
        }
        // a type that has a name keeps it, without a warning
        assert_eq!(
            s.val("tryCatch(.Call(\"rt_alloc_type\", 8, 1), error = function(e) conditionMessage(e))"),
            Val::Str(vec!["invalid type/length (builtin/1) in vector allocation".into()])
        );
    });
}

/// `coerceVector` to a type code no SEXPTYPE has, past robigo's `u8`
/// codes: COERCE_ERROR names the code the caller gave, after type2char's
/// warning (GNU R reads past its type table for such a code, so no oracle
/// case records it).
#[test]
fn coerce_vector_to_an_unknown_type_names_the_callers_code() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        s.stderr();
        assert_eq!(s.val(".Call(\"rt_coerce_to\", 1:2, 14)"), Val::Real(vec![1.0, 2.0]));
        assert_eq!(
            s.val(
                "w <- NULL; tryCatch(withCallingHandlers(.Call(\"rt_coerce_to\", 1:2, 999), \
             warning = function(c) { w <<- conditionMessage(c); invokeRestart(\"muffleWarning\") }), \
             error = function(e) c(w, conditionMessage(e)))"
            ),
            Val::Str(vec![
                "type 999 is unimplemented in 'type2char'".into(),
                "cannot coerce type 'integer' to vector of type 'unknown type #999'".into(),
            ])
        );
        // the warning was muffled and the error caught: nothing reached the console
        assert_eq!(s.stderr(), "");
    });
}

/// eval.c's `check_stack_balance` after a `.Call` that leaves an object
/// protected: GNU R's warnings with GNU R's depths, the `.Call`'s and then
/// the enclosing builtin's, for an `eval` of the call at the top level
/// with nothing protected (an embedder's `Rf_eval`; Rscript's REPL
/// protects its statement first, tests/rt/capi/ppacct-*.R).
#[test]
fn an_unbalanced_routine_gets_the_stack_imbalance_warning() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        s.stderr();
        s.val("invisible(.Call(\"rt_stash\"))");
        assert_eq!(s.stderr(), "");
        s.val("invisible(.Call(\"rt_leave_protected\"))");
        assert_eq!(
            s.stderr(),
            "Warning: stack imbalance in '.Call', 2 then 3\nWarning: stack imbalance in 'invisible', 1 then 2\n"
        );
    });
}

/// `R_UnwindProtect` with `R_NilValue` for its continuation, which is not
/// the `NULL` that asks for one (context.c): GNU R calls `fun`, then its
/// `SETCAR(cont, result)` fails with "bad value", and the cleanup never
/// runs.
#[test]
fn unwind_protect_with_r_nil_value_is_setcars_bad_value() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        s.log();
        assert_eq!(s.err(".Call(\"rt_unwind_nil\")"), "bad value");
        assert_eq!(s.log(), ["fun"]);
    });
}

/// `error()` formats into `min(BUFSIZE, R_WarnLength)` bytes, and
/// `R_WarnLength` is `options(warning.length)`: 999 characters at the
/// default 1000, all 1500 at 2000.
#[test]
fn errors_from_c_are_bounded_by_warning_length() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        assert_eq!(s.err(".Call(\"rt_error_n\", 1500L)").len(), 999);
        s.val("invisible(options(warning.length = 2000L))");
        assert_eq!(s.err(".Call(\"rt_error_n\", 1500L)").len(), 1500);
    });
}

#[test]
fn rprintf_writes_a_long_text_whole() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        s.cx().flush_console();
        s.out.take();
        s.val("invisible(.Call(\"rt_print_n\", 20000L))");
        s.cx().flush_console();
        let out = s.out.take();
        assert_eq!(out.len(), 20000);
        assert!(out.iter().all(|&b| b == b'x'));
    });
}

#[test]
fn a_package_altrep_index_matrix_is_not_implemented_yet() {
    booted(|| {
        for p in PROFILES {
            let mut s = Session::new(p);
            // production identities: `dim<-` writes an unshared package ALTREP
            // vector in place (under ROBIGO_NO_INPLACE it would copy it, through
            // its Duplicate method, which robigo refuses)
            s.cx().set_no_inplace(false);
            s.val("x <- matrix(1:4, 2, dimnames = list(c(\"a\", \"b\"), c(\"c\", \"d\")))");
            s.val("mi <- .Call(\"rt_altrep_int\", c(1L, 2L)); dim(mi) <- c(1L, 2L)");
            s.val("mr <- .Call(\"rt_altrep_real\", c(1, 2)); dim(mr) <- c(1L, 2L)");
            s.val("ms <- .Call(\"rt_altrep_str\", c(\"a\", \"d\")); dim(ms) <- c(1L, 2L)");
            for m in ["mi", "mr", "ms"] {
                for src in [format!("x[{m}]"), format!("y <- x; y[{m}] <- 0L")] {
                    let e = s.err(&src);
                    assert!(
                        e.contains("robigo: subscripting with an ALTREP object is not implemented yet"),
                        "{p:?} {src}: {e}"
                    );
                }
            }
        }
    });
}

/// Byte code whose constants are a package ALTREP list translates without
/// reading them where its instructions do not (`LDNULL; RETURN`): the
/// translator reads a constant only where an instruction names it, never the
/// list's length from its header (an ALTREP list's is its class's Length
/// method). A guard against a constants-pool capacity hint, which a review
/// found unsafe for NULL, ALTREP and long lists, and which was dropped.
#[test]
fn byte_code_with_altrep_constants_translates() {
    booted(|| {
        for p in PROFILES {
            let mut s = Session::new(p);
            s.val("k <- .Call(\"rt_altrep_list\", list(NULL))");
            assert_eq!(
                s.val("f <- .Internal(bcClose(NULL, .Internal(mkCode(c(12L, 17L, 1L), k)), globalenv())); f()"),
                Val::Null,
                "{p:?}"
            );
        }
    });
}

// ---- printing ------------------------------------------------------------------------

/// An external pointer prints its address and a weak reference its kind,
/// as print.c's PrintSpecial-free cases do ("<pointer: %p>", glibc's `%p`
/// of NULL being "(nil)"; "<weak reference>"), at the top level and in a
/// list: values no R code makes with an address of its choosing, so their
/// case is here, not in tests/rt.
#[test]
fn pointers_and_weak_references_print() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        let _ = s.stdout();
        s.val("p0 <- .Call(\"rt_extptr\", 0); p <- .Call(\"rt_extptr\", 4660); w <- .Call(\"rt_weakref\")");
        s.val("print(p0); print(p); print(w); print(list(p0, w))");
        assert_eq!(
            s.stdout(),
            "<pointer: (nil)>\n<pointer: 0x1234>\n<weak reference>\n[[1]]\n<pointer: (nil)>\n\n[[2]]\n<weak reference>\n\n"
        );
    });
}

#[test]
fn envir_binding_dot_and_any_duplicated_exports() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        // R_IsPackageEnv / R_PackageEnvName
        s.val("pe <- new.env(parent = emptyenv()); attr(pe, 'name') <- 'package:foo'");
        s.val("oe <- new.env(parent = emptyenv()); attr(oe, 'name') <- 'other'");
        assert_eq!(s.val(".Call('rt_is_pkg_env', pe)"), Val::Lgl(vec![1]));
        assert_eq!(s.val(".Call('rt_is_pkg_env', oe)"), Val::Lgl(vec![0]));
        assert_eq!(s.val(".Call('rt_is_pkg_env', 1L)"), Val::Lgl(vec![0]));
        assert_eq!(s.val(".Call('rt_pkg_env_name', pe)"), Val::Str(vec!["package:foo".into()]));
        assert_eq!(s.val(".Call('rt_pkg_env_name', oe)"), Val::Null);

        // R_ActiveBindingFunction
        s.val("ae <- new.env(parent = emptyenv()); fn <- function(v) 42L; makeActiveBinding('a', fn, ae)");
        assert_eq!(s.val("identical(.Call('rt_active_binding_fn', as.symbol('a'), ae), fn)"), Val::Lgl(vec![1]));

        // R_DelayedBindingExpression / R_DelayedBindingEnvironment / R_ForcedBindingExpression
        s.val("de <- new.env(parent = emptyenv()); eval_e <- new.env(parent = baseenv()); delayedAssign('d', 1L + 2L, eval.env = eval_e, assign.env = de)");
        assert_eq!(
            s.val("deparse(.Call('rt_delayed_binding_expr', as.symbol('d'), de))"),
            Val::Str(vec!["1L + 2L".into()])
        );
        assert_eq!(s.val("identical(.Call('rt_delayed_binding_env', as.symbol('d'), de), eval_e)"), Val::Lgl(vec![1]));
        s.val("invisible(de$d)");
        assert_eq!(
            s.val("deparse(.Call('rt_forced_binding_expr', as.symbol('d'), de))"),
            Val::Str(vec!["1L + 2L".into()])
        );

        // R_GetDotType / R_DotDelayedExpression / R_DotDelayedEnvironment / R_DotForcedExpression
        s.val("f <- function(...) { e <- environment(); t1 <- .Call('rt_get_dot_type', 1L, e); de1 <- deparse(.Call('rt_dot_delayed_expr', 1L, e)); env_ok <- identical(.Call('rt_dot_delayed_env', 1L, e), parent.frame()); force(..1); t1f <- .Call('rt_get_dot_type', 1L, e); fe1 <- deparse(.Call('rt_dot_forced_expr', 1L, e)); t2 <- .Call('rt_get_dot_type', 2L, e); list(t1, t1f, t2, de1, fe1, env_ok) }");
        s.val("res <- f(10L + 20L, )");
        assert_eq!(s.val("res[[1]]"), Val::Int(vec![2])); // R_DotTypeDelayed
        assert_eq!(s.val("res[[2]]"), Val::Int(vec![3])); // R_DotTypeForced
        assert_eq!(s.val("res[[3]]"), Val::Int(vec![1])); // R_DotTypeMissing
        assert_eq!(s.val("res[[4]]"), Val::Str(vec!["10L + 20L".into()]));
        assert_eq!(s.val("res[[5]]"), Val::Str(vec!["10L + 20L".into()]));
        assert_eq!(s.val("res[[6]]"), Val::Lgl(vec![1]));

        // R_envSymbols / R_lsInternal3
        s.val("le <- new.env(parent = emptyenv()); le$b <- 1; le$a <- 2; le$.h <- 3");
        assert_eq!(
            s.val("sort(vapply(.Call('rt_env_symbols', le), as.character, ''))"),
            Val::Str(vec![".h".into(), "a".into(), "b".into()])
        );
        assert_eq!(s.val(".Call('rt_ls_internal3', le, FALSE, TRUE)"), Val::Str(vec!["a".into(), "b".into()]));
        assert_eq!(
            s.val(".Call('rt_ls_internal3', le, TRUE, TRUE)"),
            Val::Str(vec![".h".into(), "a".into(), "b".into()])
        );

        // Rf_any_duplicated / Rf_any_duplicated3 (including compact ALTREP sequences)
        assert_eq!(s.val(".Call('rt_any_duplicated', c(1L, 2L, 3L), FALSE)"), Val::Int(vec![0]));
        assert_eq!(s.val(".Call('rt_any_duplicated', 1:5, FALSE)"), Val::Int(vec![0]));
        assert_eq!(s.val(".Call('rt_any_duplicated', (2^53):(2^53 + 2), FALSE)"), Val::Int(vec![2]));
        assert_eq!(s.val(".Call('rt_any_duplicated', c(1L, 2L, 1L, 2L), FALSE)"), Val::Int(vec![3]));
        assert_eq!(s.val(".Call('rt_any_duplicated', c(1L, 2L, 1L, 2L), TRUE)"), Val::Int(vec![2]));
        assert_eq!(s.val(".Call('rt_any_duplicated3', 1:5, 1:2, FALSE)"), Val::Int(vec![0]));
        assert_eq!(s.val(".Call('rt_any_duplicated3', c(1L, 2L, 1L, 2L), 1L, FALSE)"), Val::Int(vec![4]));
        assert_eq!(s.val(".Call('rt_any_duplicated3', c(1L, 2L, 1L), 1L, FALSE)"), Val::Int(vec![0]));
        assert!(
            s.err(".Call('rt_any_duplicated3', c(1L, 1L), integer(), FALSE)")
                .contains("any_duplicated3(., <0-length incomp>)")
        );

        s.val("f_cdr <- compiler::cmpfun(function(x) 1L)");
        assert_eq!(s.val("f_cdr(0L)"), Val::Int(vec![1]));
        s.val("invisible(.Call('rt_setcdr', f_cdr, quote(2L)))");
        assert_eq!(s.val("typeof(.Internal(bodyCode(f_cdr)))"), Val::Str(vec!["integer".into()]));
        assert_eq!(s.val("f_cdr(0L)"), Val::Int(vec![2]));

        s.val("e1 <- new.env(parent = baseenv()); e1$k <- 10L");
        s.val("e2 <- new.env(parent = baseenv()); e2$k <- 20L");
        s.val("f_tag <- compiler::cmpfun(function() k)");
        s.val("environment(f_tag) <- e1");
        assert_eq!(s.val("f_tag()"), Val::Int(vec![10]));
        s.val("invisible(.Call('rt_set_tag', f_tag, e2))");
        assert_eq!(s.val("f_tag()"), Val::Int(vec![20]));

        s.val("f_car <- compiler::cmpfun(function(a = 1L) a)");
        assert_eq!(s.val("f_car()"), Val::Int(vec![1]));
        s.val("invisible(.Call('rt_setcar', f_car, pairlist(a = 7L)))");
        assert_eq!(s.val("f_car()"), Val::Int(vec![7]));

        // #1273: runtime-owned allocating DeferredString (OWN_ALTREP without CompactSeq)
        // must route through rooted api.c paths (XLENGTH, LENGTH, STRING_ELT, SET_STRING_ELT,
        // DATAPTR_OR_NULL, INTEGER_ELT type check) without misreading compact_seq info.
        {
            let cx = s.cx();
            cx.scope(|cx, sc| {
                let seq = sc.capture(cx, |cx, o| cx.compact_intrange(100, 103, o)).unwrap();
                let ds = sc.capture(cx, |cx, o| cx.new_deferred_string(seq, o)).unwrap();
                let sym = sc.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"ds_capi")?.into()))).unwrap();
                let ge = sc.root(cx, cx.global_env());
                cx.define_var(sym, ds, ge).unwrap();
            });
        }
        assert_eq!(
            s.val(".Call('rt_deferred_string_ops', ds_capi)"),
            Val::Str(vec![
                "1".into(),
                "4".into(),
                "4".into(),
                "1:1".into(),
                "100".into(),
                "c_edited".into(),
                "103".into(),
            ])
        );
        assert!(s.err(".Call('rt_integer_elt_call', ds_capi, 0L)").contains("bad INTSXP vector"));

        {
            let cx = s.cx();
            cx.scope(|cx, sc| {
                let seq1 = sc.capture(cx, |cx, o| cx.compact_intrange(10, 12, o)).unwrap();
                let ds1 = sc.capture(cx, |cx, o| cx.new_deferred_string(seq1, o)).unwrap();
                let sym1 = sc.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"ds_copy_src")?.into()))).unwrap();
                let seq2 = sc.capture(cx, |cx, o| cx.compact_intrange(20, 23, o)).unwrap();
                let ds2 = sc.capture(cx, |cx, o| cx.new_deferred_string(seq2, o)).unwrap();
                let sym2 = sc.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"ds_copy_dst")?.into()))).unwrap();
                let ge = sc.root(cx, cx.global_env());
                cx.define_var(sym1, ds1, ge).unwrap();
                cx.define_var(sym2, ds2, ge).unwrap();
            });
        }
        assert_eq!(
            s.val(".Call('rt_copy_vector_call', character(5), ds_copy_src)"),
            Val::Str(vec!["10".into(), "11".into(), "12".into(), "10".into(), "11".into()])
        );
        assert_eq!(
            s.val(".Call('rt_copy_vector_call', ds_copy_dst, c('x', 'y'))[1:4]"),
            Val::Str(vec!["x".into(), "y".into(), "x".into(), "y".into()])
        );
        assert_eq!(
            s.val(".Call('rt_copy_vector_call', character(4), ds_copy_dst)"),
            Val::Str(vec!["x".into(), "y".into(), "x".into(), "y".into()])
        );
    });
}

/// `Rf_sortVector` and `Rf_copyVector` write through the vector, so what
/// `wrap_meta` (`sort`'s) recorded of its order and NAs ends.
#[test]
fn sort_and_copy_vector_end_the_recorded_order() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        for x in ["c(1, 2, 3)", "c(1L, 2L, 4L)", "c('a', 'b', 'c')"] {
            s.val(&format!("x <- .Internal(wrap_meta({x}, 1L, 1L))"));
            assert_eq!(s.val(".Internal(is.unsorted(x, FALSE))"), Val::Lgl(vec![0]), "{x}");
            s.val(".Call('rt_sort_vector_call', x, TRUE)");
            assert_eq!(s.val(".Internal(is.unsorted(x, FALSE))"), Val::Lgl(vec![1]), "{x} sorted down");
            s.val(&format!("x <- .Internal(wrap_meta({x}, 1L, 1L))"));
            s.val(".Call('rt_copy_vector_call', x, x[c(3L, NA, 1L)])");
            assert_eq!(s.val("anyNA(x)"), Val::Lgl(vec![1]), "{x} copied over");
        }
    });
}

/// #1272: header-mutating C writers (`SET_OBJECT`, `SET_S4_OBJECT`,
/// `UNSET_S4_OBJECT`, `SET_TYPEOF`) refuse mutating the process-shared
/// immutable constants and leave no-op calls unwritten.
#[test]
fn shared_object_header_mutations_are_refused() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        for which in 0..5 {
            // Mutating ops: SET_OBJECT(x, 1), SET_S4_OBJECT(x), SET_TYPEOF(x, INTSXP)
            for op in [0, 2, 4] {
                let err = s.err(&format!(".Call('rt_mutate_shared', {which}L, {op}L)"));
                assert!(err.contains("shared immutable object"), "which={which} op={op}: {err}");
            }
            // No-op ops: SET_OBJECT(x, 0), UNSET_S4_OBJECT(x) write nothing and return 0 bits
            for op in [1, 3] {
                assert_eq!(s.val(&format!(".Call('rt_mutate_shared', {which}L, {op}L)")), Val::Int(vec![0]));
            }
        }
    });
}

#[test]
fn nested_c_callbacks_and_host_frame_survive_moving_gc() {
    booted(|| {
        // SAFETY: isolated child process, single test thread, before isolate start.
        unsafe {
            std::env::set_var("ROBIGO_GC_MOVE", "1");
            std::env::set_var("ROBIGO_GC_FREEZE", "0");
        }
        let mut s = Session::new(Profile::Eval);
        s.val("alt <- .Call('rt_stress_altrep', environment())");
        s.val("fail_cb <- function() stop('boom-from-innermost')");
        s.val("sink_lines <- character(); sink_con <- textConnection('sink_lines', 'w', local = TRUE); sink(sink_con)");
        let Val::Int(v) = s.val(".Call('rt_nested_callback_stress', environment(), fail_cb, alt)") else {
            panic!("expected integer vector [fin_count, alt_count]");
        };
        s.val("sink(); close(sink_con)");
        assert!(v[0] >= 1, "expected at least one C finalizer to run, got {}", v[0]);
        assert!(v[1] >= 3, "expected ALTREP Elt to run at every nesting level, got {}", v[1]);
        assert_eq!(s.val("any(grepl('^lvl:2$', sink_lines))"), Val::Lgl(vec![1]));
        // ALTREP Elt erroring under moving GC unwinds cleanly.
        let alt_err = s.err("alt[2L]");
        assert!(alt_err.contains("altrep-elt-boom"), "unexpected ALTREP error: {alt_err}");

        // Exercise pure-C `transition_reentrant` and `transition_host` directly:
        // allocating + triggering GC + raising `Rf_error` without any Rust
        // destructors between the trampoline and C.
        unsafe extern "C" {
            fn Rf_allocVector(t: std::ffi::c_uint, n: isize) -> robigo_rtcore::Sexp;
            fn Rf_ScalarInteger(x: std::ffi::c_int) -> robigo_rtcore::Sexp;
            fn Rf_error(fmt: *const std::ffi::c_char, ...) -> !;
        }
        unsafe extern "C" fn c_cb_alloc(data: *mut std::ffi::c_void) -> usize {
            let tag = data as std::ffi::c_int;
            let _ = unsafe {
                Rf_allocVector(13 /* INTSXP */, 16)
            };
            let x = unsafe { Rf_ScalarInteger(tag) };
            usize::from(!x.is_null())
        }
        unsafe extern "C" fn c_cb_error(_data: *mut std::ffi::c_void) -> usize {
            unsafe { Rf_error(c"%s".as_ptr(), c"transition-cb-error".as_ptr()) }
        }

        let cx = s.cx();
        assert_eq!(cx.native_transition(), None);

        // NativeTransition::Reentrant
        let r_ok = unsafe { cx.transition_reentrant(c_cb_alloc, 42usize as *mut std::ffi::c_void) };
        assert_eq!(r_ok.unwrap(), 1);
        let r_err = unsafe { cx.transition_reentrant(c_cb_error, std::ptr::null_mut()) };
        assert!(r_err.is_err(), "Rf_error inside transition_reentrant must return Err");
        if let Err(e) = r_err {
            cx.resolve_exit(e, None);
        }

        // NativeTransition::Host
        let h_ok = unsafe { cx.transition_host(c_cb_alloc, 99usize as *mut std::ffi::c_void) };
        assert_eq!(h_ok.unwrap(), 1);
        let h_err = unsafe { cx.transition_host(c_cb_error, std::ptr::null_mut()) };
        assert!(h_err.is_err(), "Rf_error inside transition_host must return Err");
        if let Err(e) = h_err {
            cx.resolve_exit(e, None);
        }
        assert_eq!(cx.native_transition(), None);
    });
}

fn openmp_supported() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
        let pid = std::process::id();
        let src = dir.join(format!("omp_probe_{pid}.c"));
        let out = dir.join(format!("omp_probe_{pid}.so"));
        std::fs::write(
            &src,
            "#ifndef _OPENMP\n#error no openmp\n#endif\n#include <omp.h>\nint f(void){return omp_get_max_threads();}\n",
        )
        .unwrap();
        let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
        let ok = std::process::Command::new(&cc)
            .args(["-fPIC", "-shared", "-fopenmp", "-o"])
            .arg(&out)
            .arg(&src)
            .output()
            .is_ok_and(|o| o.status.success());
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&out);
        ok
    })
}

fn openmp_so() -> std::path::PathBuf {
    let flags: &[&str] = if openmp_supported() { &["-fopenmp"] } else { &[] };
    support_object("openmp_test.c", "openmp_test", flags)
}

fn omp_allows_workers() -> bool {
    std::env::var("OMP_THREAD_LIMIT").ok().and_then(|v| v.parse::<i32>().ok()).is_none_or(|n| n > 1)
}

#[test]
fn openmp_worker_threads_read_constants_and_accessors_safely() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        s.val(&format!("dyn.load({})", lit(&openmp_so())));
        s.val(
            r#"
            u <- "caf\u00e9"; Encoding(u) <- "UTF-8"
            strs <- rep(c("abc", "", NA_character_, u), 32L)
            ints <- 1:64 + 0L
            reals <- 1:32 + 0.0
            lgls <- rep(c(TRUE, FALSE, NA), 16L)
            fac <- factor(c("a", "b", "a"))
            unexp_seq <- 1:40
            exp_seq <- 1:40
            exp_defstr <- as.character(1:20)
            res <- .Call("rt_omp_read_only", strs, ints, reals, lgls, fac, unexp_seq, exp_seq, exp_defstr)
            "#,
        );
        let Val::Int(v) = s.val("res") else {
            panic!("expected integer vector from rt_omp_read_only");
        };
        if openmp_supported() {
            assert_eq!(v[0], 1, "expected OpenMP enabled in openmp_test.so");
            if omp_allows_workers() {
                assert_eq!(v[1], 1, "expected at least one OpenMP worker thread (tid > 0)");
            }
        }
        assert_eq!(v[2], 1, "constants/predicates/pointer checks failed inside OpenMP");
        assert_eq!(v[3], 32, "NA_STRING count");
        assert_eq!(v[4], 32, "R_BlankString count");
        assert_eq!(v[5], 64, "IS_ASCII count ('abc' and '')");
        assert_eq!(v[6], 32, "IS_UTF8 count ('caf\\u00e9')");
        assert_eq!(v[7], 32, "getCharCE == CE_UTF8 count");
        assert_eq!(v[8], 64, "getCharCE == CE_NATIVE count");
        // "abc" (3 bytes) + "" (0) + "caf\xc3\xa9" (5 bytes) = 8 bytes * 32 = 256
        assert_eq!(v[9], 256, "total CHAR byte length");
        assert_eq!(v[10], 64 * 65 / 2, "INTEGER sum");
        assert_eq!(v[11], 32 * 33 / 2, "REAL sum");
        assert_eq!(v[12], 16, "LOGICAL TRUE count");
        assert_eq!(v[13], 40 * 41 / 2, "unexpanded compact seq INTEGER_GET_REGION sum");
        assert_eq!(v[14], 40 * 41 / 2, "expanded compact seq INTEGER_RO sum");
        // lengths of "1".."9" (9*1=9) + "10".."20" (11*2=22) = 31
        assert_eq!(v[15], 31, "expanded deferred_string byte sum");
    });
}

#[test]
fn openmp_worker_threads_read_safely_under_moving_gc() {
    booted(|| {
        // SAFETY: isolated child process, single test thread, before isolate start.
        unsafe {
            std::env::set_var("ROBIGO_GC_MOVE", "1");
            std::env::set_var("ROBIGO_GC_FREEZE", "0");
        }
        let mut s = Session::new(Profile::Eval);
        s.val(&format!("dyn.load({})", lit(&openmp_so())));
        s.val(
            r#"
            u <- "caf\u00e9"; Encoding(u) <- "UTF-8"
            strs <- rep(c("abc", "", NA_character_, u), 16L)
            ints <- 1:32 + 0L
            reals <- 1:16 + 0.0
            lgls <- rep(c(TRUE, FALSE), 8L)
            fac <- factor(c("a", "b"))
            unexp_seq <- 1:24
            exp_seq <- 1:24
            exp_defstr <- as.character(1:12)
            res <- .Call("rt_omp_read_only", strs, ints, reals, lgls, fac, unexp_seq, exp_seq, exp_defstr)
            "#,
        );
        let Val::Int(v) = s.val("res") else {
            panic!("expected integer vector");
        };
        if openmp_supported() {
            assert_eq!(v[0], 1);
            if omp_allows_workers() {
                assert_eq!(v[1], 1);
            }
        }
        assert_eq!(v[2], 1);
        assert_eq!(v[3], 16);
        assert_eq!(v[4], 16);
        assert_eq!(v[13], 24 * 25 / 2);
        assert_eq!(v[14], 24 * 25 / 2);
        assert_eq!(v[15], 9 + 3 * 2);
    });
}

#[test]
fn child_openmp_misuse() {
    if !in_child() {
        return;
    }
    let mode: i32 = std::env::var("ROBIGO_OMP_MISUSE_MODE").unwrap().parse().unwrap();
    let mut s = Session::bare(Profile::Eval);
    s.val(&format!(".Internal(dyn.load({}, TRUE, TRUE, \"\"))", lit(&openmp_so())));
    s.val(&format!(".Call(\"rt_omp_misuse\", {mode}L, 1:16)"));
}

/// Calling isolate-requiring C API functions (`PROTECT`, `Rf_ScalarLogical`,
/// `Rf_allocVector`, or unmaterialized ALTREP materialization) from an OpenMP
/// worker thread must still abort cleanly rather than dereferencing a null
/// isolate or racing the GC.
#[test]
fn openmp_worker_calling_isolate_capi_aborts_cleanly() {
    if in_child() || !openmp_supported() || !omp_allows_workers() {
        return;
    }
    for (mode, label) in [
        ("0", "PROTECT"),
        ("1", "Rf_ScalarLogical"),
        ("2", "Rf_allocVector"),
        ("3", "unmaterialized ALTREP DATAPTR_RO"),
    ] {
        let (ok, err) = child_with("child_openmp_misuse", &[("ROBIGO_OMP_MISUSE_MODE", mode)]);
        assert!(!ok, "{label} on OpenMP worker should have aborted");
        assert!(err.contains("no isolate runs C code"), "{label}: unexpected stderr: {err}");
    }
}

// ---- C1: GEaddDevice[2[f]] + Graphics Engine C-API hooks --------------------

#[test]
fn graphics_engine_capi_hooks_and_device_lifecycle() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        assert_eq!(s.val(".Call(\"rt_ge_version\")"), int(17));
        assert_eq!(s.val(".Call(\"rt_ge_device_lifecycle_test\")"), Val::Lgl(vec![1]));
        assert_eq!(s.val(".Call(\"rt_ge_close_slot_reserved_test\")"), Val::Lgl(vec![1]));

        // Null GEDevDesc must error cleanly without corrupting .Device
        s.val("assign(\".Device\", \"keep_me\", envir = baseenv())");
        for mode in 0..=2 {
            let err = s.err(&format!(".Call(\"rt_ge_add_null_device\", {mode}L)"));
            assert!(err.contains("invalid graphics device descriptor"), "mode {mode}: {err}");
            assert_eq!(s.val("get(\".Device\", envir = baseenv())"), Val::Str(vec!["keep_me".into()]));
        }
        s.val("assign(\".Device\", \"null device\", envir = baseenv())");
    });
}

#[test]
fn graphics_engine_slot63_overflow_and_availability() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        assert_eq!(s.val(".Call(\"rt_ge_slot63_lifecycle_test\")"), Val::Lgl(vec![1]));
    });
}

#[test]
fn graphics_engine_glyph_accessors_and_var_bounds() {
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        s.val(
            r##"
            glyphs_with_rot <- list(
                id = c(10L, 20L),
                x = c(1.5, 2.5),
                y = c(3.5, 4.5),
                font = c(1L, 1L),
                size = c(12.0, 14.0),
                colour = c("#000000", "#FF0000"),
                rot = c(0.0, 45.0)
            )
            glyphs_no_rot <- glyphs_with_rot[1:6]
            font_var <- c(wght = 700.0, wdth = 100.5)
            attr(font_var, "formatted") <- c("wght=700", "wdth=100.5")
            glyph_font <- list("/path/font.ttf", 0L, "Sans", 700.0, 1L, "Sans-Bold", font_var)
            glyph_info <- list(glyphs_with_rot, list(glyph_font))
            "##,
        );
        assert_eq!(
            s.val(".Call(\"rt_ge_glyph_accessors_test\", glyph_info, glyphs_no_rot, glyph_font)"),
            Val::Lgl(vec![1])
        );

        // Out-of-bounds checks on R_GE_glyphFontVarAxis and R_GE_glyphFontVarValue
        for bad_idx in [-1, 2] {
            assert_eq!(
                s.err(&format!(".Call(\"rt_ge_glyph_font_var_axis\", glyph_font, {bad_idx}L)")),
                "Index out of bounds"
            );
            assert_eq!(
                s.err(&format!(".Call(\"rt_ge_glyph_font_var_value\", glyph_font, {bad_idx}L)")),
                "Index out of bounds"
            );
        }

        // Missing or short names attribute on fontVar must error cleanly (no panic)
        s.val("gf_no_names <- glyph_font; gf_no_names[[7]] <- c(700.0, 100.5)");
        assert_eq!(
            s.err(".Call(\"rt_ge_glyph_font_var_axis\", gf_no_names, 0L)"),
            "STRING_ELT() can only be applied to a 'character vector', not a 'NULL'"
        );
        s.val("gf_short_names <- glyph_font; gf_short_names[[7]] <- .Call(\"rt_ge_set_raw_short_names\", c(700.0, 100.5), \"wght\")");
        assert_eq!(
            s.err(".Call(\"rt_ge_glyph_font_var_axis\", gf_short_names, 1L)"),
            "attempt access index 1/1 in STRING_ELT"
        );

        // Wrong type (INTSXP instead of REALSXP) on fontVar must error cleanly (no panic)
        s.val("gf_int_var <- glyph_font; gf_int_var[[7]] <- c(wght = 700L)");
        assert_eq!(
            s.err(".Call(\"rt_ge_glyph_font_var_value\", gf_int_var, 0L)"),
            "REAL() can only be applied to a 'numeric', not a 'integer'"
        );

        // LENGTH error parity (GNU R memory.c:LENGTH / CHK2)
        assert_eq!(s.val(".Call(\"rt_ge_has_glyph_rotation_call\", NULL)"), Val::Lgl(vec![0]));
        assert_eq!(
            s.err(".Call(\"rt_ge_has_glyph_rotation_call\", quote(a))"),
            "LENGTH or similar applied to symbol object"
        );
        assert_eq!(
            s.err(".Call(\"rt_ge_has_glyph_rotation_call\", pairlist(1, 2, 3, 4, 5, 6, 7, 8))"),
            "LENGTH or similar applied to pairlist object"
        );
        s.val("gf_sym_var <- glyph_font; gf_sym_var[[7]] <- quote(a)");
        assert_eq!(
            s.err(".Call(\"rt_ge_glyph_font_var_axis\", gf_sym_var, 0L)"),
            "LENGTH or similar applied to symbol object"
        );
        assert_eq!(
            s.err(".Call(\"rt_ge_glyph_font_var_value\", gf_sym_var, 0L)"),
            "LENGTH or similar applied to symbol object"
        );

        // Type, EXPRSXP/WEAKREFSXP acceptance, and bounds checks on glyph SEXP accessors
        assert_eq!(
            s.err(".Call(\"rt_ge_glyph_id_call\", 1L)"),
            "VECTOR_ELT() can only be applied to a 'list', not a 'integer'"
        );
        assert_eq!(
            s.err(".Call(\"rt_ge_glyph_rotation_call\", glyphs_no_rot)"),
            "attempt access index 6/6 in VECTOR_ELT"
        );
        assert_eq!(s.val(".Call(\"rt_ge_glyph_id_call\", expression(10L, 20L))"), int(10));
        assert_eq!(
            s.val("e <- new.env(parent = emptyenv()); identical(.Call(\"rt_ge_glyph_id_weakref_test\", e, 42L), e)"),
            Val::Lgl(vec![1])
        );
    });
}

/// C2-1: exact GNU R 4.6.2 per-site `ScalarLogical` (`R_FalseValue`,
/// `R_TrueValue`, `R_LogicalNAValue`) vs fresh `allocVector(LGLSXP, 1)`
/// semantics across `Profile::Eval` and `Profile::Bc`, with default boot-heap
/// freeze enabled.
fn check_shared_logical_semantics() {
    for p in PROFILES {
        let mut s = Session::new(p);
        s.val("x_vec <- c(TRUE, NA)");
        s.val(
            r#"
            f_and <- function(a, b) a & b
            f_or <- function(a, b) a | b
            f_not <- function(a) !a
            f_eq <- function(a, b) a == b
            f_gt <- function(a, b) a > b
            f_miss <- function(a) missing(a)
            f_l1 <- function() { y <- 3 > 0; y }
            f_l2 <- function(a) { y <- a & TRUE; y }
            f_attr_const <- compiler::cmpfun(function() c(a = TRUE))
            "#,
        );

        // GNU R ScalarLogical sites: always shared singletons in both profiles.
        for (expr, want_kind) in [
            ("3 > 0", 1),
            ("1L == 2L", 0),
            ("NA_real_ < 1", 2),
            ("1L < NA_integer_", 2),
            ("!TRUE", 0),
            ("!FALSE", 1),
            ("!NA", 2),
            ("TRUE && NA", 2),
            ("FALSE || TRUE", 1),
            ("NA && TRUE", 2),
            ("any(TRUE)", 1),
            ("all(FALSE)", 0),
            ("all(logical(0))", 1),
            ("any(NA)", 2),
            ("identical(1, 1)", 1),
            ("anyNA(1)", 0),
            ("interactive()", 0),
            ("is.unsorted(1:3)", 0),
            ("1 %in% 1", 1),
            ("withVisible(1)$visible", 1),
            ("duplicated(1)", 0),
            ("x_vec[1]", 1),
            ("x_vec[2]", 2),
            ("as.list(x_vec)[[2]]", 2),
            ("c(list(), x_vec)[[1]]", 1),
            ("do.call(\">\", list(3, 0))", 1),
            ("f_l1()", 1),
        ] {
            let code = format!("v <- ({expr}); .Call(\"rt_logical_identity\", v)");
            assert_eq!(s.val(&code), Val::Int(vec![want_kind, 1, 0]), "{p:?} shared expr={expr}");
            assert_eq!(s.val(".Internal(refcnt(v))"), Val::Int(vec![u16::MAX as i32]), "{p:?} refcnt expr={expr}");
        }

        // GNU R allocVector / mkTrue fresh sites: `own` (`kind == -1`) in both profiles.
        for expr in [
            "parse(text = \"TRUE\")[[1]]",
            "parse(text = \"FALSE\")[[1]]",
            "parse(text = \"NA\")[[1]]",
            "is.numeric(1)",
            "is.vector(1)",
            "getOption(\"keep.source\")",
            "options(\"keep.source\")[[1L]]",
            "as.pairlist(x_vec)[[1L]]",
            "as.pairlist(x_vec)[[2L]]",
            "f_eq(TRUE, TRUE)",
            "f_eq(\"a\", \"a\")",
            "f_eq(NA, 1)",
            "f_gt(1, NA)",
            "f_gt(TRUE, FALSE)",
            "f_not(0)",
            "f_and(TRUE, TRUE)",
            "f_or(NA, FALSE)",
            "f_miss()",
            "f_miss(1)",
            "f_l2(TRUE)",
            "f_attr_const()",
        ] {
            let code = format!("v <- ({expr}); .Call(\"rt_logical_identity\", v)[1L]");
            assert_eq!(s.val(&code), Val::Int(vec![-1]), "{p:?} fresh expr={expr}");
            assert_eq!(s.val("is.logical(v) && length(v) == 1L"), Val::Lgl(vec![1]), "{p:?} lgl1 expr={expr}");
        }
        assert_eq!(s.val("names(f_attr_const())"), Val::Str(vec!["a".into()]), "{p:?} attr const names");

        // `unique.rs`: `duplicated(1, nmax = ...)` still validates `nmax` before the n == 1 fast path.
        assert!(s.err("duplicated(1, nmax = 0L)").contains("'nmax' must be positive"), "{p:?} duplicated nmax=0");
        assert!(s.err("duplicated(1, nmax = -1L)").contains("'nmax' must be positive"), "{p:?} duplicated nmax=-1");

        // `compile.rs`: `operand` in `x & TRUE` must not seed a fresh logical
        // into `kv` that a subsequent `const_value(TRUE)` deduplicates onto;
        // nor must `quote(TRUE)` shadow a subsequent `TRUE` in `Bc`.
        s.val(
            r#"
            f_kv_op_src <- function(x) { x & TRUE; TRUE }
            f_kv_op <- compiler::cmpfun(function(x) { x & TRUE; TRUE })
            f_kv_qt_src <- function() { quote(TRUE); TRUE }
            f_kv_qt <- compiler::cmpfun(function() { quote(TRUE); TRUE })
            f_qt_only <- compiler::cmpfun(function() quote(TRUE))
            "#,
        );
        if p == Profile::Bc {
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", f_kv_op_src(TRUE))"),
                Val::Int(vec![1, 1, 0]),
                "{p:?} kv operand src"
            );
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", f_kv_op(TRUE))"),
                Val::Int(vec![1, 1, 0]),
                "{p:?} kv operand bc"
            );
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", f_kv_qt_src())"),
                Val::Int(vec![1, 1, 0]),
                "{p:?} kv quote src"
            );
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", f_kv_qt())"),
                Val::Int(vec![1, 1, 0]),
                "{p:?} kv quote bc"
            );
        } else {
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", f_kv_op_src(TRUE))[1L]"),
                Val::Int(vec![-1]),
                "{p:?} kv operand src"
            );
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", f_kv_op(TRUE))[1L]"),
                Val::Int(vec![-1]),
                "{p:?} kv operand bc"
            );
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", f_kv_qt_src())[1L]"),
                Val::Int(vec![-1]),
                "{p:?} kv quote src"
            );
            assert_eq!(s.val(".Call(\"rt_logical_identity\", f_kv_qt())[1L]"), Val::Int(vec![-1]), "{p:?} kv quote bc");
        }
        assert_eq!(s.val(".Call(\"rt_logical_identity\", f_qt_only())[1L]"), Val::Int(vec![-1]), "{p:?} quote fresh");

        // Profile-dependent GNU R semantics:
        // - Parser literals (`TRUE`, `FALSE`, `NA`): fresh in Eval (`gram.y`),
        //   shared in Bc (`eval.c:bcEval LDCONST` / `BCNPUSH_LOGICAL`).
        // - `is.null`/`is.logical`/`is.character`: `do_is` (`allocVector`) in Eval,
        //   `ISNULL`/`ISLOGICAL`/`ISCHARACTER` (`R_TrueValue`/`R_FalseValue`) in Bc.
        // - `x_vec[[2]]`: `do_subset2_dflt` (`allocVector`) in Eval, `DO_FAST_VECELT` (shared) in Bc.
        for (expr, bc_kind) in [
            ("TRUE", 1),
            ("FALSE", 0),
            ("NA", 2),
            ("1 < NA", 2),
            ("is.null(NULL)", 1),
            ("is.null(1)", 0),
            ("is.logical(TRUE)", 1),
            ("is.character(1)", 0),
            ("x_vec[[2]]", 2),
        ] {
            let code = format!("v <- ({expr}); .Call(\"rt_logical_identity\", v)[1L]");
            let want = if p == Profile::Bc { bc_kind } else { -1 };
            assert_eq!(s.val(&code), Val::Int(vec![want]), "{p:?} profile-dep expr={expr}");
        }

        // Copy-on-modify (data.table test 1617): attaching an attribute to
        // `x <- 3 > 0` duplicates and never mutates `R_TrueValue`.
        s.val("x <- 3 > 0; attr(x, \"foo\") <- \"bar\"");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", x)[1L]"), Val::Int(vec![-1]), "{p:?}");
        assert_eq!(s.val("attr(x, \"foo\")"), Val::Str(vec!["bar".into()]), "{p:?}");
        assert_eq!(s.val("is.null(attributes(3 > 0))"), Val::Lgl(vec![1]), "{p:?}");
        assert_eq!(s.val("is.null(attributes(TRUE))"), Val::Lgl(vec![1]), "{p:?}");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", 3 > 0)"), Val::Int(vec![1, 1, 0]), "{p:?}");

        // `box_in_place` (on.exit forces boxing of unboxed Tag::Logical return)
        // and `ensure_object` (slot frame local boxed on read / environment snapshot)
        // preserve both shared and fresh logicals.
        s.val(
            r#"
            f_onexit_shared <- function(a, b) { on.exit(NULL); a > b }
            f_onexit_fresh <- function(a, b) { on.exit(NULL); a & b }
            f_slot <- function(a, b) {
                y_sh <- a > b
                y_fr <- a & TRUE
                e <- as.list(environment())
                list(
                    .Call("rt_logical_identity", y_sh),
                    .Call("rt_logical_identity", e$y_sh),
                    .Call("rt_logical_identity", y_fr)[1L],
                    .Call("rt_logical_identity", e$y_fr)[1L]
                )
            }
            "#,
        );
        assert_eq!(s.val(".Call(\"rt_logical_identity\", f_onexit_shared(3, 0))"), Val::Int(vec![1, 1, 0]), "{p:?}");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", f_onexit_shared(1, 2))"), Val::Int(vec![0, 1, 0]), "{p:?}");
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", f_onexit_shared(1, NA_real_))"),
            Val::Int(vec![2, 1, 0]),
            "{p:?}"
        );
        assert_eq!(s.val(".Call(\"rt_logical_identity\", f_onexit_shared(1, NA))[1L]"), Val::Int(vec![-1]), "{p:?}");
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", f_onexit_fresh(TRUE, TRUE))[1L]"),
            Val::Int(vec![-1]),
            "{p:?}"
        );
        assert_eq!(s.val("f_slot(3, 0)[[1L]]"), Val::Int(vec![1, 1, 0]), "{p:?}");
        assert_eq!(s.val("f_slot(3, 0)[[2L]]"), Val::Int(vec![1, 1, 0]), "{p:?}");
        assert_eq!(s.val("f_slot(3, 0)[[3L]]"), Val::Int(vec![-1]), "{p:?}");
        assert_eq!(s.val("f_slot(3, 0)[[4L]]"), Val::Int(vec![-1]), "{p:?}");

        // Hot loop, hot closure (Tier-1 & OptTier), and `lapply` paths:
        // preserve fresh vs shared logicals after JIT compilation, interleaved with GC.
        s.val(
            r#"
            out_t <- NULL; out_f <- NULL; out_na <- NULL
            out_fr <- NULL; out_not_n <- NULL; out_not_l <- NULL
            hot_loop <- function(n) {
                y_sh <- FALSE
                y_fr <- FALSE
                lst_sh <- vector("list", n)
                lst_fr <- vector("list", n)
                for (i in seq_len(n)) {
                    y_sh <- (i > 0L)
                    y_fr <- (i & 1L)
                    out_t <<- (i > 0L)
                    out_f <<- (i < 0L)
                    out_na <<- (i > NA_integer_)
                    out_fr <<- (i & 1L)
                    lst_sh[[i]] <- (i > 100L)
                    lst_fr[[i]] <- (i & 1L)
                }
                list(y_sh = y_sh, y_fr = y_fr, lst_sh = lst_sh, lst_fr = lst_fr)
            }
            hot_clo_gt <- compiler::cmpfun(function(a, b) a > b)
            hot_clo_and <- compiler::cmpfun(function(a, b) a & b)
            hot_clo_not <- compiler::cmpfun(function(a) !a)
            hot_clo_str <- compiler::cmpfun(function(a) a == "ok")
            hot_clo <- compiler::cmpfun(function(a, b) {
                out_t <<- (a > b)
                out_f <<- (a < b)
                out_na <<- (a > NA_real_)
                out_fr <<- (a & b)
                out_not_n <<- (!a)
                out_not_l <<- (!(a > b))
                a > b
            })
            hl <- hot_loop(200L)
            for (k in 1:80) {
                r_clo <- hot_clo(3, 0)
                r_gt_num <- hot_clo_gt(3, 0)
                r_gt_lgl <- hot_clo_gt(TRUE, FALSE)
                r_and <- hot_clo_and(TRUE, TRUE)
                r_not_l <- hot_clo_not(TRUE)
                r_not_n <- hot_clo_not(0)
                r_str <- hot_clo_str("ok")
            }
            lap_gt <- lapply(1:80, compiler::cmpfun(function(x) x > 40L))
            lap_and <- lapply(1:80, compiler::cmpfun(function(x) x & 1L))
            lap_not_n <- lapply(1:80, compiler::cmpfun(function(x) !x))
            lap_not_l <- lapply(rep(c(TRUE, FALSE, NA), 30L), compiler::cmpfun(function(x) !x))
            invisible(gc())
            "#,
        );
        assert_eq!(s.val(".Call(\"rt_logical_identity\", out_t)"), Val::Int(vec![1, 1, 0]), "{p:?} out_t");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", out_f)"), Val::Int(vec![0, 1, 0]), "{p:?} out_f");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", out_na)"), Val::Int(vec![2, 1, 0]), "{p:?} out_na");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", out_fr)[1L]"), Val::Int(vec![-1]), "{p:?} out_fr");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", out_not_n)[1L]"), Val::Int(vec![-1]), "{p:?} out_not_n");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", out_not_l)"), Val::Int(vec![0, 1, 0]), "{p:?} out_not_l");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", hl$y_sh)"), Val::Int(vec![1, 1, 0]), "{p:?} hl$y_sh");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", hl$y_fr)[1L]"), Val::Int(vec![-1]), "{p:?} hl$y_fr");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", hl$lst_sh[[200L]])"), Val::Int(vec![1, 1, 0]), "{p:?} lst_sh");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", hl$lst_fr[[200L]])[1L]"), Val::Int(vec![-1]), "{p:?} lst_fr");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", r_clo)"), Val::Int(vec![1, 1, 0]), "{p:?} r_clo");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", r_gt_num)"), Val::Int(vec![1, 1, 0]), "{p:?} r_gt_num");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", r_gt_lgl)[1L]"), Val::Int(vec![-1]), "{p:?} r_gt_lgl");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", r_and)[1L]"), Val::Int(vec![-1]), "{p:?} r_and");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", r_not_l)"), Val::Int(vec![0, 1, 0]), "{p:?} r_not_l");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", r_not_n)[1L]"), Val::Int(vec![-1]), "{p:?} r_not_n");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", r_str)[1L]"), Val::Int(vec![-1]), "{p:?} r_str");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", lap_gt[[1L]])"), Val::Int(vec![0, 1, 0]), "{p:?} lap_gt[1]");
        assert_eq!(s.val(".Call(\"rt_logical_identity\", lap_gt[[80L]])"), Val::Int(vec![1, 1, 0]), "{p:?} lap_gt[80]");
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lap_and[[80L]])[1L]"),
            Val::Int(vec![-1]),
            "{p:?} lap_and[80]"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lap_not_n[[80L]])[1L]"),
            Val::Int(vec![-1]),
            "{p:?} lap_not_n[80]"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lap_not_l[[88L]])"),
            Val::Int(vec![0, 1, 0]),
            "{p:?} lap_not_l[88]"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lap_not_l[[90L]])"),
            Val::Int(vec![2, 1, 0]),
            "{p:?} lap_not_l[90]"
        );

        // Regression tests for JIT logical provenance edge cases:
        // 1. Opt-tier deopt with live `LglProv::Unknown` root logical params
        //    (both direct `BrFalse` NA deopt and inlined callee formal/register materialization).
        s.val(
            r#"
            opt_if_na <- compiler::cmpfun(function(x) if (x) (1 > 0) else (1 < 0))
            opt_branch_param <- compiler::cmpfun(function(c, a) if (c) a else (1 > 0))
            opt_inner_lgl <- compiler::cmpfun(function(p, flg) if (flg) p else (1 > 0))
            opt_outer_lgl <- compiler::cmpfun(function(c, a) opt_inner_lgl(a, c))
            for (k in 1:80) {
                opt_if_na(TRUE)
                opt_if_na(FALSE)
                opt_branch_param(FALSE, TRUE)
                opt_outer_lgl(FALSE, TRUE)
            }
            "#,
        );
        assert!(s.err("opt_if_na(NA)").contains("missing value where TRUE/FALSE needed"), "{p:?} opt_if_na(NA)");
        assert!(
            s.err("opt_branch_param(NA, TRUE)").contains("missing value where TRUE/FALSE needed"),
            "{p:?} opt_branch_param(NA, TRUE)"
        );
        assert!(
            s.err("opt_outer_lgl(NA, TRUE)").contains("missing value where TRUE/FALSE needed"),
            "{p:?} opt_outer_lgl(NA, TRUE)"
        );
        s.val("v_sh <- (3 > 0); v_fr <- f_and(TRUE, TRUE)");
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", opt_branch_param(TRUE, 3 > 0))"),
            Val::Int(vec![1, 1, 0]),
            "{p:?} opt_branch_param shared"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", opt_branch_param(TRUE, v_fr))[1L]"),
            Val::Int(vec![-1]),
            "{p:?} opt_branch_param fresh"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", opt_outer_lgl(TRUE, 3 > 0))"),
            Val::Int(vec![1, 1, 0]),
            "{p:?} opt_outer_lgl shared"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", opt_outer_lgl(TRUE, f_and(TRUE, TRUE)))[1L]"),
            Val::Int(vec![-1]),
            "{p:?} opt_outer_lgl fresh"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", opt_outer_lgl(TRUE, v_sh))"),
            Val::Int(vec![1, 1, 0]),
            "{p:?} opt_outer_lgl sym shared"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", opt_outer_lgl(TRUE, v_fr))[1L]"),
            Val::Int(vec![-1]),
            "{p:?} opt_outer_lgl sym fresh"
        );

        // 2. Hot loop with `WidenedScalar { has_lgl: true }` fed into `Relop` and `!`:
        //    numeric branch must stay shared (`Relop`) / fresh (`!`), logical branch fresh (`Relop`) / shared (`!`).
        s.val(
            r#"
            loop_widen_relop <- compiler::cmpfun(function(n, pick_lgl) {
                res <- FALSE
                for (i in seq_len(n)) {
                    res <- ((if (pick_lgl) (i > 0L) else i) == 1L)
                }
                res
            })
            loop_widen_not <- compiler::cmpfun(function(n, pick_lgl) {
                res <- FALSE
                for (i in seq_len(n)) {
                    res <- !(if (pick_lgl) (i > 0L) else i)
                }
                res
            })
            lw_rel_num <- loop_widen_relop(200L, FALSE)
            lw_rel_lgl <- loop_widen_relop(200L, TRUE)
            lw_not_num <- loop_widen_not(200L, FALSE)
            lw_not_lgl <- loop_widen_not(200L, TRUE)
            "#,
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lw_rel_num)"),
            Val::Int(vec![0, 1, 0]),
            "{p:?} loop widen rel num"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lw_rel_lgl)[1L]"),
            Val::Int(vec![-1]),
            "{p:?} loop widen rel lgl"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lw_not_num)[1L]"),
            Val::Int(vec![-1]),
            "{p:?} loop widen not num"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lw_not_lgl)"),
            Val::Int(vec![0, 1, 0]),
            "{p:?} loop widen not lgl"
        );

        // 3. Tier-1 closures & `lapply` with widened `Lgl`/`Int` join fed into `Relop` and `!`.
        s.val(
            r#"
            clo_widen_relop <- compiler::cmpfun(function(n, pick_lgl) {
                s <- 0L
                for (i in seq_len(n)) s <- s + i
                (if (pick_lgl) (s > 0L) else s) == 1L
            })
            clo_widen_not <- compiler::cmpfun(function(n, pick_lgl) {
                s <- 0L
                for (i in seq_len(n)) s <- s + i
                !(if (pick_lgl) (s > 0L) else s)
            })
            for (k in 1:80) {
                cw_rel_num <- clo_widen_relop(1L, FALSE)
                cw_rel_lgl <- clo_widen_relop(1L, TRUE)
                cw_not_num <- clo_widen_not(1L, FALSE)
                cw_not_lgl <- clo_widen_not(1L, TRUE)
            }
            lap_widen_rel <- lapply(1:80, compiler::cmpfun(function(i) (if (i > 40L) (i > 0L) else i) == 1L))
            lap_widen_not <- lapply(1:80, compiler::cmpfun(function(i) !(if (i > 40L) (i > 0L) else i)))
            "#,
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", cw_rel_num)"),
            Val::Int(vec![1, 1, 0]),
            "{p:?} clo widen rel num"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", cw_rel_lgl)[1L]"),
            Val::Int(vec![-1]),
            "{p:?} clo widen rel lgl"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", cw_not_num)[1L]"),
            Val::Int(vec![-1]),
            "{p:?} clo widen not num"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", cw_not_lgl)"),
            Val::Int(vec![0, 1, 0]),
            "{p:?} clo widen not lgl"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lap_widen_rel[[1L]])"),
            Val::Int(vec![1, 1, 0]),
            "{p:?} lap widen rel num"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lap_widen_rel[[80L]])[1L]"),
            Val::Int(vec![-1]),
            "{p:?} lap widen rel lgl"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lap_widen_not[[1L]])[1L]"),
            Val::Int(vec![-1]),
            "{p:?} lap widen not num"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lap_widen_not[[80L]])"),
            Val::Int(vec![0, 1, 0]),
            "{p:?} lap widen not lgl"
        );

        // 4. Hot loop reading & updating a pre-initialized logical flag (Mandelbrot/fannkuch
        //    pattern): shared entry stays shared, fresh entry stays fresh, and conditional
        //    writes preserve entry provenance when no write fires.
        s.val(
            r#"
            loop_flag_shared <- compiler::cmpfun(function(n) {
                notDone <- TRUE
                z <- 0L
                while (notDone && z < n) {
                    if (z == 50L) notDone <- FALSE
                    z <- z + 1L
                }
                notDone
            })
            loop_flag_entry <- compiler::cmpfun(function(n, init, flip_at) {
                flg <- init
                z <- 0L
                while (flg && z < n) {
                    if (z == flip_at) flg <- FALSE
                    z <- z + 1L
                }
                flg
            })
            lf_sh_done <- loop_flag_shared(100L)
            lf_sh_keep <- loop_flag_shared(20L)
            lf_fr_keep <- loop_flag_entry(200L, f_and(TRUE, TRUE), 999L)
            lf_fr_flip <- loop_flag_entry(200L, f_and(TRUE, TRUE), 50L)
            "#,
        );
        if p == Profile::Bc {
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", lf_sh_done)"),
                Val::Int(vec![0, 1, 0]),
                "{p:?} loop flag shared done"
            );
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", lf_sh_keep)"),
                Val::Int(vec![1, 1, 0]),
                "{p:?} loop flag shared keep"
            );
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", lf_fr_flip)"),
                Val::Int(vec![0, 1, 0]),
                "{p:?} loop flag fresh flip to shared FALSE"
            );
        } else {
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", lf_sh_done)[1L]"),
                Val::Int(vec![-1]),
                "{p:?} loop flag eval done"
            );
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", lf_sh_keep)[1L]"),
                Val::Int(vec![-1]),
                "{p:?} loop flag eval keep"
            );
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", lf_fr_flip)[1L]"),
                Val::Int(vec![-1]),
                "{p:?} loop flag eval flip"
            );
        }
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lf_fr_keep)[1L]"),
            Val::Int(vec![-1]),
            "{p:?} loop flag fresh keep"
        );

        // 5. Hot loop subsetting `MatLgl` with vs without `dimnames`, and named `VecLgl`:
        //    `m[i, j]` on dim-only is shared, `m[i, j]` with `dimnames` is fresh (`MatrixSubset`),
        //    `m[i]` (1D `[`) is fresh, `m[[i, j]]` and `m[[i]]` and `v_named[[i]]` are shared.
        s.val(
            r#"
            m_plain <- matrix(c(TRUE, FALSE, TRUE, FALSE), 2L, 2L)
            m_dn <- matrix(c(TRUE, FALSE, TRUE, FALSE), 2L, 2L,
                           dimnames = list(c("r1", "r2"), c("c1", "c2")))
            v_named <- c(a = TRUE, b = FALSE)
            loop_mat_sub1_2d <- compiler::cmpfun(function(m, n) {
                r <- FALSE
                for (i in seq_len(n)) r <- m[1L, 1L]
                r
            })
            loop_mat_sub2_2d <- compiler::cmpfun(function(m, n) {
                r <- FALSE
                for (i in seq_len(n)) r <- m[[1L, 1L]]
                r
            })
            loop_mat_sub1_1d <- compiler::cmpfun(function(m, n) {
                r <- FALSE
                for (i in seq_len(n)) r <- m[1L]
                r
            })
            loop_mat_sub2_1d <- compiler::cmpfun(function(m, n) {
                r <- FALSE
                for (i in seq_len(n)) r <- m[[1L]]
                r
            })
            loop_vnamed_sub2 <- compiler::cmpfun(function(v, n) {
                r <- FALSE
                for (i in seq_len(n)) r <- v[[1L]]
                r
            })
            # Exercise the SAME compiled loop on plain then dimnames (and back) to verify
            # `VF_DIMNAMES` is part of the cache key and entry guard.
            lm_plain_2d <- loop_mat_sub1_2d(m_plain, 200L)
            lm_dn_2d <- loop_mat_sub1_2d(m_dn, 200L)
            lm_plain_2d_again <- loop_mat_sub1_2d(m_plain, 200L)
            lm_dn_sub2_2d <- loop_mat_sub2_2d(m_dn, 200L)
            lm_plain_1d <- loop_mat_sub1_1d(m_plain, 200L)
            lm_dn_1d <- loop_mat_sub1_1d(m_dn, 200L)
            lm_dn_sub2_1d <- loop_mat_sub2_1d(m_dn, 200L)
            lv_named_sub2 <- loop_vnamed_sub2(v_named, 200L)
            "#,
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lm_plain_2d)"),
            Val::Int(vec![1, 1, 0]),
            "{p:?} loop MatLgl plain [1,1]"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lm_dn_2d)[1L]"),
            Val::Int(vec![-1]),
            "{p:?} loop MatLgl dimnames [1,1]"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lm_plain_2d_again)"),
            Val::Int(vec![1, 1, 0]),
            "{p:?} loop MatLgl plain [1,1] after dimnames"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lm_plain_1d)[1L]"),
            Val::Int(vec![-1]),
            "{p:?} loop MatLgl plain [1]"
        );
        assert_eq!(
            s.val(".Call(\"rt_logical_identity\", lm_dn_1d)[1L]"),
            Val::Int(vec![-1]),
            "{p:?} loop MatLgl dimnames [1]"
        );
        if p == Profile::Bc {
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", lm_dn_sub2_2d)"),
                Val::Int(vec![1, 1, 0]),
                "{p:?} loop MatLgl dimnames [[1,1]]"
            );
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", lm_dn_sub2_1d)"),
                Val::Int(vec![1, 1, 0]),
                "{p:?} loop MatLgl dimnames [[1]]"
            );
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", lv_named_sub2)"),
                Val::Int(vec![1, 1, 0]),
                "{p:?} loop named VecLgl [[1]]"
            );
        } else {
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", lm_dn_sub2_2d)[1L]"),
                Val::Int(vec![-1]),
                "{p:?} loop MatLgl dimnames [[1,1]]"
            );
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", lm_dn_sub2_1d)[1L]"),
                Val::Int(vec![-1]),
                "{p:?} loop MatLgl dimnames [[1]]"
            );
            assert_eq!(
                s.val(".Call(\"rt_logical_identity\", lv_named_sub2)[1L]"),
                Val::Int(vec![-1]),
                "{p:?} loop named VecLgl [[1]]"
            );
        }
    }
}

#[test]
fn shared_logical_scalars_match_gnu_r_singletons() {
    booted(check_shared_logical_semantics);
}

#[test]
fn child_shared_logical_moving_gc() {
    if !in_child() {
        return;
    }
    booted(check_shared_logical_semantics);
}

#[test]
fn shared_logical_scalars_survive_moving_gc() {
    for (label, env) in [
        ("moving-gc + default freeze", &[("ROBIGO_GC_MOVE", "1")][..]),
        ("moving-gc + freeze=0", &[("ROBIGO_GC_MOVE", "1"), ("ROBIGO_GC_FREEZE", "0")][..]),
    ] {
        let (ok, out, err) = child_with_output("child_shared_logical_moving_gc", env);
        assert!(ok, "{label} failed:\nstdout:\n{out}\nstderr:\n{err}");
        assert!(
            out.contains("child_shared_logical_moving_gc ... ok") && out.contains("1 passed; 0 failed"),
            "{label} child filter did not execute the expected test:\nstdout:\n{out}\nstderr:\n{err}"
        );
    }
}

#[test]
fn eventloop_symbols_and_handlers_roundtrip() {
    for sym in [
        "R_InputHandlers",
        "R_PolledEvents",
        "R_wait_usec",
        "Rg_PolledEvents",
        "Rg_wait_usec",
        "addInputHandler",
        "removeInputHandler",
        "getInputHandler",
        "R_SelectEx",
        "R_checkActivity",
        "R_runHandlers",
        "getSelectedHandler",
        "R_setStartTime",
    ] {
        let name = std::ffi::CString::new(sym).unwrap();
        let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        assert!(!p.is_null(), "eventloop symbol {sym} is not exported");
    }
    booted(|| {
        let mut s = Session::new(Profile::Eval);
        assert_eq!(s.val(".Call(\"rt_eventloop_roundtrip_test\")"), Val::Lgl(vec![1]));
        assert_eq!(
            s.err(".Call(\"rt_eventloop_add_bad_fd\", .Call(\"rt_eventloop_fd_setsize\"))"),
            "file descriptor is too large for select()"
        );
        assert_eq!(
            s.err(".Call(\"rt_eventloop_select_bad_n\", .Call(\"rt_eventloop_fd_setsize\") + 1L)"),
            "file descriptor is too large for select()"
        );
    });
}
