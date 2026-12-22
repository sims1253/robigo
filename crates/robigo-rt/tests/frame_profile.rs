//! Unit tests for opt-in per-closure promise & frame event profiling (`#5`).

use robigo_rtcore::OwnedIsolate;

fn eval_str(cx: &mut robigo_rtcore::Cx, src: &str) {
    cx.scope(|cx, s| {
        let parsed = s.capture(cx, |cx, out| robigo_rt::lower::parse(cx, src, out)).expect("parse");
        let g = s.root(cx, cx.global_env());
        let n = parsed.bind(cx).as_vector::<robigo_rtcore::Ref<'_>>().map_or(0, |v| v.len());
        for i in 0..n {
            let expr = s.root(cx, parsed.bind(cx).as_vector::<robigo_rtcore::Ref<'_>>().unwrap().get(i));
            let o = s.out(cx);
            robigo_rt::eval(cx, expr, g, o).expect("eval");
        }
    });
}

#[test]
fn frame_profile_blocks_snapshot_and_tracks_forcing_order_without_forcing() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    robigo_rt::install(cx);
    robigo_rt::frame_profile::enable(cx, None);

    // Must block Start Image snapshotting via `impl_blocking_ext!`.
    let snap = cx.snapshot_image(
        &robigo_heap::image::Spec {
            base: 0x1000_0000,
            span: 64 * 1024 * 1024,
            build_id: [0; 32],
            key: [0; 16],
            numeric: robigo_rtcore::NumericPolicy::Exact,
        },
        &robigo_heap::image::RebuiltAdmit::default(),
        &[],
        b"",
        |_, _| {},
    );
    assert!(snap.is_err(), "expected FrameProfileState to block Start Image snapshot");
    let err_dbg = format!("{:?}", snap.unwrap_err());
    assert!(err_dbg.contains("FrameProfileState"), "expected FrameProfileState refusal, got: {err_dbg}");
    eval_str(
        cx,
        r#"
        side_effect <- 0L
        order_fn <- function(a, b, unused, def = 42L) {
          v1 <- b
          side_effect <<- 1L
          v2 <- a
          v3 <- def
          v1 + v2 + v3
        }
        res <- order_fn(10L, 20L, { side_effect <<- 999L; 0L })
        "#,
    );

    let json = robigo_rt::frame_profile::render_json(cx).expect("render_json");
    assert!(json.contains("\"schema_version\": 1"), "{json}");
    assert!(json.contains("\"name\": \"order_fn\""), "{json}");
    // `b` was forced first (order 0) before the side effect.
    let b_pos = json.find("\"name\": \"b\"").expect("formal b in json");
    let b_slice = &json[b_pos..b_pos + 320.min(json.len() - b_pos)];
    assert!(b_slice.contains("\"forced_calls\": 1"), "b slice: {b_slice}");
    assert!(b_slice.contains("\"forced_before_side_effect_calls\": 1"), "b slice: {b_slice}");
    assert!(b_slice.contains("\"first_force_order_min\": 0"), "b slice: {b_slice}");
    // `a` was forced second (order 1) AFTER the side effect.
    let a_pos = json.find("\"name\": \"a\"").expect("formal a in json");
    let a_slice = &json[a_pos..a_pos + 320.min(json.len() - a_pos)];
    assert!(a_slice.contains("\"forced_calls\": 1"), "a slice: {a_slice}");
    assert!(a_slice.contains("\"forced_before_side_effect_calls\": 0"), "a slice: {a_slice}");
    assert!(a_slice.contains("\"first_force_order_min\": 1"), "a slice: {a_slice}");
    // `unused` was NEVER forced (side_effect stayed 1L, not 999L!).
    let u_pos = json.find("\"name\": \"unused\"").expect("formal unused in json");
    let u_slice = &json[u_pos..u_pos + 320.min(json.len() - u_pos)];
    assert!(u_slice.contains("\"forced_calls\": 0"), "unused slice: {u_slice}");
    assert!(u_slice.contains("\"never_forced\": true"), "unused slice: {u_slice}");
    // `def` was defaulted (`defaulted_calls: 1`) and forced.
    let d_pos = json.find("\"name\": \"def\"").expect("formal def in json");
    let d_slice = &json[d_pos..d_pos + 350.min(json.len() - d_pos)];
    assert!(d_slice.contains("\"defaulted_calls\": 1"), "def slice: {d_slice}");
    assert!(d_slice.contains("\"forced_calls\": 1"), "def slice: {d_slice}");

    // Confirm `side_effect` is 1L (not 999L): tracing NEVER forced `unused`!
    cx.scope(|cx, s| {
        let sym = cx.install_rooted(s, b"side_effect").unwrap();
        let g = s.root(cx, cx.global_env());
        let o = s.out(cx);
        let r = o.root();
        cx.find_var_in_frame3(g, sym, false, o).unwrap();
        let v = r.bind(cx).as_ints().expect("int")[0];
        assert_eq!(v, 1, "tracing must never force unused promises");
    });

    robigo_rt::frame_profile::disable(cx);
}
