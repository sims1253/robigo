//! End-to-end CLI tests for `ROBIGO_FRAME_PROFILE=out.json` (`#5`).
//!
//! Verifies:
//! - Exact conformance equivalence (byte-for-byte identical stdout, stderr,
//!   and exit status with `ROBIGO_FRAME_PROFILE` ON vs OFF).
//! - Tracing never forces unevaluated promises.
//! - Fixtures covering `substitute`, `match.call`, `sys.call`, `environment`,
//!   `sys.function`, `parent.frame`, `eval`, `assign`, `get`, `exists`, `rm`,
//!   active bindings, callbacks, missing/defaulted formals, escaping frames,
//!   and callee-to-caller attribution.
//! - Source-span closure identity shared with `#1330` under `source(..., keep.source = TRUE)`.

mod common;

fn unique_path(tag: &str, ext: &str) -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("robigo-fprof-{tag}-{}-{n}.{ext}", std::process::id()))
}

fn find_closure_block<'a>(json: &'a str, name: &str) -> &'a str {
    let needle = format!("\"name\": \"{name}\"");
    let start = json.find(&needle).unwrap_or_else(|| panic!("closure {name} not found in:\n{json}"));
    // Find end of this closure object (`\n    }`)
    let rest = &json[start..];
    let end = rest.find("\n    }").map(|i| i + 6).unwrap_or(rest.len());
    &rest[..end]
}

