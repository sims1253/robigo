//! Single-target debugger & DAP unit/integration tests (`#148`):
//! - Non-patching breakpoints on immutable `Code` blobs (`#1274`)
//! - `FrameState` stack visibility across VM + Tier 1 native JIT (`#1330`)
//! - Reserved `robigoTarget: { taskId, isolateId, processId }` event headers (`#147`)
//! - Non-forcing promise inspection in `variables`
//! - `PersistExt` snapshot-blocking policy (`SnapshotError::BlockingExtension`)
//! - Zero background threads invariant

use std::cell::RefCell;
use std::io::{BufReader, Cursor, Write};
use std::rc::Rc;

use robigo_rt::Profile;
use robigo_rtcore::{NumericPolicy, OwnedIsolate, SnapshotError};

fn dap_frame(json: &str) -> Vec<u8> {
    format!("Content-Length: {}\r\n\r\n{json}", json.len()).into_bytes()
}

struct SharedWriter(Rc<RefCell<Vec<u8>>>);
impl Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn dap_handshake_blocks_snapshot_and_emits_reserved_target_ids() {
    let mut input = Vec::new();
    input.extend_from_slice(&dap_frame(r#"{"seq":1,"type":"request","command":"initialize","arguments":{}}"#));
    input.extend_from_slice(&dap_frame(
        r#"{"seq":2,"type":"request","command":"setBreakpoints","arguments":{"source":{"path":"demo.R"},"breakpoints":[{"line":3}]}}"#,
    ));
    input.extend_from_slice(&dap_frame(r#"{"seq":3,"type":"request","command":"configurationDone"}"#));

    let out_buf = Rc::new(RefCell::new(Vec::new()));
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    robigo_rt::install_with(cx, Some(Profile::Bc));

    let threads_before = thread_count();
    robigo_rt::dap::attach_io(
        cx,
        Box::new(BufReader::new(Cursor::new(input))),
        Box::new(SharedWriter(out_buf.clone())),
    );

    if let Some(before) = threads_before {
        assert_eq!(thread_count().unwrap(), before, "DAP attach must spawn zero background threads");
    }

    // Start Image snapshot must be blocked while DebugSession is attached.
    let snap = cx.snapshot_image(
        &robigo_heap::image::Spec {
            base: 0x1000_0000,
            span: 64 * 1024 * 1024,
            build_id: [0; 32],
            key: [0; 16],
            numeric: NumericPolicy::Exact,
        },
        &robigo_heap::image::RebuiltAdmit::default(),
        &[],
        b"",
        |_, _| {},
    );
    assert!(
        matches!(snap, Err(SnapshotError::BlockingExtension(_))),
        "expected BlockingExtension while DebugSession attached, got {snap:?}"
    );

    let prog = robigo_rt::dap::handshake(cx).expect("handshake");
    assert!(prog.is_none());
    robigo_rt::dap::finish_session(cx, 0);

    let transcript = String::from_utf8(out_buf.borrow().clone()).expect("utf8 DAP output");
    assert!(transcript.contains("\"command\":\"initialize\""), "transcript:\n{transcript}");
    assert!(transcript.contains("\"xRobigoTarget\""), "transcript:\n{transcript}");
    assert!(transcript.contains("\"event\":\"initialized\""), "transcript:\n{transcript}");
    assert!(transcript.contains("\"robigoTarget\":{"), "transcript:\n{transcript}");
    assert!(transcript.contains("\"taskId\":1"), "transcript:\n{transcript}");
    assert!(transcript.contains("\"isolateId\":"), "transcript:\n{transcript}");
    assert!(transcript.contains("\"processId\":"), "transcript:\n{transcript}");
    assert!(transcript.contains("\"command\":\"setBreakpoints\""), "transcript:\n{transcript}");
    assert!(transcript.contains("\"verified\":true"), "transcript:\n{transcript}");
    assert!(transcript.contains("\"event\":\"exited\""), "transcript:\n{transcript}");
    assert!(transcript.contains("\"event\":\"terminated\""), "transcript:\n{transcript}");
}

#[cfg(target_os = "linux")]
fn thread_count() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Threads:") {
            return rest.trim().parse().ok();
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn thread_count() -> Option<usize> {
    None
}
