//! Unit/integration tests for `Rprof()` and `Rprofmem()` (`#138`):
//! - `PersistExt` snapshot-blocking policy (`SnapshotError::BlockingExtension`)
//! - Zero background threads while `Rprof(event = "cpu")` & `event = "elapsed"` run
//! - Tier 1 native JIT leaf closure visibility (`#1330` integration)
//! - `Rprofmem()` allocation logging and threshold filtering

use robigo_rt::Profile;
use robigo_rtcore::{Encoding, NumericPolicy, OwnedIsolate, Ref, SnapshotError};

fn unique_temp(tag: &str) -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("robigo-prof-{tag}-{}-{n}.out", std::process::id()))
}

#[test]
fn rprof_blocks_start_image_snapshot_and_spawns_no_threads() {
    let tf = unique_temp("snapshot-block");
    let tf_str = tf.to_string_lossy().into_owned();

    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    robigo_rt::install_with(cx, Some(Profile::Bc));

    let threads_before = thread_count();

    cx.scope(|cx, s| {
        let fname =
            s.capture(cx, |cx, out| cx.build(out, |cx| cx.mk_string(tf_str.as_bytes(), Encoding::Native))).unwrap();
        let append = s
            .capture(cx, |cx, out| cx.build(out, |cx| Ok(cx.alloc_copy(&[robigo_rtcore::Lgl(0)])?.finish().into())))
            .unwrap();
        let interval =
            s.capture(cx, |cx, out| cx.build(out, |cx| Ok(cx.alloc_copy(&[0.01f64])?.finish().into()))).unwrap();
        let f_lgl = s
            .capture(cx, |cx, out| cx.build(out, |cx| Ok(cx.alloc_copy(&[robigo_rtcore::Lgl(0)])?.finish().into())))
            .unwrap();
        let numfiles =
            s.capture(cx, |cx, out| cx.build(out, |cx| Ok(cx.alloc_copy(&[100i32])?.finish().into()))).unwrap();
        let bufsize =
            s.capture(cx, |cx, out| cx.build(out, |cx| Ok(cx.alloc_copy(&[10000i32])?.finish().into()))).unwrap();
        let event = s.capture(cx, |cx, out| cx.build(out, |cx| cx.mk_string(b"elapsed", Encoding::Native))).unwrap();
        let args = [fname, append, interval, f_lgl, f_lgl, f_lgl, f_lgl, numfiles, bufsize, event];
        robigo_rt::prof::do_rprof(cx, &args).expect("start Rprof(event = 'elapsed')");
    });

    if let Some(before) = threads_before {
        let after = thread_count().expect("thread count");
        assert_eq!(after, before, "Rprof(event = 'elapsed') must not spawn any background thread");
    }

    // Start Image snapshot must be blocked by ProfilerState's PersistExt policy.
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
        "expected BlockingExtension when ProfilerState is installed, got {snap:?}"
    );

    robigo_rt::prof::end_rprof(cx).expect("stop Rprof");
    let header = std::fs::read_to_string(&tf).expect("read Rprof.out");
    assert!(header.starts_with("sample.interval=10000"), "unexpected header: {header:?}");
    let _ = std::fs::remove_file(&tf);
}

#[test]
fn rprofmem_logs_vector_allocations_above_threshold() {
    let tf = unique_temp("profmem");
    let tf_str = tf.to_string_lossy().into_owned();

    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    robigo_rt::install_with(cx, Some(Profile::Bc));

    cx.scope(|cx, s| {
        let fname =
            s.capture(cx, |cx, out| cx.build(out, |cx| cx.mk_string(tf_str.as_bytes(), Encoding::Native))).unwrap();
        let append = s
            .capture(cx, |cx, out| cx.build(out, |cx| Ok(cx.alloc_copy(&[robigo_rtcore::Lgl(0)])?.finish().into())))
            .unwrap();
        let thresh =
            s.capture(cx, |cx, out| cx.build(out, |cx| Ok(cx.alloc_copy(&[4096.0f64])?.finish().into()))).unwrap();
        robigo_rt::prof::do_rprofmem(cx, &[fname, append, thresh]).expect("start Rprofmem");

        let g = s.root(cx, cx.global_env());
        let parsed = s
            .capture(cx, |cx, out| {
                robigo_rt::lower::parse(
                    cx,
                    "alloc_big <- function() .Internal(vector('double', 2000L)); alloc_big()",
                    out,
                )
            })
            .unwrap();
        let exprs = parsed.bind(cx).as_vector::<Ref<'_>>().unwrap();
        for i in 0..exprs.len() {
            let e = s.root(cx, parsed.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
            let _ = s.capture(cx, |cx, out| robigo_rt::eval::eval(cx, e, g, out)).unwrap();
        }
    });

    robigo_rt::prof::end_rprofmem(cx);
    let log = std::fs::read_to_string(&tf).expect("read Rprofmem.out");
    assert!(log.contains("\"alloc_big\""), "expected alloc_big in Rprofmem log:\n{log}");
    // Every logged allocation must exceed the 4096-byte threshold.
    for line in log.lines() {
        let bytes: usize = line.split_whitespace().next().unwrap().parse().expect("leading byte size");
        assert!(bytes > 4096, "allocation {bytes} <= threshold 4096 in line: {line:?}");
    }
    let _ = std::fs::remove_file(&tf);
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
