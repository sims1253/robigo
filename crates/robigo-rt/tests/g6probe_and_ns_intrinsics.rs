//! Tests for `#1223`: reproducible `g6probe` phase instrumentation and
//! guarded base-namespace intrinsics (`exists`, multi-arg `get`, `get0`,
//! `assign`).

mod common;

use common::*;
use robigo_rt::Profile;

#[test]
fn g6probe_tracks_outermost_and_nested_phases_and_blocks_snapshots() {
    let mut s = Session::new(Profile::Bc);
    // Inactive by default: zero extension installed.
    assert!(s.cx().ext::<robigo_rt::g6probe::G6ProbeState>().is_none());
    assert!(robigo_rt::g6probe::snapshot(s.cx()).is_empty());

    robigo_rt::g6probe::enable(s.cx(), &["outer_fn", "rec_fn"], None);
    const {
        assert!(<robigo_rt::g6probe::G6ProbeState as robigo_rtcore::PersistExt>::BLOCKS_SNAPSHOT);
    }

    let out = s.val(
        r#"
        rec_fn <- function(n) if (n <= 0L) 1L else rec_fn(n - 1L) + 1L
        outer_fn <- function(k) rec_fn(k) + rec_fn(k)
        outer_fn(3L)
        "#,
    );
    assert_eq!(out, int(8));
    let snap = robigo_rt::g6probe::snapshot(s.cx());
    assert_eq!(snap.len(), 2);
    assert_eq!(snap[0].0, "outer_fn");
    assert_eq!(snap[0].1, 1, "outer_fn outermost calls");
    assert_eq!(snap[0].2, 1, "outer_fn total calls");
    assert_eq!(snap[1].0, "rec_fn");
    assert_eq!(snap[1].1, 2, "rec_fn outermost calls (2 calls from outer_fn)");
    assert_eq!(snap[1].2, 8, "rec_fn total calls (2 * 4 recursive frames)");
}

#[test]
fn base_namespace_setup_intrinsics_match_r_semantics() {
    let mut fast = Session::new(Profile::Bc);
    let mut slow = Session::new(Profile::Bc);

    // Install GNU R's exact base wrappers into `baseenv()` with `CLOENV ==
    // .BaseNamespaceEnv`, then lock `.BaseNamespaceEnv` on `fast` (enabling
    // `intrinsic.rs`) while keeping `slow` unlocked (running the R closures
    // verbatim as oracle).
    let setup_base = r#"
        mk <- function(f) { environment(f) <- .BaseNamespaceEnv; f }
        .Internal(assign("exists", mk(function(x, where = -1,
            envir = if (missing(frame)) as.environment(where) else sys.frame(frame),
            frame, mode = "any", inherits = TRUE) .Internal(exists(x, envir, mode, inherits))), baseenv(), FALSE))
        .Internal(assign("get", mk(function(x, pos = -1L, envir = as.environment(pos),
            mode = "any", inherits = TRUE) .Internal(get(x, envir, mode, inherits))), baseenv(), FALSE))
        .Internal(assign("get0", mk(function(x, envir = -1L, mode = "any", inherits = TRUE,
            ifnotfound = NULL) .Internal(get0(x, envir, mode, inherits, ifnotfound))), baseenv(), FALSE))
        .Internal(assign("assign", mk(function(x, value, pos = -1, envir = as.environment(pos),
            inherits = FALSE, immediate = TRUE) .Internal(assign(x, value, envir, inherits))), baseenv(), FALSE))
        .Internal(assign("paste0", mk(function(..., collapse = NULL, recycle0 = FALSE)
            .Internal(paste0(list(...), collapse, recycle0))), baseenv(), FALSE))
        0L
    "#;
    assert_eq!(fast.val(setup_base), int(0));
    assert_eq!(slow.val(setup_base), int(0));
    assert_eq!(fast.val(".Internal(lockEnvironment(.BaseNamespaceEnv, FALSE)); 0L"), int(0));

    let script = r#"
        parent_e <- .Internal(new.env(TRUE, baseenv(), 29L))
        child_e <- .Internal(new.env(TRUE, parent_e, 29L))
        assign("a", 42L, envir = parent_e)
        assign("b", "hello", envir = child_e, inherits = FALSE)

        test_fn <- function(e, nm, inh) {
            r1 <- exists(nm, envir = e, inherits = inh)
            r2 <- exists("missing_var", envir = e, inherits = inh)
            r3 <- get(nm, envir = e, inherits = inh)
            r4 <- get0(nm, envir = e, inherits = inh)
            r5 <- get0("missing_var", envir = e, inherits = inh, ifnotfound = -99L)
            p <- paste0("pre_", nm, "_suf")
            assign(p, 7L, envir = e, inherits = FALSE)
            r6 <- get(p, envir = e, inherits = FALSE)
            c(as.integer(r1), as.integer(r2), as.integer(r3), as.integer(r4), as.integer(r5), as.integer(r6))
        }
        r_child_t <- test_fn(child_e, "a", TRUE)
        r_child_f <- exists("a", envir = child_e, inherits = FALSE)
        r_b <- get("b", child_e)
        r_g0_null <- is.null(get0("nope", envir = child_e, inherits = FALSE))
        r_p0 <- paste0("C_", "R_identC")
        c(
            r_child_t[1L], r_child_t[2L], r_child_t[3L], r_child_t[4L], r_child_t[5L], r_child_t[6L],
            as.integer(r_child_f),
            as.integer(r_b == "hello"),
            as.integer(r_g0_null),
            as.integer(r_p0 == "C_R_identC")
        )
    "#;
    assert_eq!(fast.val(script), slow.val(script));
    assert_eq!(fast.val(script), Val::Int(vec![1, 0, 42, 42, -99, 7, 0, 1, 1, 1]));

    // Explicit `envir =` calls must preserve exact `bc_evalcount` parity with
    // un-intrinsified R closures (including under `ROBIGO_MATERIALIZE=1`).
    let parity_script = r#"
        pe <- .Internal(new.env(TRUE, baseenv(), 29L))
        assign("k1", 10L, envir = pe, inherits = FALSE)
        r1 <- exists("k1", envir = pe, inherits = FALSE)
        r2 <- get("k1", envir = pe, inherits = FALSE)
        r3 <- get0("k1", envir = pe, inherits = FALSE)
        c(as.integer(r1), r2, r3)
    "#;
    fast.cx().bc_evalcount().set(0);
    slow.cx().bc_evalcount().set(0);
    assert_eq!(fast.val(parity_script), slow.val(parity_script));
    assert_eq!(
        fast.cx().bc_evalcount().get(),
        slow.cx().bc_evalcount().get(),
        "base-namespace intrinsics must preserve exact bc_evalcount parity"
    );

    // Locked binding and locked environment must still raise the exact R error.
    let locked_err = r#"
        le <- .Internal(new.env(TRUE, baseenv(), 29L))
        assign("k", 1L, envir = le)
        .Internal(lockBinding(quote(k), le))
        assign("k", 2L, envir = le)
    "#;
    assert_eq!(fast.err(locked_err), slow.err(locked_err));
}