#[test]
fn frame_profile_fixtures_and_exact_conformance_equivalence() {
    let script_path = unique_path("fixtures", "R");
    let out_json = unique_path("report", "json");
    let _ = std::fs::remove_file(&out_json);

    std::fs::write(
        &script_path,
        r#"
# 1. Pure strict closure (no frame reflection, no escape)
pure_add <- function(a, b = 5L) {
  a + b
}

# 2. substitute() + unforced promise (must NEVER be forced)
nse_sub <- function(expr, lazy_boom) {
  deparse(substitute(expr))
}

# 3. match.call() + sys.call() + sys.function()
meta_call <- function(x, y = 1L) {
  mc <- match.call()
  sc <- sys.call()
  sf <- sys.function()
  paste(length(mc), length(sc), is.function(sf))
}

# 4. Callee-to-caller attribution via parent.frame(), assign(), eval(), get(), exists(), rm()
mutate_caller <- function() {
  pf <- parent.frame()
  assign("injected", 77L, envir = pf)
  val <- eval(quote(injected + 1L), envir = pf)
  has <- exists("injected", envir = pf, inherits = FALSE)
  got <- get("injected", envir = pf, inherits = FALSE)
  rm("injected", envir = pf)
  c(val, as.integer(has), got)
}

caller_target <- function(k) {
  r <- mutate_caller()
  sum(r) + k
}

# 5. Escaping frame: returned environment() & captured closure
escape_env_fn <- function(v) {
  local_x <- v + 1L
  environment()
}

escape_clo_fn <- function(v) {
  function() v * 2L
}

# 6. Active binding + callback
active_and_cb <- function(items, cb) {
  makeActiveBinding("dyn_val", function(v) {
    if (missing(v)) 10L else v
  }, environment())
  first <- dyn_val
  res <- lapply(items, cb)
  first + sum(unlist(res))
}

boom_ran <- 0L
cat("pure:", pure_add(3L), pure_add(3L, 4L), "\n")
cat("sub:", nse_sub(1 + 2, { boom_ran <<- 1L; 99L }), "boom:", boom_ran, "\n")
cat("meta:", meta_call(10L), "\n")
cat("caller:", caller_target(2L), "\n")
e_esc <- escape_env_fn(9L)
cat("esc_env:", e_esc$local_x, "\n")
f_esc <- escape_clo_fn(6L)
cat("esc_clo:", f_esc(), "\n")
cat("active_cb:", active_and_cb(1:3, function(z) z + 1L), "\n")
"#,
    )
    .expect("write fixture script");

    let driver = format!("source(\"{}\", keep.source = TRUE)", script_path.to_string_lossy().replace('\\', "\\\\"));
    let robigo = common::robigo_bin();

    // Run 1: profiling OFF
    let off = common::command(&robigo)
        .args(["--vanilla", "-e", &driver])
        .env_remove("ROBIGO_FRAME_PROFILE")
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .output()
        .expect("run robigo without profile");
    assert!(off.status.success(), "baseline failed: {}", String::from_utf8_lossy(&off.stderr));

    // Run 2: profiling ON
    let on = common::command(&robigo)
        .args(["--vanilla", "-e", &driver])
        .env("ROBIGO_FRAME_PROFILE", &out_json)
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .output()
        .expect("run robigo with profile");
    assert!(on.status.success(), "profiled run failed: {}", String::from_utf8_lossy(&on.stderr));

    // Exact conformance equivalence: tracing must NOT alter stdout, stderr, or exit status!
    assert_eq!(on.stdout, off.stdout, "stdout differed under ROBIGO_FRAME_PROFILE!");
    assert_eq!(on.stderr, off.stderr, "stderr differed under ROBIGO_FRAME_PROFILE!");
    assert_eq!(on.status.code(), off.status.code());

    let stdout_str = String::from_utf8_lossy(&on.stdout);
    assert!(stdout_str.contains("boom: 0"), "promise forced! stdout:\n{stdout_str}");

    let json = std::fs::read_to_string(&out_json).expect("read ROBIGO_FRAME_PROFILE json");
    assert!(json.contains("\"schema_version\": 1"), "{json}");
    assert!(json.contains("\"producer\": \"robigo-frame-profile\""), "{json}");

    // 1. pure_add: pure_frame=true, calls=2, b defaulted once, source file/line recorded!
    let pure_blk = find_closure_block(&json, "pure_add");
    assert!(pure_blk.contains("\"calls\": 2"), "{pure_blk}");
    assert!(pure_blk.contains("\"pure_frame\": true"), "{pure_blk}");
    assert!(pure_blk.contains("\"defaulted_calls\": 1"), "{pure_blk}");
    assert!(pure_blk.contains("robigo-fprof-fixtures"), "missing source filename: {pure_blk}");

    // 2. nse_sub: `expr` inspected by substitute, `lazy_boom` never forced!
    let sub_blk = find_closure_block(&json, "nse_sub");
    assert!(sub_blk.contains("\"inspected_substitute_calls\": 1"), "{sub_blk}");
    assert!(sub_blk.contains("\"never_forced\": true"), "{sub_blk}");

    // 3. meta_call: match.call, sys.call, sys.function all recorded!
    let meta_blk = find_closure_block(&json, "meta_call");
    assert!(meta_blk.contains("\"inspected_match_call_calls\": 1"), "{meta_blk}");
    assert!(meta_blk.contains("\"inspected_sys_call_calls\": 1"), "{meta_blk}");
    assert!(meta_blk.contains("\"sys_function\": 1"), "{meta_blk}");

    // 4. caller_target: callee-to-caller attribution!
    // `mutate_caller` called parent.frame, assign, eval, exists, get, rm on caller_target's frame!
    let caller_blk = find_closure_block(&json, "caller_target");
    assert!(caller_blk.contains("\"parent_frame\": 1"), "{caller_blk}");
    assert!(caller_blk.contains("\"assign\": 1"), "{caller_blk}");
    assert!(caller_blk.contains("\"eval\": 1"), "{caller_blk}");
    assert!(caller_blk.contains("\"exists\": 1"), "{caller_blk}");
    assert!(caller_blk.contains("\"get\": 1"), "{caller_blk}");
    assert!(caller_blk.contains("\"remove\": 1"), "{caller_blk}");
    assert!(caller_blk.contains("\"pure_frame\": false"), "{caller_blk}");

    // 5. Escaping frames: returned environment() & captured closure!
    let esc_env_blk = find_closure_block(&json, "escape_env_fn");
    assert!(esc_env_blk.contains("\"environment\": 1"), "{esc_env_blk}");
    assert!(esc_env_blk.contains("\"escaped_return\": 1"), "{esc_env_blk}");
    assert!(esc_env_blk.contains("\"escaped_calls\": 1"), "{esc_env_blk}");

    let esc_clo_blk = find_closure_block(&json, "escape_clo_fn");
    assert!(esc_clo_blk.contains("\"escaped_closure\": 1"), "{esc_clo_blk}");
    assert!(esc_clo_blk.contains("\"escaped_calls\": 1"), "{esc_clo_blk}");

    // 6. Active binding & callback (`lapply`)!
    let ab_blk = find_closure_block(&json, "active_and_cb");
    assert!(ab_blk.contains("\"active_binding\": 1"), "{ab_blk}");
    assert!(ab_blk.contains("\"environment\": 1"), "{ab_blk}");
    assert!(json.contains("\"name\": \"lapply\""), "expected base lapply closure in trace");

    let _ = std::fs::remove_file(&script_path);
    let _ = std::fs::remove_file(&out_json);
}
