#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
mod common;

use common::*;
use robigo_rtcore::Encoding;

#[test]
fn an_embedded_nul_is_shown_as_gnu_r_shows_it() {
    let mut r = Session::new(robigo_rt::Profile::Eval);
    let cx = r.cx();
    let m = cx.scope(|cx, s| {
        let out = s.out(cx);
        let e = cx.build(out, |cx| cx.mk_string(b"a\0b\n", Encoding::Native)).unwrap_err();
        message(cx, e)
    });
    assert_eq!(m, "embedded nul in string: 'a\\0b\\n'");
    let m = cx.scope(|cx, s| {
        let out = s.out(cx);
        let e = cx.build(out, |cx| cx.mk_string(b"\xc3\xa9\0\t", Encoding::Native)).unwrap_err();
        message(cx, e)
    });
    assert_eq!(m, "embedded nul in string: 'é\\0\\t'");
    // a "bytes" string shows up to its first NUL (EncodeString's strlen)
    let m = cx.scope(|cx, s| {
        let out = s.out(cx);
        let e = cx.build(out, |cx| cx.mk_string(b"a\0b", Encoding::Bytes)).unwrap_err();
        message(cx, e)
    });
    assert_eq!(m, "embedded nul in string: 'a'");
}
