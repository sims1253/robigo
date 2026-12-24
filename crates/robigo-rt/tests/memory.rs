#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
mod common;

use common::*;
use robigo_rt::Profile;

#[test]
fn gctorture_reads_on_as_gnu_r_does() {
    let mut s = Session::new(Profile::Eval);
    // a known state first: rt-ci's ROBIGO_GCTORTURE=1 starts with torture on
    s.val("invisible(.Internal(gctorture(FALSE)))");
    let e = s.err(".Internal(gctorture(c(TRUE, FALSE)))");
    assert_eq!(e, "[gctorture] 'length = 2' in coercion to 'logical(1)'");
    assert_eq!(s.err(".Internal(gctorture(NA))"), "[gctorture] NA in coercion to boolean");
    assert_eq!(s.err(".Internal(gctorture(NA[0]))"), "[gctorture] NA in coercion to boolean");
    assert_eq!(s.val(".Internal(gctorture(5L))"), Val::Lgl(vec![0]));
    assert_eq!(s.val(".Internal(gctorture(-1))"), Val::Lgl(vec![1]));
    assert_eq!(s.val(".Internal(gctorture(NA_real_))"), Val::Lgl(vec![1]));
    assert_eq!(s.val(".Internal(gctorture(function() 1))"), Val::Lgl(vec![1]));
    assert_eq!(s.val(".Internal(gctorture(FALSE))"), Val::Lgl(vec![1]));
    assert_eq!(s.val(".Internal(gctorture(FALSE))"), Val::Lgl(vec![0]));
}
