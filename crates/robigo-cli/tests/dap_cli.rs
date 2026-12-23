//! End-to-end single-target DAP protocol tests over stdio (`--dap`) (`#148`).
//!
//! Verifies:
//! - DAP `initialize` -> `launch` -> `setBreakpoints` -> `configurationDone`
//! - Non-patching breakpoint stop on a sourced R file (`source(..., keep.source = TRUE)`)
//! - `threads`, `stackTrace`, `scopes`, `variables` (non-forcing `<promise>` display!),
//!   `evaluate`, `next` stepping, and `continue` to `exited` + `terminated`
//! - Reserved `robigoTarget: { taskId, isolateId, processId }` headers on every event

mod common;

use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;

fn write_dap(w: &mut impl Write, json: &str) {
    write!(w, "Content-Length: {}\r\n\r\n{}", json.len(), json).expect("write DAP frame");
    w.flush().expect("flush DAP frame");
}

fn read_dap(r: &mut impl BufRead) -> Option<String> {
    let mut len: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = r.read_line(&mut line).expect("read DAP header");
        if n == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if len.is_some() {
                break;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
            len = rest.trim().parse::<usize>().ok();
        }
    }
    let mut buf = vec![0u8; len.unwrap_or(0)];
    r.read_exact(&mut buf).expect("read DAP body");
    Some(String::from_utf8(buf).expect("utf8 DAP body"))
}

fn unique_script(tag: &str) -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("robigo-dap-{tag}-{}-{n}.R", std::process::id()))
}

