//! times.c & sysutils.c's time and time-limit builtins: `currentTime()`,
//! `.Internal(Sys.time())`, `proc.time()`, `.Internal(setTimeLimit)`, and
//! `.Internal(setSessionTimeLimit)`.

use crate::attrib::{Attr, Attrs};
use robigo_rtcore::{Args, Char, Cx, Encoding, Out, RResult, RSym, Root};

/// `currentTime()`: `(double) tp.tv_sec + 1e-9 * (double) tp.tv_nsec` of
/// the wall clock (`timespec_get(..., TIME_UTC)`).
// R: times.c:currentTime
#[track_caller]
pub fn current_time(why: robigo_inputs::Why) -> f64 {
    match robigo_inputs::system_time(why).duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as f64 + 1e-9 * d.subsec_nanos() as f64,
        // a clock before 1970: timespec's tv_sec is negative and tv_nsec in
        // [0, 1e9)
        Err(e) => {
            let d = e.duration();
            if d.subsec_nanos() == 0 {
                -(d.as_secs() as f64)
            } else {
                -(d.as_secs() as f64 + 1.0) + 1e-9 * (1_000_000_000 - d.subsec_nanos()) as f64
            }
        }
    }
}

/// `.Internal(Sys.time())`: [`current_time`].
// R: times.c:do_systime
pub fn do_systime(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("Sys.time", true).check_arity(cx, call, args)?;
    cx.build_scalar(out, current_time(robigo_inputs::Why::blocks("Sys.time()")))
}

/// `proc.time()` (primitive): 5-element double vector (`user.self`,
/// `sys.self`, `elapsed`, `user.child`, `sys.child`) of class `"proc_time"`.
// R: sysutils.c:do_proctime
pub fn do_proctime(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("proc.time", false).check_arity(cx, call, args)?;
    let data = cx.proc_time();
    const NAMES: [&[u8]; 5] = [b"user.self", b"sys.self", b"elapsed", b"user.child", b"sys.child"];
    cx.build(out, |cx| {
        let mut ans = cx.alloc_copy(&data)?;
        let mut names = cx.alloc_vector::<Char<'_>>(5)?;
        for (i, n) in NAMES.iter().enumerate() {
            names.set(i, cx.mk_char(n, Encoding::Native)?);
        }
        let cls = cx.mk_string(b"proc_time", Encoding::Native)?;
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: names.finish().into() });
        a.install(Attr { tag: cx.sym(RSym::Class), value: cls });
        a.apply(cx, &mut ans)?;
        ans.set_object(true);
        Ok(ans.finish().into())
    })
}

/// `.Internal(setTimeLimit(cpu, elapsed, transient))`.
// R: sysutils.c:do_setTimeLimit
pub fn do_settimelimit(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("setTimeLimit", true).check_arity(cx, call, args)?;
    let cpu = crate::coerce::vector::as_real_warn(cx, args.root(0))?;
    let elapsed = crate::coerce::vector::as_real_warn(cx, args.root(1))?;
    let transient = crate::util::as_logical(cx, args.get(cx, 2));
    cx.set_time_limit(cpu, elapsed, transient == 1);
    out.set(cx, cx.nil());
    Ok(())
}

/// `.Internal(setSessionTimeLimit(cpu, elapsed))`.
// R: sysutils.c:do_setSessionTimeLimit
pub fn do_setsessiontimelimit(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    crate::row!("setSessionTimeLimit", true).check_arity(cx, call, args)?;
    let cpu = crate::coerce::vector::as_real_warn(cx, args.root(0))?;
    let elapsed = crate::coerce::vector::as_real_warn(cx, args.root(1))?;
    cx.set_session_time_limit(cpu, elapsed);
    out.set(cx, cx.nil());
    Ok(())
}
