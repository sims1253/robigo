use robigo_rtcore::Sexp;

crate::entry_internal! {
    [1] fn robigo_rtapi_parallel_nextStream(x: Sexp) -> Sexp => |cx, s| {
        robigo_stdpkgs::parallel::next_stream(cx, s, x).map(|r| r.bind(cx).sexp())
    }

    [1] fn robigo_rtapi_parallel_nextSubStream(x: Sexp) -> Sexp => |cx, s| {
        robigo_stdpkgs::parallel::next_sub_stream(cx, s, x).map(|r| r.bind(cx).sexp())
    }
}