#[test]
fn dap_stdio_breakpoint_inspect_non_forcing_promise_step_and_evaluate() {
    let script_path = unique_script("bp");
    // Line 1: promise_holder <- function(lazy_arg, x) {
    // Line 2:   y <- x + 10L
    // Line 3:   z <- y * 2L
    // Line 4:   z
    // Line 5: }
    // Line 6: side_effect <- 0L
    // Line 7: res <- promise_holder({ side_effect <<- 99L; 1L }, 5L)
    std::fs::write(
        &script_path,
        concat!(
            "promise_holder <- function(lazy_arg, x) {\n",
            "  y <- x + 10L\n",
            "  z <- y * 2L\n",
            "  z\n",
            "}\n",
            "side_effect <- 0L\n",
            "res <- promise_holder({ side_effect <<- 99L; 1L }, 5L)\n",
        ),
    )
    .expect("write temp R script");

    let robigo = common::robigo_bin();
    let mut child = common::command(&robigo)
        .args(["--vanilla", "--dap"])
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn robigo --dap");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let path_json = script_path.to_string_lossy().replace('\\', "\\\\");

    // 1. initialize
    write_dap(&mut stdin, r#"{"seq":1,"type":"request","command":"initialize","arguments":{}}"#);
    let init_resp = read_dap(&mut stdout).expect("initialize response");
    assert!(init_resp.contains("\"command\":\"initialize\""), "{init_resp}");
    assert!(init_resp.contains("\"success\":true"), "{init_resp}");
    let init_evt = read_dap(&mut stdout).expect("initialized event");
    assert!(init_evt.contains("\"event\":\"initialized\""), "{init_evt}");
    assert!(init_evt.contains("\"robigoTarget\":"), "{init_evt}");

    // 2. launch + setBreakpoints on line 3 (`z <- y * 2L`) + configurationDone
    write_dap(
        &mut stdin,
        &format!(r#"{{"seq":2,"type":"request","command":"launch","arguments":{{"program":"{path_json}"}}}}"#),
    );
    let launch_resp = read_dap(&mut stdout).expect("launch response");
    assert!(launch_resp.contains("\"command\":\"launch\""), "{launch_resp}");

    write_dap(
        &mut stdin,
        &format!(
            r#"{{"seq":3,"type":"request","command":"setBreakpoints","arguments":{{"source":{{"path":"{path_json}"}},"breakpoints":[{{"line":3}}]}}}}"#
        ),
    );
    let bp_resp = read_dap(&mut stdout).expect("setBreakpoints response");
    assert!(bp_resp.contains("\"verified\":true"), "{bp_resp}");

    write_dap(&mut stdin, r#"{"seq":4,"type":"request","command":"configurationDone"}"#);
    let cfg_resp = read_dap(&mut stdout).expect("configurationDone response");
    assert!(cfg_resp.contains("\"command\":\"configurationDone\""), "{cfg_resp}");

    // 3. Stopped event at line 3!
    let stopped = read_dap(&mut stdout).expect("stopped event");
    assert!(stopped.contains("\"event\":\"stopped\""), "{stopped}");
    assert!(stopped.contains("\"reason\":\"breakpoint\""), "{stopped}");
    assert!(stopped.contains("\"robigoTarget\":"), "{stopped}");

    // 4. threads & stackTrace
    write_dap(&mut stdin, r#"{"seq":5,"type":"request","command":"threads"}"#);
    let threads = read_dap(&mut stdout).expect("threads response");
    assert!(threads.contains("\"id\":1"), "{threads}");

    write_dap(&mut stdin, r#"{"seq":6,"type":"request","command":"stackTrace","arguments":{"threadId":1}}"#);
    let st = read_dap(&mut stdout).expect("stackTrace response");
    assert!(st.contains("\"name\":\"promise_holder\""), "{st}");
    assert!(st.contains("\"line\":3"), "{st}");

    // 5. scopes & variables (must NOT force `lazy_arg`!)
    write_dap(&mut stdin, r#"{"seq":7,"type":"request","command":"scopes","arguments":{"frameId":1}}"#);
    let scopes = read_dap(&mut stdout).expect("scopes response");
    assert!(scopes.contains("\"name\":\"Locals\""), "{scopes}");

    write_dap(&mut stdin, r#"{"seq":8,"type":"request","command":"variables","arguments":{"variablesReference":2}}"#);
    let vars = read_dap(&mut stdout).expect("variables response");
    assert!(vars.contains("\"name\":\"y\"") && vars.contains("\"value\":\"15\""), "{vars}");
    assert!(vars.contains("\"name\":\"lazy_arg\"") && vars.contains("<promise>"), "{vars}");

    // 6. Verify `side_effect` is STILL 0L (inspecting variables did not force `lazy_arg`!)
    write_dap(
        &mut stdin,
        r#"{"seq":9,"type":"request","command":"evaluate","arguments":{"expression":"side_effect","frameId":1}}"#,
    );
    let eval_se = read_dap(&mut stdout).expect("evaluate side_effect");
    assert!(eval_se.contains("\"result\":\"0\""), "inspecting variables forced promise! {eval_se}");

    // 7. Evaluate `y + 5L` in frame 1
    write_dap(
        &mut stdin,
        r#"{"seq":10,"type":"request","command":"evaluate","arguments":{"expression":"y + 5L","frameId":1}}"#,
    );
    let eval_y = read_dap(&mut stdout).expect("evaluate y + 5L");
    assert!(eval_y.contains("\"result\":\"20\""), "{eval_y}");

    // 8. Step over (`next`) to line 4 (`z`), then verify `z == 30`
    write_dap(&mut stdin, r#"{"seq":11,"type":"request","command":"next","arguments":{"threadId":1}}"#);
    let next_resp = read_dap(&mut stdout).expect("next response");
    assert!(next_resp.contains("\"command\":\"next\""), "{next_resp}");
    let step_stopped = read_dap(&mut stdout).expect("step stopped event");
    assert!(step_stopped.contains("\"reason\":\"step\""), "{step_stopped}");

    write_dap(
        &mut stdin,
        r#"{"seq":12,"type":"request","command":"evaluate","arguments":{"expression":"z","frameId":1}}"#,
    );
    let eval_z = read_dap(&mut stdout).expect("evaluate z");
    assert!(eval_z.contains("\"result\":\"30\""), "{eval_z}");

    // 9. Continue to completion -> exited + terminated
    write_dap(&mut stdin, r#"{"seq":13,"type":"request","command":"continue","arguments":{"threadId":1}}"#);
    let cont_resp = read_dap(&mut stdout).expect("continue response");
    assert!(cont_resp.contains("\"command\":\"continue\""), "{cont_resp}");
    let exited = read_dap(&mut stdout).expect("exited event");
    assert!(exited.contains("\"event\":\"exited\"") && exited.contains("\"exitCode\":0"), "{exited}");
    assert!(exited.contains("\"robigoTarget\":"), "{exited}");
    let terminated = read_dap(&mut stdout).expect("terminated event");
    assert!(terminated.contains("\"event\":\"terminated\""), "{terminated}");

    drop(stdin);
    let status = child.wait().expect("wait dap child");
    let _ = std::fs::remove_file(&script_path);
    assert_eq!(status.code(), Some(0));
}

#[test]
fn dap_conditional_breakpoint_on_hot_closure_preserves_immutable_code() {
    let script_path = unique_script("cond");
    // Line 1: hot_fn <- function(i) {
    // Line 2:   v <- i * 2L
    // Line 3:   v + 1L
    // Line 4: }
    // Line 5: acc <- 0L
    // Line 6: for (k in 1:10) acc <- acc + hot_fn(k)
    std::fs::write(
        &script_path,
        concat!(
            "hot_fn <- function(i) {\n",
            "  v <- i * 2L\n",
            "  v + 1L\n",
            "}\n",
            "acc <- 0L\n",
            "for (k in 1:10) acc <- acc + hot_fn(k)\n",
        ),
    )
    .expect("write temp R script");

    let robigo = common::robigo_bin();
    let mut child = common::command(&robigo)
        .args(["--vanilla", "--dap"])
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("LANGUAGE", "en")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn robigo --dap");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let path_json = script_path.to_string_lossy().replace('\\', "\\\\");

    write_dap(&mut stdin, r#"{"seq":1,"type":"request","command":"initialize","arguments":{}}"#);
    let _ = read_dap(&mut stdout).expect("init resp");
    let _ = read_dap(&mut stdout).expect("init evt");

    write_dap(
        &mut stdin,
        &format!(r#"{{"seq":2,"type":"request","command":"launch","arguments":{{"program":"{path_json}"}}}}"#),
    );
    let _ = read_dap(&mut stdout).expect("launch resp");

    // Conditional breakpoint on line 3 (`v + 1L`) only when `i == 7L`.
    write_dap(
        &mut stdin,
        &format!(
            r#"{{"seq":3,"type":"request","command":"setBreakpoints","arguments":{{"source":{{"path":"{path_json}"}},"breakpoints":[{{"line":3,"condition":"i == 7L"}}]}}}}"#
        ),
    );
    let bp = read_dap(&mut stdout).expect("bp resp");
    assert!(bp.contains("\"verified\":true"), "{bp}");

    write_dap(&mut stdin, r#"{"seq":4,"type":"request","command":"configurationDone"}"#);
    let _ = read_dap(&mut stdout).expect("cfgDone resp");

    // Must stop ONLY when `i == 7L` -> `v == 14`.
    let stopped = read_dap(&mut stdout).expect("stopped event");
    assert!(stopped.contains("\"reason\":\"breakpoint\""), "{stopped}");

    write_dap(&mut stdin, r#"{"seq":5,"type":"request","command":"stackTrace","arguments":{"threadId":1}}"#);
    let st = read_dap(&mut stdout).expect("stackTrace");
    assert!(st.contains("\"name\":\"hot_fn\"") && st.contains("\"line\":3"), "{st}");

    write_dap(
        &mut stdin,
        r#"{"seq":6,"type":"request","command":"evaluate","arguments":{"expression":"v","frameId":1}}"#,
    );
    let eval_v = read_dap(&mut stdout).expect("evaluate v");
    assert!(eval_v.contains("\"result\":\"14\""), "expected v==14 when i==7, got: {eval_v}");

    write_dap(&mut stdin, r#"{"seq":7,"type":"request","command":"continue","arguments":{"threadId":1}}"#);
    let _ = read_dap(&mut stdout).expect("continue resp");
    let exited = read_dap(&mut stdout).expect("exited");
    assert!(exited.contains("\"exitCode\":0"), "{exited}");
    let _ = read_dap(&mut stdout).expect("terminated");

    drop(stdin);
    let status = child.wait().expect("wait dap child");
    let _ = std::fs::remove_file(&script_path);
    assert_eq!(status.code(), Some(0));
}
