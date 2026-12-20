//! datetime.c's `.Internal(strptime(x, format, tz))` (with Rstrptime.h's
//! `R_strptime`), `.Internal(as.POSIXct(x, tz))`, `.Internal(as.POSIXlt(x,
//! tz))`, `.Internal(Date2POSIXlt(x, tz))` and `.Internal(POSIXlt2Date(x))`,
//! as GNU R builds them on Linux: the C library's `localtime_r`/`gmtime_r`
//! and `mktime` (`PATH 1`, no `USE_INTERNAL_MKTIME`; glibc's mktime works
//! before 1902, before 1970 and after 2037, and its `time_t` has no leap
//! seconds) and R's own `timegm00` for UTC.
//!
//! GNU R converts in a time zone other than UTC or GMT by setting `TZ` in
//! the process environment around the conversion (`set_tz`/`reset_tz`):
//! here [`clib::with_tz`] and its [`clib::TzSession`], which needs the
//! embedder's grant of environment writes. The session holds no lock: each
//! conversion takes the environment for itself. So R code runs inside it as
//! in GNU R: `strptime`'s warnings, and the errors these builtins raise
//! there, are signalled in the zone, and their handlers see `TZ` set (and
//! may change it, for the conversions after them, until `reset_tz`).

use crate::attrib::{Attr, Attrs};
use crate::util::not_yet;
use robigo_rtcore::clib::{self, Tm};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Encoding, Out, RResult, RSym, Ref, Root, View};
use robigo_text::tre::{iswspace, towlower};

const NA_INTEGER: i32 = i32::MIN;
const NA_REAL: f64 = robigo_text::NA_REAL;

/// The components of a "POSIXlt" list (datetime.c's `ltnames`).
const LTNAMES: [&[u8]; 11] =
    [b"sec", b"min", b"hour", b"mday", b"mon", b"year", b"wday", b"yday", b"isdst", b"zone", b"gmtoff"];

/// `.Internal(tzone_name())` on Windows (`Sys.timezone()`).
// R: extra/tzone/registryTZ.c:do_tzone_name
#[cfg(windows)]
pub fn do_tzone_name(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("tzone_name", true).check_arity(cx, call, args)?;
    let tz = robigo_inputs::var_os("TZ")
        .filter(|v| !v.is_empty())
        .map(|v| clib::os_bytes(v.as_os_str()).to_vec())
        .unwrap_or_else(|| b"UTC".to_vec());
    cx.build(out, |cx| cx.mk_string(&tz, Encoding::Native))
}

/// C's `(int) d` on x86-64 (`cvttsd2si`): truncation, and `INT_MIN` for NaN
/// and values outside `int` (where Rust's `as` saturates).
fn c_int(d: f64) -> i32 {
    if d.is_nan() || d >= 2147483648.0 || d <= -2147483649.0 { i32::MIN } else { d as i32 }
}

const MONTH_DAYS: [i32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

// R: datetime.c:isleap, days_in_year, days_in_month (C int arithmetic,
// which wraps on the NA year)
fn isleap(y: i32) -> bool {
    (y.wrapping_rem(4) == 0 && y.wrapping_rem(100) != 0) || y.wrapping_rem(400) == 0
}
fn days_in_year(y: i32) -> i32 {
    if isleap(y) { 366 } else { 365 }
}
fn days_in_month(mon: i32, yr: i32) -> i32 {
    if mon == 1 && isleap(1900i32.wrapping_add(yr)) { 29 } else { MONTH_DAYS[mon as usize] }
}

/// `validate_tm(tm)`: `tm` adjusted to a valid date-time; 0 if it was one,
/// -1 if it cannot be, else about the number of corrections.
// R: datetime.c:validate_tm
fn validate_tm(tm: &mut Tm) -> i32 {
    let mut res = 0;
    if tm.sec < 0 || tm.sec > 60 {
        res += 1;
        let tmp = tm.sec / 60;
        tm.sec -= 60 * tmp;
        tm.min = tm.min.wrapping_add(tmp);
        if tm.sec < 0 {
            tm.sec += 60;
            tm.min = tm.min.wrapping_sub(1);
        }
    }
    if tm.min < 0 || tm.min > 59 {
        res += 1;
        let tmp = tm.min / 60;
        tm.min -= 60 * tmp;
        tm.hour = tm.hour.wrapping_add(tmp);
        if tm.min < 0 {
            tm.min += 60;
            tm.hour = tm.hour.wrapping_sub(1);
        }
    }
    if tm.hour == 24 && tm.min == 0 && tm.sec == 0 {
        // 24:00:00
        tm.hour = 0;
        tm.mday = tm.mday.wrapping_add(1);
        if (0..=11).contains(&tm.mon) && tm.mday > days_in_month(tm.mon, tm.year) {
            tm.mon += 1;
            tm.mday = 1;
            if tm.mon == 12 {
                tm.year = tm.year.wrapping_add(1);
                tm.mon = 0;
            }
        }
    } else if tm.hour < 0 || tm.hour > 23 {
        res += 1;
        let tmp = tm.hour / 24;
        tm.hour -= 24 * tmp;
        tm.mday = tm.mday.wrapping_add(tmp);
        if tm.hour < 0 {
            tm.hour += 24;
            tm.mday = tm.mday.wrapping_sub(1);
        }
    }
    // defer fixing mday until we know the year
    if tm.mon < 0 || tm.mon > 11 {
        res += 1;
        let tmp = tm.mon / 12;
        tm.mon -= 12 * tmp;
        tm.year = tm.year.wrapping_add(tmp);
        if tm.mon < 0 {
            tm.mon += 12;
            tm.year = tm.year.wrapping_sub(1);
        }
    }
    // a limit on the loops of about 3000x round
    if tm.mday < -1000000 || tm.mday > 1000000 {
        return -1;
    }
    if tm.mday.abs() > 366 {
        res += 1;
        // first spin back until January
        while tm.mon > 0 {
            tm.mon -= 1;
            tm.mday += days_in_month(tm.mon, tm.year);
        }
        // then spin on/back by years
        while tm.mday < 1 {
            tm.year = tm.year.wrapping_sub(1);
            tm.mday += 365 + isleap(1900i32.wrapping_add(tm.year)) as i32;
        }
        loop {
            let tmp = 365 + isleap(1900i32.wrapping_add(tm.year)) as i32;
            if tm.mday <= tmp {
                break;
            }
            tm.mday -= tmp;
            tm.year = tm.year.wrapping_add(1);
        }
    }
    while tm.mday < 1 {
        res += 1;
        tm.mon -= 1;
        if tm.mon < 0 {
            tm.mon += 12;
            tm.year = tm.year.wrapping_sub(1);
        }
        tm.mday += days_in_month(tm.mon, tm.year);
    }
    loop {
        let tmp = days_in_month(tm.mon, tm.year);
        if tm.mday <= tmp {
            break;
        }
        res += 1;
        tm.mon += 1;
        if tm.mon > 11 {
            tm.mon -= 12;
            tm.year = tm.year.wrapping_add(1);
        }
        tm.mday -= tmp;
    }
    res
}

/// `mkdate00(tm)`: days since 1970-01-01, setting `tm`'s `yday` and `wday`
/// (NA for a date with an NA field).
// R: datetime.c:mkdate00
fn mkdate00(tm: &mut Tm) -> f64 {
    if tm.mday == NA_INTEGER || tm.year == NA_INTEGER || tm.mon == NA_INTEGER {
        tm.yday = NA_INTEGER;
        tm.wday = NA_INTEGER;
        return NA_REAL;
    }
    let mut day = tm.mday - 1;
    let mut year0 = 1900i32.wrapping_add(tm.year);
    let mut excess = 0.0f64;
    // (`-year0 / 400` of INT_MIN: what the oracle's build computes, the
    // quotient of the exact negation; `(int)(excess * 400)` as C casts)
    if year0 >= 400 {
        excess = ((year0 / 400) - 1) as f64;
        year0 = year0.wrapping_sub(c_int(excess * 400.0));
    } else if year0 < 0 {
        excess = (-1 - (-(year0 as i64) / 400)) as f64;
        year0 = year0.wrapping_sub(c_int(excess * 400.0));
    }
    for &d in MONTH_DAYS.iter().take(tm.mon.max(0) as usize) {
        day += d;
    }
    if tm.mon > 1 && isleap(year0) {
        day += 1;
    }
    tm.yday = day;
    if year0 > 1970 {
        for year in 1970..year0 {
            day += days_in_year(year);
        }
    } else if year0 < 1970 {
        let mut year = 1969;
        while year >= year0 {
            day -= days_in_year(year);
            year -= 1;
        }
    }
    // weekday: Epoch day was a Thursday
    tm.wday = ((day % 7) + 4) % 7;
    if tm.wday < 0 {
        tm.wday += 7;
    }
    day as f64 + excess * 146097.0
}

/// `timegm00(tm)`: seconds since the epoch of a UTC date-time (no checks).
// R: datetime.c:timegm00
fn timegm00(tm: &mut Tm) -> f64 {
    let day = mkdate00(tm);
    if day.to_bits() == NA_REAL.to_bits() {
        return NA_REAL;
    }
    tm.sec as f64 + (tm.min as f64 * 60.0) + (tm.hour as f64 * 3600.0) + day * 86400.0
}

/// `mktime0(tm, local)` (`PATH 1`, every `HAVE_WORKING_MKTIME_*` and
/// `HAVE_POSIX_LEAPSECONDS`): `-1` and `errno` set when `tm` cannot be
/// validated; else `timegm00` (UTC, `local` None) or the C library's
/// `mktime` in the session's zone, with whether it set `errno`.
// R: datetime.c:mktime0
fn mktime0(tm: &mut Tm, local: Option<&mut clib::TzSession>) -> (f64, bool) {
    if validate_tm(tm) < 0 {
        return (-1.0, true); // errno = EOVERFLOW
    }
    match local {
        None => (timegm00(tm), false),
        Some(s) => s.mktime(tm),
    }
}

/// `localtime0(&d, local, ltm)` (`PATH 1`): `localtime_r` in the session's
/// zone, or `gmtime_r` (`local` None), of `d` floored (`LOCALTIME_MK_`).
// R: datetime.c:localtime0, LOCALTIME_MK_
fn localtime0(d: f64, local: Option<&mut clib::TzSession>) -> Option<Tm> {
    match local {
        None => gmtime0(d),
        Some(s) => s.localtime(time_t_of(d)),
    }
}

/// `LOCALTIME_MK_`'s `(time_t) d`, one less for a negative fraction.
fn time_t_of(d: f64) -> i64 {
    // (time_t) d, as C converts (NaN and out of range give INT64_MIN on
    // x86-64)
    let mut t = if d.is_nan() || d >= 9.223372036854776e18 || d < -9.223372036854776e18 { i64::MIN } else { d as i64 };
    if d < 0.0 && d != t as f64 {
        t = t.wrapping_sub(1);
    }
    t
}

/// `localtime0(&d, local = 0, ltm)` (`PATH 1`): gmtime_r of `d` floored.
// R: datetime.c:localtime0, LOCALTIME_MK_
fn gmtime0(d: f64) -> Option<Tm> {
    clib::gmtime(time_t_of(d))
}

/// `glibc_fix(tm, &invalid)`: the current local date's year, and month and
/// day when neither is known; an unknown day with a known month is invalid.
// R: datetime.c:glibc_fix
fn glibc_fix(tm: &mut Tm, invalid: &mut bool, local: Option<&mut clib::TzSession>) {
    // localtime_r(time(NULL)): in the time zone set_tz set, if any
    let now = clib::time_now(robigo_inputs::Why::blocks("glibc_fix: the current date fills a date's missing fields"));
    let tm0 = match local {
        Some(s) => s.localtime(now),
        None => clib::localtime(now),
    }
    .unwrap_or_default();
    if tm.year == NA_INTEGER {
        tm.year = tm0.year;
    }
    if tm.mon != NA_INTEGER && tm.mday != NA_INTEGER {
        return;
    }
    // at least one of the month and the day of the month is missing
    if tm.yday != NA_INTEGER {
        // since we have yday, let that take precedence over mon/mday
        let (mut yday, mut mon) = (tm.yday, 0);
        loop {
            // past December (a day 366 in a common year) C reads beyond
            // month_days; the month of 12 it leaves makes the date invalid
            if mon > 11 {
                break;
            }
            let tmp = days_in_month(mon, tm.year);
            if yday < tmp {
                break;
            }
            yday -= tmp;
            mon += 1;
        }
        tm.mon = mon;
        tm.mday = yday + 1;
    } else {
        if tm.mday == NA_INTEGER {
            if tm.mon != NA_INTEGER {
                *invalid = true;
                return;
            }
            tm.mday = tm0.mday;
        }
        if tm.mon == NA_INTEGER {
            tm.mon = tm0.mon;
        }
    }
}

// --- R_strptime (Rstrptime.h) ---------------------------------------------

const WEEKDAY_NAME: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const AB_WEEKDAY_NAME: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTH_NAME: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const AB_MONTH_NAME: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const AM_PM: [&str; 2] = ["AM", "PM"];

// R: Rstrptime.h:__mon_yday
const MON_YDAY: [[i32; 13]; 2] = [
    [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334, 365],
    [0, 31, 60, 91, 121, 152, 182, 213, 244, 274, 305, 335, 366],
];

// R: Rstrptime.h:__isleap
fn gisleap(year: i32) -> bool {
    year.wrapping_rem(4) == 0 && (year.wrapping_rem(100) != 0 || year.wrapping_rem(400) == 0)
}

/// `__mon_yday[leap][t_mon - 1]` as C reads it: the two rows are one array,
/// so `t_mon` 0 of the leap row is the normal row's last entry (a negative
/// `yday` from `%U`/`%W` gets there). Before the normal row C reads outside
/// the table; `None` makes that element's day of the month NA, which its
/// month of -1 makes invalid in GNU R anyway.
fn mon_yday_prev(leap: usize, t_mon: usize) -> Option<i32> {
    let k = (leap * 13 + t_mon).checked_sub(1)?;
    Some(MON_YDAY[k / 13][k % 13])
}

/// `day_of_the_week(tm)`.
// R: Rstrptime.h:day_of_the_week
fn day_of_the_week(tm: &mut Tm) {
    // R bug fix: day_of_the_week needs year, month, mday set
    if tm.year == NA_INTEGER || tm.mon == NA_INTEGER || tm.mday == NA_INTEGER {
        return;
    }
    let corr_year = 1900i32.wrapping_add(tm.year) - (tm.mon < 2) as i32;
    let q = corr_year / 4;
    let wday = -473 + (365i32.wrapping_mul(tm.year - 70)) + q - (q / 25) + ((q % 25) < 0) as i32 + ((q / 25) / 4)
        // no check on month in range
        + MON_YDAY[0][tm.mon.clamp(0, 12) as usize]
        + tm.mday
        - 1;
    tm.wday = ((wday % 7) + 7) % 7;
}

/// `day_of_the_year(tm)`.
// R: Rstrptime.h:day_of_the_year
fn day_of_the_year(tm: &mut Tm) {
    if tm.year == NA_INTEGER || tm.mon == NA_INTEGER || tm.mday == NA_INTEGER {
        return;
    }
    tm.yday = MON_YDAY[gisleap(1900i32.wrapping_add(tm.year)) as usize][tm.mon.clamp(0, 12) as usize] + (tm.mday - 1);
}

/// One `R_strptime` call's state: the fields it fills, and the warnings it
/// gave (GNU R's `warning()`s, in order).
struct Strptime<'a> {
    tm: &'a mut Tm,
    psecs: &'a mut f64,
    poffset: &'a mut i32,
    /// `mbcslocale`: `w_strptime_internal` (`%OS` read by `wcstod`), else
    /// `strptime_internal` (`R_strtod`).
    wide: bool,
    loc: robigo_text::Locale,
    warnings: Vec<String>,
}

/// What stopped a conversion: GNU R's `error()`.
#[derive(Clone)]
struct StrptimeError(String);

impl Strptime<'_> {
    /// `w_strptime_internal(rp, fmt, ...)` / `strptime_internal`: the position
    /// after what `fmt` matched in `s`, or `None` (C's NULL). `s` and `fmt`
    /// are code points (bytes outside a multibyte locale); past their end is
    /// C's NUL.
    // R: Rstrptime.h:w_strptime_internal, strptime_internal
    fn internal(&mut self, s: &[u32], mut rp: usize, fmt: &[u32]) -> Result<Option<usize>, StrptimeError> {
        let at = |i: usize| s.get(i).copied().unwrap_or(0);
        let fat = |i: usize| fmt.get(i).copied().unwrap_or(0);
        let mut f = 0usize;
        let (mut have_i, mut is_pm) = (false, false);
        let mut century = -1;
        let mut want_century = false;
        let (mut have_wday, mut want_xday, mut have_yday, mut have_mon, mut have_mday) =
            (false, false, false, false, false);
        let (mut have_uweek, mut have_wweek) = (false, false);
        let mut week_no = 0;
        macro_rules! fail {
            () => {
                return Ok(None)
            };
        }
        // get_number(from, to, n): spaces skipped, at least one digit, at
        // most n, in [from, to]
        macro_rules! get_number {
            ($from:expr, $to:expr, $n:expr) => {{
                let mut n: i32 = $n;
                let mut val: i32 = 0;
                while at(rp) == ' ' as u32 {
                    rp += 1;
                }
                if at(rp) < '0' as u32 || at(rp) > '9' as u32 {
                    fail!();
                }
                loop {
                    val = val.wrapping_mul(10).wrapping_add((at(rp) - '0' as u32) as i32);
                    rp += 1;
                    n -= 1;
                    if !(n > 0 && at(rp) >= '0' as u32 && at(rp) <= '9' as u32) {
                        break;
                    }
                }
                if !($from..=$to).contains(&val) {
                    fail!();
                }
                val
            }};
        }
        // w_match_string: case-insensitive, advancing on a match
        let loc = self.loc;
        let match_string = |name: &str, rp: &mut usize| -> bool {
            let mut i = *rp;
            for c in name.chars() {
                let b = s.get(i).copied().unwrap_or(0);
                if b == 0 || towlower(c as u32, loc) != towlower(b, loc) {
                    return false;
                }
                i += 1;
            }
            *rp = i;
            true
        };
        while fat(f) != 0 {
            // a white space in the format matches 0 or more white space
            if iswspace(fat(f), self.loc) {
                while iswspace(at(rp), self.loc) {
                    rp += 1;
                }
                f += 1;
                continue;
            }
            // any character but `%` must be matched by the same character
            if fat(f) != '%' as u32 {
                let (a, b) = (fat(f), at(rp));
                f += 1;
                rp += 1;
                if a != b {
                    fail!();
                }
                continue;
            }
            f += 1;
            // (the `E` modifier's `goto start_over`)
            loop {
                let c = char::from_u32(fat(f)).unwrap_or('\0');
                f += 1;
                match c {
                    '%' => {
                        let b = at(rp);
                        rp += 1;
                        if b != '%' as u32 {
                            fail!();
                        }
                    }
                    'a' | 'A' => {
                        // try full name first
                        let mut cnt = (0..7).find(|&k| match_string(WEEKDAY_NAME[k], &mut rp));
                        if cnt.is_none() {
                            cnt = (0..7).find(|&k| match_string(AB_WEEKDAY_NAME[k], &mut rp));
                        }
                        let Some(cnt) = cnt else { fail!() };
                        self.tm.wday = cnt as i32;
                        have_wday = true;
                    }
                    'b' | 'B' | 'h' => {
                        let mut cnt = (0..12).find(|&k| match_string(MONTH_NAME[k], &mut rp));
                        if cnt.is_none() {
                            cnt = (0..12).find(|&k| match_string(AB_MONTH_NAME[k], &mut rp));
                        }
                        let Some(cnt) = cnt else { fail!() };
                        self.tm.mon = cnt as i32;
                        want_xday = true;
                    }
                    'c' => match self.recursive(s, rp, "%a %b %e %H:%M:%S %Y")? {
                        Some(r) => rp = r,
                        None => fail!(),
                    },
                    'C' => {
                        century = get_number!(0, 99, 2);
                        want_xday = true;
                    }
                    'd' | 'e' => {
                        self.tm.mday = get_number!(1, 31, 2);
                        have_mday = true;
                        want_xday = true;
                    }
                    'F' => {
                        match self.recursive(s, rp, "%Y-%m-%d")? {
                            Some(r) => rp = r,
                            None => fail!(),
                        }
                        want_xday = true;
                    }
                    'x' | 'D' => {
                        match self.recursive(s, rp, "%y/%m/%d")? {
                            Some(r) => rp = r,
                            None => fail!(),
                        }
                        want_xday = true;
                    }
                    'k' | 'H' => {
                        // allow 24:00:00
                        self.tm.hour = get_number!(0, 24, 2);
                        have_i = false;
                    }
                    'l' | 'I' => {
                        self.tm.hour = get_number!(1, 12, 2) % 12;
                        have_i = true;
                    }
                    'j' => {
                        self.tm.yday = get_number!(1, 366, 3) - 1;
                        have_yday = true;
                    }
                    'm' => {
                        self.tm.mon = get_number!(1, 12, 2) - 1;
                        have_mon = true;
                        want_xday = true;
                    }
                    'M' => self.tm.min = get_number!(0, 59, 2),
                    'n' | 't' => {
                        while iswspace(at(rp), self.loc) {
                            rp += 1;
                        }
                    }
                    'p' => {
                        if !match_string(AM_PM[0], &mut rp) {
                            if match_string(AM_PM[1], &mut rp) {
                                is_pm = true;
                            } else {
                                fail!();
                            }
                        }
                    }
                    'r' => match self.recursive(s, rp, "%I:%M:%S %p")? {
                        Some(r) => rp = r,
                        None => fail!(),
                    },
                    'R' => match self.recursive(s, rp, "%H:%M")? {
                        Some(r) => rp = r,
                        None => fail!(),
                    },
                    's' => {
                        // the number of seconds may be very high: read it
                        // character by character (time_t, which wraps)
                        if at(rp) < '0' as u32 || at(rp) > '9' as u32 {
                            fail!();
                        }
                        let mut secs: i64 = 0;
                        loop {
                            secs = secs.wrapping_mul(10).wrapping_add((at(rp) - '0' as u32) as i64);
                            rp += 1;
                            if !(at(rp) >= '0' as u32 && at(rp) <= '9' as u32) {
                                break;
                            }
                        }
                        match clib::localtime(secs) {
                            Some(t) => *self.tm = t,
                            None => fail!(),
                        }
                    }
                    'S' => self.tm.sec = get_number!(0, 61, 2),
                    'X' | 'T' => match self.recursive(s, rp, "%H:%M:%S")? {
                        Some(r) => rp = r,
                        None => fail!(),
                    },
                    'u' => {
                        self.tm.wday = get_number!(1, 7, 1) % 7;
                        have_wday = true;
                    }
                    'g' => {
                        // XXX This cannot determine any field in TM.
                        let _ = get_number!(0, 99, 2);
                    }
                    'G' => {
                        if at(rp) < '0' as u32 || at(rp) > '9' as u32 {
                            fail!();
                        }
                        // XXX Ignore the number
                        loop {
                            rp += 1;
                            if !(at(rp) >= '0' as u32 && at(rp) <= '9' as u32) {
                                break;
                            }
                        }
                    }
                    'U' => {
                        week_no = get_number!(0, 53, 2);
                        have_uweek = true;
                    }
                    'W' => {
                        week_no = get_number!(0, 53, 2);
                        have_wweek = true;
                    }
                    'V' => {
                        let _ = get_number!(0, 53, 2);
                    }
                    'w' => {
                        self.tm.wday = get_number!(0, 6, 1);
                        have_wday = true;
                    }
                    'y' => {
                        // values in the range 69-99 refer to the twentieth
                        // century
                        let ival = get_number!(0, 99, 2);
                        self.tm.year = if ival >= 69 { ival } else { ival + 100 };
                        want_century = true;
                        want_xday = true;
                    }
                    'Y' => {
                        self.tm.year = get_number!(0, 9999, 4) - 1900;
                        want_century = false;
                        want_xday = true;
                    }
                    'z' => {
                        let (mut n, mut val) = (0, 0i32);
                        while at(rp) == ' ' as u32 {
                            rp += 1;
                        }
                        if at(rp) != '+' as u32 && at(rp) != '-' as u32 {
                            fail!();
                        }
                        let neg = at(rp) == '-' as u32;
                        rp += 1;
                        while n < 4 && at(rp) >= '0' as u32 && at(rp) <= '9' as u32 {
                            val = val * 10 + (at(rp) - '0' as u32) as i32;
                            rp += 1;
                            n += 1;
                        }
                        if n != 4 {
                            fail!();
                        }
                        // the minutes into decimal
                        if val % 100 >= 60 {
                            fail!();
                        }
                        val = (val / 100) * 100 + ((val % 100) * 50) / 30;
                        if val > 1400 {
                            self.warnings.push("values for %z outside +/-1400 are an error".to_owned());
                            fail!();
                        }
                        let off = (val * 3600) / 100;
                        *self.poffset = if neg { -off } else { off };
                    }
                    'Z' => return Err(StrptimeError("use of %Z for input is not supported".to_owned())),
                    'E' => {
                        // no information about the era format: the normal one
                        let n = char::from_u32(fat(f)).unwrap_or('\0');
                        if !matches!(n, 'c' | 'C' | 'y' | 'Y' | 'x' | 'X') {
                            fail!();
                        }
                        continue;
                    }
                    'O' => {
                        let o = char::from_u32(fat(f)).unwrap_or('\0');
                        f += 1;
                        match o {
                            'd' | 'e' => {
                                self.tm.mday = get_number!(1, 31, 2);
                                have_mday = true;
                                want_xday = true;
                            }
                            'H' => {
                                self.tm.hour = get_number!(0, 23, 2);
                                have_i = false;
                            }
                            'I' => {
                                self.tm.hour = get_number!(1, 12, 2) % 12;
                                have_i = true;
                            }
                            'm' => {
                                self.tm.mon = get_number!(1, 12, 2) - 1;
                                have_mon = true;
                                want_xday = true;
                            }
                            'M' => self.tm.min = get_number!(0, 59, 2),
                            'S' => {
                                if fat(f) >= '0' as u32 && fat(f) <= '9' as u32 {
                                    f += 1;
                                }
                                let rest = &s[rp.min(s.len())..];
                                let (sval, used) = if self.wide {
                                    match clib::wcstod_of(rest) {
                                        Some(r) => r,
                                        None => {
                                            return Err(StrptimeError(
                                                "robigo: strptime()'s %OS without a C.UTF-8 locale in the C \
                                                 library is not implemented yet"
                                                    .to_owned(),
                                            ));
                                        }
                                    }
                                } else {
                                    // R_strtod, to read "Inf"
                                    let b: Vec<u8> = rest.iter().map(|&c| c as u8).collect();
                                    robigo_text::strtod::r_strtod(&b)
                                };
                                if (0.0..=61.0).contains(&sval) {
                                    self.tm.sec = c_int(sval);
                                    *self.psecs = sval;
                                } else if sval.is_infinite() {
                                    *self.psecs = sval;
                                } else {
                                    self.tm.sec = NA_INTEGER;
                                    *self.psecs = NA_REAL;
                                }
                                rp += used;
                            }
                            'U' => {
                                week_no = get_number!(0, 53, 2);
                                have_uweek = true;
                            }
                            'W' => {
                                week_no = get_number!(0, 53, 2);
                                have_wweek = true;
                            }
                            'V' => {
                                let _ = get_number!(0, 53, 2);
                            }
                            'w' => {
                                self.tm.wday = get_number!(0, 6, 1);
                                have_wday = true;
                            }
                            'y' => {
                                let ival = get_number!(0, 99, 2);
                                self.tm.year = if ival >= 69 { ival } else { ival + 100 };
                                want_xday = true;
                            }
                            _ => fail!(),
                        }
                    }
                    _ => fail!(),
                }
                break;
            }
        }
        let tm = &mut *self.tm;
        if have_i && is_pm {
            tm.hour += 12;
        }
        if century != -1 {
            tm.year = if want_century { tm.year % 100 + (century - 19) * 100 } else { (century - 19) * 100 };
        }
        if want_xday && !have_wday {
            if !(have_mon && have_mday) && have_yday {
                // have_yday, so this must have come from %j
                let mut t_mon = 0usize;
                let yr = 1900i32.wrapping_add(tm.year);
                let leap = gisleap(yr) as usize;
                if tm.yday > if gisleap(yr) { 365 } else { 364 } {
                    self.warnings.push(format!("day-of-year {} in year {} is invalid\n", tm.yday + 1, yr));
                    t_mon = 12; // this will give an invalid mday, so invalid tm
                } else {
                    while MON_YDAY[leap][t_mon] <= tm.yday {
                        t_mon += 1;
                    }
                }
                if !have_mon {
                    tm.mon = t_mon as i32 - 1;
                }
                if !have_mday {
                    tm.mday = mon_yday_prev(leap, t_mon).map_or(NA_INTEGER, |d| tm.yday - d + 1);
                }
            }
            day_of_the_week(tm);
        }
        if want_xday && !have_yday {
            day_of_the_year(tm);
        }
        if (have_uweek || have_wweek) && have_wday {
            let (save_wday, save_mday, save_mon) = (tm.wday, tm.mday, tm.mon);
            let w_offset = if have_uweek { 0 } else { 1 };
            tm.mday = 1;
            tm.mon = 0;
            day_of_the_week(tm);
            if have_mday {
                tm.mday = save_mday;
            }
            if have_mon {
                tm.mon = save_mon;
            }
            if !have_yday {
                // yday from week and day-of-the-week (not validated)
                let del = save_wday - w_offset;
                tm.yday = (7 - (tm.wday - w_offset)) % 7 + (week_no - (del >= 0) as i32) * 7 + del;
            }
            if !have_mday || !have_mon {
                let mut t_mon = 0usize;
                let yr = 1900i32.wrapping_add(tm.year);
                let leap = gisleap(yr) as usize;
                if tm.yday > if gisleap(yr) { 365 } else { 364 } {
                    self.warnings.push(format!("(0-based) yday {} in year {} is invalid\n", tm.yday, yr));
                    t_mon = 12;
                } else {
                    while MON_YDAY[leap][t_mon] <= tm.yday {
                        t_mon += 1;
                    }
                }
                if !have_mon {
                    tm.mon = t_mon as i32 - 1;
                }
                if !have_mday {
                    tm.mday = mon_yday_prev(leap, t_mon).map_or(NA_INTEGER, |d| tm.yday - d + 1);
                }
            }
            tm.wday = save_wday;
        }
        Ok(Some(rp))
    }

    /// `recursive(new_fmt)`.
    fn recursive(&mut self, s: &[u32], rp: usize, fmt: &str) -> Result<Option<usize>, StrptimeError> {
        let f: Vec<u32> = fmt.chars().map(|c| c as u32).collect();
        self.internal(s, rp, &f)
    }
}

/// `R_strptime(buf, format, tm, psecs, poffset)`: whether `buf` matched
/// `format`. In a multibyte locale both are converted to wide characters
/// first (`mbstowcs`, at most 1000 of them): `buf` here, into `chars` (a
/// buffer the caller keeps across elements), `format` once for every
/// element it serves ([`strptime_format`]), its error raised after
/// `buf`'s, as GNU R converts `buf` first.
// R: Rstrptime.h:R_strptime
fn r_strptime(
    p: &mut Strptime<'_>,
    buf: &[u8],
    format: &Result<Vec<u32>, StrptimeError>,
    chars: &mut Vec<u32>,
) -> Result<bool, StrptimeError> {
    to_chars(p.wide, buf, chars, "invalid multibyte input string", "input string is too long")?;
    let f = format.as_ref().map_err(|e| e.clone())?;
    Ok(p.internal(chars, 0, f)?.is_some())
}

/// A `strptime` format as [`r_strptime`] reads it, or its error.
fn strptime_format(wide: bool, format: &[u8]) -> Result<Vec<u32>, StrptimeError> {
    let mut f = Vec::new();
    to_chars(wide, format, &mut f, "invalid multibyte format string", "format string is too long")?;
    Ok(f)
}

/// `x`'s characters into `out` (its bytes, or in a multibyte locale its
/// wide characters, at most 1000, else `long`; `invalid` for bytes that
/// are not UTF-8), ending at the first NUL as a C string does.
// R: Rstrptime.h:R_strptime (mbstowcs)
fn to_chars(wide: bool, x: &[u8], out: &mut Vec<u32>, invalid: &str, long: &str) -> Result<(), StrptimeError> {
    out.clear();
    if wide {
        let s = std::str::from_utf8(x).map_err(|_| StrptimeError(invalid.to_owned()))?;
        out.extend(s.chars().map(|c| c as u32));
        if out.len() > 1000 {
            return Err(StrptimeError(long.to_owned()));
        }
    } else {
        out.extend(x.iter().map(|&c| c as u32));
    }
    if let Some(k) = out.iter().position(|&c| c == 0) {
        out.truncate(k);
    }
    Ok(())
}

// --- the builtins -------------------------------------------------------

/// `GET_tz_n_CHECK`'s `tz`: the `tz` argument, or `TZ` for "", and
/// whether it is UTC (`isUTC`).
// R: datetime.c:GET_tz_n_CHECK
fn get_tz(cx: &mut Cx, stz: Root<'_>) -> RResult<(Vec<u8>, bool)> {
    // (isString first: LENGTH only of a character vector)
    if stz.bind(cx).sexptype() == STRSXP {
        refuse_altrep(cx, stz, "a package ALTREP 'tz'")?;
    }
    let tz = match stz.bind(cx).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 => v.get(0).bytes().to_vec(),
        _ => return Err(cx.error("invalid 'tz' value")),
    };
    let tz = if tz.is_empty() {
        robigo_inputs::var_os("TZ").map(|p| robigo_rtcore::clib::os_bytes(p.as_os_str()).to_vec()).unwrap_or_default()
    } else {
        tz
    };
    let is_utc = tz == b"GMT" || tz == b"UTC";
    Ok((tz, is_utc))
}

/// robigo's "not implemented" error for a package ALTREP `v`, whose
/// methods GNU R runs where this is called.
fn refuse_altrep(cx: &mut Cx, v: Root<'_>, what: &str) -> RResult<()> {
    if v.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, None, what));
    }
    Ok(())
}

/// `setAttrib(to, R_NamesSymbol, names)` (`namesgets`: short names padded
/// with NA, a package ALTREP vector's Length method run) when `names` is
/// not NULL.
// R: attrib.c:setAttrib
fn set_names_from<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, to: Root<'_>, names: Option<Root<'_>>) -> RResult<()> {
    match names {
        Some(nm) => crate::attrib::set::namesgets(cx, to, nm),
        None => {
            let _ = s;
            Ok(())
        }
    }
}

/// `getAttrib(x, R_NamesSymbol)`, rooted in `s`; None for NULL.
fn names_of<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, x: Root<'_>) -> Option<Root<'s>> {
    let nm = crate::attrib::names(x.bind(cx))?;
    Some(s.root(cx, nm))
}

/// `classgets(x, c(classes))`.
fn set_class_of(cx: &mut Cx, s: robigo_rtcore::Scope<'_>, x: Root<'_>, classes: &[&[u8]]) -> RResult<()> {
    let k = s.capture(cx, |cx, o| {
        cx.build(o, |cx| {
            let mut k = cx.alloc_vector::<Char<'_>>(classes.len())?;
            for (i, c) in classes.iter().enumerate() {
                k.set(i, cx.mk_char(c, Encoding::Native)?);
            }
            Ok(k.finish().into())
        })
    })?;
    crate::attrib::set::classgets(cx, x, k)
}

/// The year component (`VECTOR_ELT(ans, 5)`) of a "POSIXlt" list, rooted.
fn year_of<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, ans: Root<'_>) -> Root<'s> {
    let y = ans.bind(cx).as_vector::<Ref<'_>>().unwrap().get(5);
    s.root(cx, y)
}

/// `GET_tz_n_CHECK`'s `set_tz(tz, &tzsi)`, `f`, then `reset_tz`: `f` runs
/// in the zone (with the session; None for UTC, which needs none), after
/// `set_tz`'s warning. R code may run in `f` (a handler of its warnings and
/// errors) and sees `TZ` set, as in GNU R.
// R: datetime.c:GET_tz_n_CHECK, set_tz, reset_tz
fn in_tz<R>(
    cx: &mut Cx,
    tz: &[u8],
    is_utc: bool,
    what: &str,
    f: impl FnOnce(&mut Cx, Option<&mut clib::TzSession>) -> RResult<R>,
) -> RResult<R> {
    if cx.under_loader() {
        return Err(not_yet(cx, None, &format!("{what} inside a shared library initializer or finalizer")));
    }
    if is_utc {
        return f(cx, None);
    }
    let r = clib::with_tz(cx, tz, |cx, s| {
        tz_warn(cx, s.set_failed)?;
        f(cx, Some(s))
    });
    match r {
        Ok(r) => r,
        Err(clib::TzError::TooLong) => Err(tz_error(cx, "time zone specification is too long")),
        Err(clib::TzError::Refused(r)) => Err(not_yet(
            cx,
            None,
            &format!(
                "{what} in a time zone other than UTC or GMT without the process environment's writes ({r:?}): GNU R sets TZ"
            ),
        )),
        Err(clib::TzError::NotRestored(r)) => Err(not_yet(
            cx,
            None,
            &format!(
                "{what} putting TZ back after the conversion when the process environment may no longer be written ({r:?})"
            ),
        )),
        Err(clib::TzError::NoZoneData) => Err(not_yet(
            cx,
            None,
            &format!("{what} in a time zone other than UTC where the C library has no time zone data (WASI)"),
        )),
    }
}

/// GNU R's `error(msg)` after `prepare_reset_tz`: its `CTXT_CCODE`
/// context, begun with the call R_NilValue, is the one `error()` finds, so
/// the call is NULL (the byte code's expression while byte code runs).
// R: datetime.c:prepare_reset_tz
fn tz_error(cx: &mut Cx, msg: &str) -> robigo_rtcore::RError {
    cx.error_in_ccode_context(msg)
}

/// `set_tz`'s one error, where `GET_tz_n_CHECK` calls it: a previous `TZ`
/// longer than 1000 bytes, when the zone is not UTC (before anything
/// later in the builtin is checked).
// R: datetime.c:set_tz
fn set_tz_check(cx: &mut Cx, is_utc: bool) -> RResult<()> {
    if !is_utc && robigo_inputs::var_os("TZ").is_some_and(|p| robigo_rtcore::clib::os_bytes(p.as_os_str()).len() > 1000)
    {
        return Err(tz_error(cx, "time zone specification is too long"));
    }
    Ok(())
}

/// `set_tz`'s warning ("problem with setting timezone"), given in the zone
/// before the conversions run, as `set_tz` gives it.
fn tz_warn(cx: &mut Cx, set_failed: bool) -> RResult<()> {
    if set_failed {
        cx.warning("problem with setting timezone")?;
    }
    Ok(())
}

/// `.Internal(strptime(x, format, tz))`: `x` read with `format`, a "POSIXlt"
/// list of 11 components, recycled to the longer of the two.
// R: datetime.c:do_strptime
pub fn do_strptime(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("strptime", true).check_arity(cx, call, args)?;
    if args.get(cx, 0).sexptype() != STRSXP {
        return Err(cx.error("invalid 'x' argument"));
    }
    let sformat = args.get(cx, 1);
    if sformat.sexptype() == STRSXP {
        // XLENGTH(sformat)
        refuse_altrep(cx, args.root(1), "strptime() of a package ALTREP 'format'")?;
    }
    let sformat = args.get(cx, 1);
    if sformat.sexptype() != STRSXP || sformat.len() == Some(0) {
        return Err(cx.error("invalid 'format' argument"));
    }
    // GET_tz_CHECK_n_TZONE
    let (tz, is_utc) = get_tz(cx, args.root(2))?;
    set_tz_check(cx, is_utc)?;
    // XLENGTH(x)
    refuse_altrep(cx, args.root(0), "strptime() of a package ALTREP 'x'")?;
    let n = args.get(cx, 0).len().unwrap_or(0);
    let m = args.get(cx, 1).len().unwrap_or(0);
    let nn = if n > 0 { m.max(n) } else { 0 };
    let loc = cx.locale();
    let wide = loc.utf8;
    // the conversions run in the zone set_tz set; their warnings and errors
    // are raised there, as R_strptime raises them (R code may see TZ)
    let (tzone, rows) = in_tz(cx, &tz, is_utc, "strptime()", |cx, mut sess| {
        // SET_TZONE: now, in case the conversions change it
        let tzone: Vec<Vec<u8>> = match sess.as_deref() {
            None => vec![tz.clone()],
            Some(s) => {
                let [a, b] = s.tzname();
                vec![tz.clone(), a.to_vec(), b.to_vec()]
            }
        };
        let mut rows: Vec<LtRow> = Vec::with_capacity(nn);
        let mut zones = Zones::default();
        // kept across elements: x's bytes and characters, and the formats as
        // r_strptime reads them, each made at its first use (a format that
        // only NA elements would use is never translated, as in GNU R).
        // A short format that recycles keeps each element's (`per_index`);
        // any other keeps the last one, reused while the next element's
        // bytes are the same (`rep(f, n)`), so what is kept stays bounded.
        let (mut xs, mut chars) = (Vec::new(), Vec::new());
        let per_index = m <= 64 && m < nn;
        let mut fmts: Vec<Option<Result<Vec<u32>, StrptimeError>>> = if per_index { vec![None; m] } else { Vec::new() };
        let mut last: Option<(Vec<u8>, Result<Vec<u32>, StrptimeError>)> = None;
        for i in 0..nn {
            let tr = {
                let x = args.get(cx, 0).as_vector::<Char<'_>>().unwrap().get(i % n);
                if x == cx.na_string() {
                    None
                } else {
                    fn tr(
                        c: Char<'_>,
                        loc: robigo_rtcore::Locale,
                    ) -> Result<std::borrow::Cow<'_, [u8]>, robigo_text::TranslateError> {
                        crate::text::to_native(crate::coerce::text(c), loc)
                    }
                    let xr = tr(x, loc).map(|b| {
                        xs.clear();
                        xs.extend_from_slice(&b);
                    });
                    let f = || args.get(cx, 1).as_vector::<Char<'_>>().unwrap().get(i % m);
                    let fr = if per_index {
                        match &fmts[i % m] {
                            Some(_) => Ok(()),
                            None => tr(f(), loc).map(|b| fmts[i % m] = Some(strptime_format(wide, &b))),
                        }
                    } else {
                        tr(f(), loc).map(|b| {
                            if !last.as_ref().is_some_and(|(src, _)| src.as_slice() == &*b) {
                                last = Some((b.to_vec(), strptime_format(wide, &b)));
                            }
                        })
                    };
                    Some((xr, fr))
                }
            };
            let na = match tr {
                None => true,
                Some((Ok(()), Ok(()))) => false,
                Some(_) => {
                    return Err(tz_error(cx, "translating strings with \"bytes\" encoding is not allowed"));
                }
            };
            let mut tm = Tm {
                sec: 0,
                min: 0,
                hour: 0,
                year: NA_INTEGER,
                mon: NA_INTEGER,
                mday: NA_INTEGER,
                yday: NA_INTEGER,
                wday: NA_INTEGER,
                gmtoff: NA_INTEGER as i64,
                isdst: -1,
            };
            let mut psecs = 0.0f64;
            let mut offset = NA_INTEGER;
            let mut invalid = na;
            if !na {
                let mut p = Strptime {
                    tm: &mut tm,
                    psecs: &mut psecs,
                    poffset: &mut offset,
                    wide,
                    loc: crate::text::ctype(loc),
                    warnings: Vec::new(),
                };
                let format = if per_index {
                    fmts[i % m].as_ref().expect("the format of a non-NA element")
                } else {
                    &last.as_ref().expect("the format of a non-NA element").1
                };
                let r = r_strptime(&mut p, &xs, format, &mut chars);
                let warnings = std::mem::take(&mut p.warnings);
                for w in warnings {
                    // (warning() under prepare_reset_tz's context)
                    cx.warning_in_ccode_context(&w)?;
                }
                match r {
                    Ok(ok) => invalid = !ok,
                    Err(StrptimeError(msg)) => return Err(tz_error(cx, &msg)),
                }
            }
            let mut ptm: Option<Tm> = None; // ptm = &tm2 when set
            if !invalid {
                // Solaris sets missing fields to 0
                if tm.mday == 0 {
                    tm.mday = NA_INTEGER;
                }
                if tm.mon == NA_INTEGER || tm.mday == NA_INTEGER || tm.year == NA_INTEGER {
                    glibc_fix(&mut tm, &mut invalid, sess.as_deref_mut());
                }
                tm.isdst = -1;
                if offset != NA_INTEGER {
                    // the offset is known but not the time zone: to
                    // time_t, adjusted, and back
                    // (GNU R's `invalid = true` when mktime0 fails is
                    // overwritten by validate_tm's verdict below)
                    let mut tm2 = tm.clone();
                    let (t0, _) = mktime0(&mut tm2, None);
                    if t0 != -1.0 {
                        // offset = -0800 is Seattle; a failed
                        // localtime0 leaves ptm NULL in GNU R
                        if let Some(t) = localtime0(t0 - offset as f64, sess.as_deref_mut()) {
                            ptm = Some(t);
                        }
                    }
                } else {
                    // wday, yday, isdst set, without adjusting the
                    // structure at DST boundaries
                    let mut tm2 = tm.clone();
                    if is_utc {
                        tm.isdst = 0;
                    }
                    // (mktime may fail, e.g. in the spring-forward gap)
                    if mktime0(&mut tm2, sess.as_deref_mut()).0 != -1.0 {
                        tm.wday = tm2.wday;
                        tm.yday = tm2.yday;
                        // not when the hours or minutes were moved
                        // across a gap (PR#18581)
                        if !is_utc && tm.hour == tm2.hour && tm.min == tm2.min {
                            tm.isdst = tm2.isdst;
                        }
                    }
                }
                invalid = validate_tm(&mut tm) != 0;
            }
            let frac = if invalid { NA_REAL } else { psecs - psecs.floor() };
            let (zone, gmtoff) = if is_utc {
                (zones.id(&tz), 0)
            } else {
                // tm.tm_zone (none: strptime sets none), else
                // R_tzname[tm.tm_isdst] as the conversions left it
                let zone = match sess.as_deref() {
                    Some(s) if !invalid && tm.isdst >= 0 => {
                        let [a, b] = s.tzname();
                        zones.id(if tm.isdst == 0 { a } else { b })
                    }
                    _ => zones.id(b""),
                };
                (zone, if invalid { NA_INTEGER } else { tm.gmtoff as i32 })
            };
            rows.push(LtRow { tm: ptm.unwrap_or(tm), valid: !invalid, frac, zone, gmtoff });
        }
        Ok((tzone, (zones, rows)))
    })?;
    let (zones, rows) = rows;
    let x = args.root(0);
    cx.scope(|cx, s| {
        let ans = s.capture(cx, |cx, o| cx.build(o, |cx| make_lt(cx, &rows, &zones, &tzone)))?;
        // END_MAKElt: the year's names are x's, then recycled when N > n
        let nm = names_of(cx, s, x);
        let year = year_of(cx, s, ans);
        set_names_from(cx, s, year, nm)?;
        if let Some(nm) = nm
            && nn > n
        {
            // STRING_ELT(nm, j % n)
            refuse_altrep(cx, nm, "strptime() of names that are a package ALTREP vector")?;
            let nm3 = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let v = nm.bind(cx).as_vector::<Char<'_>>().unwrap();
                    let mut nm3 = cx.alloc_vector::<Char<'_>>(nn)?;
                    for j in 0..nn {
                        nm3.set(j, v.get(j % n));
                    }
                    Ok(nm3.finish().into())
                })
            })?;
            crate::attrib::set::set_attrib(cx, year, b"names", nm3)?;
        }
        out.set(cx, ans.bind(cx));
        Ok(())
    })
}

/// One element of a "POSIXlt" result: `makelt(tm, ans, i, valid,
/// frac_secs)`'s arguments, and the zone and `gmtoff` stored with it.
struct LtRow {
    tm: Tm,
    valid: bool,
    frac: f64,
    /// the zone name's place in the result's [`Zones`]
    zone: u32,
    gmtoff: i32,
}

/// The zone names of a "POSIXlt" result's rows, each kept once (the rows
/// name a few: the zone and its two `tzname`s), so a row stores its place
/// and [`make_lt`] makes each name's CHARSXP once (GNU R's `mkChar` per
/// row finds the same CHARSXP in its cache each time).
#[derive(Default)]
struct Zones(Vec<Vec<u8>>);

impl Zones {
    /// `z`'s place, added when new.
    fn id(&mut self, z: &[u8]) -> u32 {
        match self.0.iter().position(|n| n.as_slice() == z) {
            Some(k) => k as u32,
            None => {
                self.0.push(z.to_vec());
                (self.0.len() - 1) as u32
            }
        }
    }
}

/// The "POSIXlt" list of `rows` (`makelt` for each, the zone and gmtoff
/// components), then `END_MAKElt`: its names, class `c("POSIXlt",
/// "POSIXt")`, the `tzone` attribute and `balanced = TRUE`. (The year's
/// names, which `END_MAKElt` sets through `setAttrib`, are the caller's.)
// R: datetime.c:makelt, END_MAKElt
fn make_lt<'g>(cx: &'g Cx, rows: &[LtRow], zones: &Zones, tzone: &[Vec<u8>]) -> Result<Ref<'g>, robigo_rtcore::NeedGc> {
    let nn = rows.len();
    // each zone's CHARSXP, made at its first row (no collection runs
    // within this `&Cx`: an allocation that needs one fails instead)
    let mut made: Vec<Option<Char<'g>>> = vec![None; zones.0.len()];
    let mut sec = cx.alloc_vector::<f64>(nn)?;
    let mut ints: Vec<_> = (0..8).map(|_| cx.alloc_vector::<i32>(nn)).collect::<Result<Vec<_>, _>>()?;
    let mut zone = cx.alloc_vector::<Char<'_>>(nn)?;
    let mut gmtoff = cx.alloc_vector::<i32>(nn)?;
    for (i, r) in rows.iter().enumerate() {
        let t = &r.tm;
        if r.valid {
            sec.as_mut_slice()[i] = t.sec as f64 + r.frac;
            for (k, v) in [t.min, t.hour, t.mday, t.mon, t.year, t.wday, t.yday, t.isdst].into_iter().enumerate() {
                ints[k].as_mut_slice()[i] = v;
            }
        } else {
            sec.as_mut_slice()[i] = r.frac;
            for v in ints.iter_mut().take(7) {
                v.as_mut_slice()[i] = NA_INTEGER;
            }
            ints[7].as_mut_slice()[i] = -1; // isdst
        }
        let z = match made[r.zone as usize] {
            Some(z) => z,
            None => {
                let z = cx.mk_char(&zones.0[r.zone as usize], Encoding::Native)?;
                made[r.zone as usize] = Some(z);
                z
            }
        };
        zone.set(i, z);
        gmtoff.as_mut_slice()[i] = r.gmtoff;
    }
    let mut comps: Vec<Ref<'_>> = Vec::with_capacity(11);
    comps.push(sec.finish().into());
    for v in ints {
        comps.push(v.finish().into());
    }
    comps.push(zone.finish().into());
    comps.push(gmtoff.finish().into());
    let mut ans = cx.alloc_vector::<Ref<'_>>(11)?;
    for (i, c) in comps.into_iter().enumerate() {
        ans.set(i, c);
    }
    let mut names = cx.alloc_vector::<Char<'_>>(11)?;
    for (i, nm) in LTNAMES.iter().enumerate() {
        names.set(i, cx.mk_char(nm, Encoding::Native)?);
    }
    let mut class = cx.alloc_vector::<Char<'_>>(2)?;
    class.set(0, cx.mk_char(b"POSIXlt", Encoding::Native)?);
    class.set(1, cx.mk_char(b"POSIXt", Encoding::Native)?);
    let mut tzv = cx.alloc_vector::<Char<'_>>(tzone.len())?;
    for (i, t) in tzone.iter().enumerate() {
        tzv.set(i, cx.mk_char(t, Encoding::Native)?);
    }
    let mut a = Attrs::new();
    a.install(Attr { tag: cx.sym(RSym::Names), value: names.finish().into() });
    a.set_class(cx.sym(RSym::Class), Some(class.finish().into())); // classgets
    a.install(Attr { tag: cx.install(b"tzone")?, value: tzv.finish().into() });
    a.install(Attr { tag: cx.install(b"balanced")?, value: cx.logical_value(1) });
    a.apply(cx, &mut ans)?;
    Ok(ans.finish().into())
}

/// `valid_POSIXlt(x, nm)`'s checks, and the components coerced as it
/// coerces them (`sec` to double, the next ones to integer). When `mutate`
/// is true (for `balancePOSIXlt`/`unCfillPOSIXlt`), writes the coerced
/// components back into `x` via `SET_VECTOR_ELT` as GNU R does.
// R: datetime.c:valid_POSIXlt
fn valid_posixlt<'s>(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'s>,
    x: Root<'_>,
    nm: usize,
    mutate: bool,
) -> RResult<Vec<Root<'s>>> {
    // LENGTH(x): of anything but a vector, the bytes where a vector keeps
    // its length (a pointer, here) read as one too long (R_BadLongVector)
    if !matches!(
        x.bind(cx).sexptype(),
        NILSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | VECSXP | EXPRSXP | RAWSXP | CHARSXP
    ) {
        return Err(cx.error("long vectors not supported yet: datetime.c:1066"));
    }
    refuse_altrep(cx, x, "a package ALTREP \"POSIXlt\" list")?;
    if x.bind(cx).sexptype() == VECSXP && x.bind(cx).len().unwrap_or(0) >= 9 {
        // LENGTH(nms)
        if let Some(nms) = crate::attrib::names(x.bind(cx))
            && nms.needs_rooted_altrep()
        {
            return Err(not_yet(cx, None, "a \"POSIXlt\" list whose names are a package ALTREP vector"));
        }
    }
    let xv = x.bind(cx);
    let n_comp = xv.len().unwrap_or(0);
    let n_check = n_comp.min(nm);
    if xv.sexptype() != VECSXP || n_comp < 9 {
        return Err(cx.error("a valid \"POSIXlt\" object is a list of at least 9 elements"));
    }
    let nms = crate::attrib::names(xv).and_then(|v| v.as_vector::<Char<'_>>());
    if nms.map_or(0, |v| v.len()) < 9 {
        return Err(cx.error("a valid \"POSIXlt\" object has names"));
    }
    let nms = nms.unwrap();
    for (i, want) in LTNAMES.iter().enumerate().take(n_check) {
        let got = nms.get(i).bytes();
        if got != *want {
            let msg = format!(
                "a valid \"POSIXlt\" object has element {} with name '{}' which should be '{}'",
                i + 1,
                String::from_utf8_lossy(got),
                String::from_utf8_lossy(want)
            );
            return Err(cx.error(&msg));
        }
    }
    let elts = xv.as_vector::<Ref<'_>>().unwrap();
    for (i, nm) in LTNAMES.iter().enumerate().take(9.min(nm)) {
        if !matches!(elts.get(i).sexptype(), INTSXP | REALSXP) {
            let msg = format!("a valid \"POSIXlt\" object has a numeric element {}", String::from_utf8_lossy(nm));
            return Err(cx.error(&msg));
        }
    }
    let mut comps = Vec::with_capacity(n_check);
    for i in 0..n_check {
        let c = {
            let e = x.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i);
            s.root(cx, e)
        };
        let c = if i == 9 {
            c
        } else {
            let coerced = s.capture(cx, |cx, o| {
                crate::coerce::vector::coerce_vector(cx, c, if i == 0 { REALSXP } else { INTSXP }, o)
            })?;
            if mutate {
                cx.set_vector_elt_shared(x, i, coerced)?;
            }
            coerced
        };
        comps.push(c);
    }
    if n_check >= 10 && comps[9].bind(cx).sexptype() != STRSXP {
        return Err(cx.error("a valid \"POSIXlt\" object has a character element zone"));
    }
    if n_check >= 11 {
        let g = x.bind(cx).as_vector::<Ref<'_>>().unwrap().get(10);
        if !matches!(g.sexptype(), INTSXP | REALSXP) {
            return Err(cx.error("a valid \"POSIXlt\" object has a numeric element gmtoff"));
        }
    }
    if let Some(tz) = crate::attrib::get_value(x.bind(cx), b"tzone") {
        if tz.sexptype() == STRSXP && tz.needs_rooted_altrep() {
            return Err(not_yet(cx, None, "a \"POSIXlt\" list whose 'tzone' is a package ALTREP vector"));
        }
        if tz.sexptype() != STRSXP {
            return Err(cx.error("invalid 'attr(x, \"tzone\")'"));
        }
        let l = tz.len().unwrap_or(0);
        if l != 1 && l != 3 {
            return Err(cx.error("attr(x, \"tzone\") should have length 1 or 3"));
        }
    }
    Ok(comps)
}

/// `XLENGTH(VECTOR_ELT(x, i))` of a "POSIXlt" component: robigo's "not
/// implemented" error for a package ALTREP one (its Length method, and the
/// reads of its elements after).
fn comp_xlength(cx: &mut Cx, call: Option<Root<'_>>, c: Root<'_>, what: &str) -> RResult<usize> {
    if c.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, call, &format!("{what} of a \"POSIXlt\" list with a package ALTREP component")));
    }
    Ok(crate::coerce::xlength(c.bind(cx)))
}

/// `.Internal(as.POSIXct(x, tz))`: a "POSIXlt" list as seconds since the
/// epoch, of class "POSIXct".
// R: datetime.c:do_asPOSIXct
pub fn do_as_posixct(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("as.POSIXct", true).check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let comps = valid_posixlt(cx, s, args.root(0), 9, false)?;
        let (tz, is_utc) = get_tz(cx, args.root(1))?;
        set_tz_check(cx, is_utc)?;
        let mut nlen = [0usize; 9];
        let mut n = 0;
        for i in (0..6).chain([8]) {
            nlen[i] = comp_xlength(cx, None, comps[i], "as.POSIXct()")?;
            n = n.max(nlen[i]);
        }
        if n > 0 {
            for i in (0..6).chain([8]) {
                if nlen[i] == 0 {
                    let msg = format!("zero-length component [[{}]] in non-empty \"POSIXlt\" structure", i + 1);
                    return Err(tz_error(cx, &msg));
                }
            }
        }
        let ans = in_tz(cx, &tz, is_utc, "as.POSIXct()", |cx, mut sess| {
            let cx: &Cx = cx;
            let mut ans = Vec::with_capacity(n);
            // the components' data, read once (valid_posixlt coerced them;
            // nothing in the loop allocates or runs R code). Use Vector::get
            // so unexpanded ALTREP components (e.g. CompactIntseq) work without
            // materializing.
            let secs_of = match comps[0].bind(cx).view() {
                View::Real(v) => v,
                _ => unreachable!("coerced"),
            };
            // the integer components mktime reads, with their positions
            // (wday and yday, 6 and 7, it ignores)
            let int_of = |k: usize| match comps[k].bind(cx).view() {
                View::Int(v) => (v, k),
                _ => unreachable!("coerced"),
            };
            let [min_of, hour_of, mday_of, mon_of, year_of, isdst_of] = [1, 2, 3, 4, 5, 8].map(int_of);
            for i in 0..n {
                // element i % nlen[k] (no division for a full-length one)
                let at = |k: usize| if nlen[k] == n { i } else { i % nlen[k] };
                let int = |(v, k): (robigo_rtcore::Vector<'_, i32>, usize)| v.get(at(k));
                let secs = secs_of.get(at(0));
                let fsecs = secs.floor();
                let mut tm = Tm {
                    // avoid (int) NAN
                    sec: if secs.is_finite() { c_int(fsecs) } else { NA_INTEGER },
                    min: int(min_of),
                    hour: int(hour_of),
                    mday: int(mday_of),
                    mon: int(mon_of),
                    year: int(year_of),
                    // mktime ignores tm.tm_wday and tm.tm_yday
                    isdst: if is_utc { 0 } else { int(isdst_of) },
                    ..Tm::default()
                };
                let v = if !secs.is_finite() {
                    secs
                } else if [tm.min, tm.hour, tm.mday, tm.mon, tm.year].contains(&NA_INTEGER) {
                    NA_REAL
                } else {
                    // MKTIME_SETS_ERRNO: -1 is an error only with errno set
                    let (tmp, errno) = mktime0(&mut tm, sess.as_deref_mut());
                    if tmp == -1.0 && errno { NA_REAL } else { tmp + (secs - fsecs) }
                };
                ans.push(v);
            }
            Ok(ans)
        })?;
        // names() and class()
        let v = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&ans)?.finish().into())))?;
        let nm = names_of(cx, s, comps[5]);
        set_names_from(cx, s, v, nm)?;
        set_class_of(cx, s, v, &[b"POSIXct", b"POSIXt"])?;
        out.set(cx, v.bind(cx));
        Ok(())
    })
}

/// `coerceVector(x, REALSXP)`, its warnings given (a double vector is
/// itself, a package ALTREP one included).
fn coerce_real<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, x: Root<'_>) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, x, REALSXP, o))
}

/// `XLENGTH(x)` and `REAL(x)` of [`coerce_real`]'s double vector, as plain
/// doubles: robigo's "not implemented" error for a package ALTREP one
/// (whose Length method GNU R runs here).
fn reals(cx: &mut Cx, call: Option<Root<'_>>, x: Root<'_>, what: &str) -> RResult<Vec<f64>> {
    if x.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, call, &format!("{what} of a package ALTREP vector")));
    }
    let v = x.bind(cx).as_vector::<f64>().unwrap();
    Ok(match v.dataptr_or_null() {
        Some(sl) => sl.to_vec(),
        None => (0..v.len()).map(|i| v.get(i)).collect(),
    })
}

/// `.Internal(as.POSIXlt(x, tz))`: seconds since the epoch as a "POSIXlt"
/// list, in UTC (`gmtime_r`) or, for any other zone, the C library's
/// `localtime_r` with `TZ` set to it.
// R: datetime.c:do_asPOSIXlt
pub fn do_as_posixlt(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("as.POSIXlt", true).check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let x = coerce_real(cx, s, args.root(0))?;
        // GET_tz_CHECK_n_TZONE
        let (tz, is_utc) = get_tz(cx, args.root(1))?;
        set_tz_check(cx, is_utc)?;
        let (tzone, rows) = in_tz(cx, &tz, is_utc, "as.POSIXlt()", |cx, mut sess| {
            let xs = reals(cx, None, x, "as.POSIXlt()")?;
            // SET_TZONE: now, in case the conversions change it
            let tzone: Vec<Vec<u8>> = match sess.as_deref() {
                None => vec![tz.clone()],
                Some(s) => {
                    let [a, b] = s.tzname();
                    vec![tz.clone(), a.to_vec(), b.to_vec()]
                }
            };
            let mut zones = Zones::default();
            let rows: Vec<LtRow> = xs
                .iter()
                .map(|&d| {
                    let ptm = if d.is_finite() { localtime0(d, sess.as_deref_mut()) } else { None };
                    let valid = ptm.is_some();
                    let frac = if valid { d - d.floor() } else { d };
                    let tm = ptm.unwrap_or_default();
                    let (zone, gmtoff) = if is_utc {
                        (zones.id(&tz), 0)
                    } else {
                        // R_tzname[tm_isdst] as this conversion left it (glibc's
                        // localtime_r sets tzname for the time converted); or
                        // ptm->tm_zone, which POSIX does not specify
                        let zone = match sess.as_deref() {
                            Some(s) if valid && tm.isdst >= 0 => {
                                let [a, b] = s.tzname();
                                zones.id(if tm.isdst == 0 { a } else { b })
                            }
                            _ => zones.id(b""),
                        };
                        (zone, if valid { tm.gmtoff as i32 } else { NA_INTEGER })
                    };
                    LtRow { tm, valid, frac, zone, gmtoff }
                })
                .collect();
            Ok((tzone, (zones, rows)))
        })?;
        let (zones, rows) = rows;
        let ans = s.capture(cx, |cx, o| cx.build(o, |cx| make_lt(cx, &rows, &zones, &tzone)))?;
        let (nm, year) = (names_of(cx, s, x), year_of(cx, s, ans));
        set_names_from(cx, s, year, nm)?;
        out.set(cx, ans.bind(cx));
        Ok(())
    })
}

/// `.Internal(Date2POSIXlt(x, tz))`: days since the epoch as a "POSIXlt"
/// list at midnight UTC, its zone `tz` ("" is "UTC").
// R: datetime.c:do_D2POSIXlt
pub fn do_d2posixlt(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("Date2POSIXlt", true).check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let x = coerce_real(cx, s, args.root(0))?;
        if args.get(cx, 1).sexptype() == STRSXP {
            refuse_altrep(cx, args.root(1), "Date2POSIXlt() of a package ALTREP 'tz'")?;
        }
        let stz = args.get(cx, 1);
        let tz: Vec<u8> = match stz.as_vector::<Char<'_>>() {
            Some(v) if v.len() == 1 => v.get(0).bytes().to_vec(),
            _ => return Err(cx.error("invalid 'tz' value")),
        };
        let tz = if tz.is_empty() { b"UTC".to_vec() } else { tz };
        let xs = reals(cx, Some(call), x, "Date2POSIXlt()")?;
        let rows: Vec<LtRow> = xs
            .iter()
            .map(|&x_i| {
                let mut tm = Tm::default();
                let mut valid = x_i.is_finite();
                if valid {
                    // every 400 years is exactly 146097 days long and the
                    // pattern is repeated
                    let rounds = (x_i.floor() / 146097.0).floor();
                    let mut day = c_int(x_i.floor() - 146097.0 * rounds);
                    // weekday: 1970-01-01 was a Thursday
                    tm.wday = ((day % 7) + 4) % 7;
                    if tm.wday < 0 {
                        tm.wday += 7;
                    }
                    // year & day within year
                    let mut y: i32 = 1970;
                    if day >= 0 {
                        loop {
                            let tmp = days_in_year(y);
                            if day < tmp {
                                break;
                            }
                            day -= tmp;
                            y += 1;
                        }
                    } else {
                        while day < 0 {
                            y -= 1;
                            day += days_in_year(y);
                        }
                    }
                    // Avoid overflows
                    let year0 = (y - 1900) as f64 + rounds * 400.0;
                    if year0 > i32::MAX as f64 || year0 < i32::MIN as f64 {
                        valid = false;
                    } else {
                        let y = year0 as i32;
                        tm.year = y;
                        tm.yday = day;
                        // month within year
                        let mut mon = 0;
                        loop {
                            let tmp = days_in_month(mon, y);
                            if day < tmp {
                                break;
                            }
                            day -= tmp;
                            mon += 1;
                        }
                        tm.mon = mon;
                        tm.mday = day + 1;
                        tm.isdst = 0; // no dst in GMT
                    }
                }
                LtRow { tm, valid, frac: if valid { 0.0 } else { x_i }, zone: 0, gmtoff: 0 }
            })
            .collect();
        let ans = s.capture(cx, |cx, o| {
            cx.build(o, |cx| make_lt(cx, &rows, &Zones(vec![tz.clone()]), std::slice::from_ref(&tz)))
        })?;
        let (nm, year) = (names_of(cx, s, x), year_of(cx, s, ans));
        set_names_from(cx, s, year, nm)?;
        out.set(cx, ans.bind(cx));
        Ok(())
    })
}

/// `.Internal(POSIXlt2Date(x))`: a "POSIXlt" list as days since the epoch,
/// of class "Date".
// R: datetime.c:do_POSIXlt2D
pub fn do_posixlt2d(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("POSIXlt2Date", true).check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let comps = valid_posixlt(cx, s, args.root(0), 6, false)?;
        let mut nlen = [0usize; 9];
        let mut n = 0;
        for i in 0..6 {
            nlen[i] = comp_xlength(cx, Some(call), comps[i], "POSIXlt2Date()")?;
            n = n.max(nlen[i]);
        }
        // isdst, not coerced (valid_POSIXlt(x, 6) checked it is numeric)
        let isdst = {
            let e = args.get(cx, 0).as_vector::<Ref<'_>>().unwrap().get(8);
            s.root(cx, e)
        };
        nlen[8] = comp_xlength(cx, Some(call), isdst, "POSIXlt2Date()")?;
        n = n.max(nlen[8]);
        if n > 0 {
            for i in (0..6).chain([8]) {
                if nlen[i] == 0 {
                    let msg = format!("zero-length component [[{}]] in non-empty \"POSIXlt\" structure", i + 1);
                    return Err(cx.error(&msg));
                }
            }
        }
        let mut ans = Vec::with_capacity(n);
        for i in 0..n {
            let real = |cx: &Cx, k: usize| match comps[k].bind(cx).view() {
                View::Real(v) => v.get(i % nlen[k]),
                _ => unreachable!("coerced"),
            };
            let int = |cx: &Cx, k: usize| match comps[k].bind(cx).view() {
                View::Int(v) => v.get(i % nlen[k]),
                _ => unreachable!("coerced"),
            };
            // need to treat {sec, min, hour} in the out-of-range case
            // (where the fixup may change the day, month, ...)
            let secs = real(cx, 0);
            let fsecs = secs.floor();
            let mut tm = Tm {
                // avoid (int) NAN
                sec: if secs.is_finite() { c_int(fsecs) } else { NA_INTEGER },
                min: int(cx, 1),
                hour: int(cx, 2),
                mday: int(cx, 3),
                mon: int(cx, 4),
                year: int(cx, 5),
                isdst: 0,
                ..Tm::default()
            };
            let v = if !secs.is_finite() {
                secs
            } else if [tm.min, tm.hour, tm.mday, tm.mon, tm.year].contains(&NA_INTEGER) {
                NA_REAL
            } else if validate_tm(&mut tm) < 0 {
                NA_REAL
            } else {
                mkdate00(&mut tm)
            };
            ans.push(v);
        }
        let v = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&ans)?.finish().into())))?;
        let nm = names_of(cx, s, comps[5]);
        set_names_from(cx, s, v, nm)?;
        set_class_of(cx, s, v, &[b"Date"])?;
        out.set(cx, v.bind(cx));
        Ok(())
    })
}

/// `likely_strftime_overflow(tm)`: a year (1900 + tm_year) that does not
/// fit an int, where glibc's strftime overflows.
// R: datetime.c:likely_strftime_overflow
fn likely_strftime_overflow(tm: &Tm) -> bool {
    // (SIZEOF_INT <= 4: the exact limits)
    let year = 1900.0 + tm.year as f64;
    year > i32::MAX as f64 || year < i32::MIN as f64
}

/// `"%0*.*f"` of `s` with width `w` and `p` decimals, as C's printf.
fn c_fixed(s: f64, w: usize, p: usize) -> Vec<u8> {
    format!("{s:0w$.p$}").into_bytes()
}

/// The format of element `i` with datetime.c's `%OS` handling: the first
/// `%OS<d>` (or `%OS`, `digits` decimals) as the seconds with that many
/// decimals, truncated (at most 6); none is `%S`.
// R: datetime.c:do_formatPOSIXlt
fn os_format(q: &[u8], tm: &Tm, secs: f64, fsecs: f64, digits: i32, ns0: &mut i32) -> Vec<u8> {
    let Some(at) = q.windows(3).position(|w| w == b"%OS") else {
        return q.to_vec();
    };
    let mut buf2 = q[..at].to_vec();
    let next = q.get(at + 3).copied().unwrap_or(0);
    let (mut ns, nused) = if next.is_ascii_digit() {
        ((next - b'0') as i32, 4)
    } else {
        if *ns0 == -1 {
            *ns0 = if digits == NA_INTEGER { 0 } else { digits };
        }
        (*ns0, 3)
    };
    if ns > 6 {
        ns = 6;
    }
    if ns > 0 {
        // truncate to avoid nuisances such as PR#14579
        let t = 10f64.powi(ns);
        let s = tm.sec as f64 + (secs - fsecs);
        let s = c_int(s * t) as f64 / t;
        buf2.extend_from_slice(&c_fixed(s, ns as usize + 3, ns as usize));
    } else {
        buf2.extend_from_slice(b"%S");
    }
    buf2.extend_from_slice(q.get(at + nused..).unwrap_or(&[]));
    buf2
}

/// `.Internal(format.POSIXlt(x, format, usetz, digits))`: each date-time
/// of the "POSIXlt" list as the C library's `strftime` formats it in the
/// isolate's `LC_TIME` (with datetime.c's `%OS<n>`), the zone appended for
/// `usetz`; recycled to the longer of `x` and `format`.
// R: datetime.c:do_formatPOSIXlt
pub fn do_format_posixlt(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("format.POSIXlt", true).check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let x = args.root(0);
        let comps = valid_posixlt(cx, s, x, 11, false)?;
        let sformat = args.root(1);
        if sformat.bind(cx).sexptype() == STRSXP {
            // XLENGTH(sformat)
            refuse_altrep(cx, sformat, "format.POSIXlt() of a package ALTREP 'format'")?;
        }
        if sformat.bind(cx).sexptype() != STRSXP || sformat.bind(cx).len() == Some(0) {
            return Err(cx.error("invalid 'format' argument"));
        }
        let m = sformat.bind(cx).len().unwrap_or(0);
        let use_tz = crate::util::as_logical(cx, args.get(cx, 2));
        if use_tz == NA_INTEGER {
            return Err(cx.error("invalid 'usetz' argument"));
        }
        // (checked for NA below)
        let digits = crate::coerce::vector::as_integer_warn(cx, args.root(3))?;
        let tz: Option<Vec<Vec<u8>>> = crate::attrib::get_value(x.bind(cx), b"tzone").map(|t| {
            let v = t.as_vector::<Char<'_>>().unwrap();
            (0..v.len()).map(|i| v.get(i).bytes().to_vec()).collect()
        });
        // (valid_POSIXlt checked the tzone attribute is a character vector)
        // translateChar(STRING_ELT(sformat, i)), read where GNU R reads it
        let loc = cx.locale();
        let tr_format = |cx: &Cx, i: usize| -> Result<Vec<u8>, String> {
            let f = sformat.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
            crate::text::to_native(crate::coerce::text(f), loc).map(|b| b.into_owned()).map_err(|e| e.to_string())
        };
        // prepare_reset_tz: errors from here on have no call. If the format
        // includes %Z or %z we need to try to set TZ
        let mut need_tz = false;
        if tz.as_ref().is_some_and(|t| t.first().is_some_and(|t1| !t1.is_empty())) {
            for i in 0..m {
                let p = match tr_format(cx, i) {
                    Ok(p) => p,
                    Err(msg) => return Err(tz_error(cx, &msg)),
                };
                if p.windows(2).any(|w| w == b"%Z" || w == b"%z") {
                    need_tz = true;
                    break;
                }
            }
        }
        if need_tz {
            set_tz_check(cx, false)?;
        }
        // the longest component
        let n_comp = x.bind(cx).len().unwrap_or(0);
        let nn = n_comp.min(11);
        let mut nlen = [0usize; 11];
        let mut n = 0;
        for (i, &c) in comps.iter().enumerate().take(nn) {
            nlen[i] = comp_xlength(cx, None, c, "format.POSIXlt()")?;
            n = n.max(nlen[i]);
        }
        if n > 0 {
            for (i, &l) in nlen.iter().enumerate().take(nn) {
                if l == 0 {
                    let msg = format!("zero-length component [[{}]] in non-empty \"POSIXlt\" structure", i + 1);
                    return Err(tz_error(cx, &msg));
                }
            }
        }
        let nn_out = if n > 0 { m.max(n) } else { 0 };
        let have_zone = n_comp >= 11;
        // the isolate's LC_TIME, before the time zone holds the environment
        let lc_name = cx.locale_name(clib::category::LC_TIME);
        let Some(lc) = clib::LcTime::new(&lc_name) else {
            let msg = format!(
                "format.POSIXlt() in the LC_TIME locale '{}', which the C library lacks",
                String::from_utf8_lossy(&lc_name)
            );
            return Err(not_yet(cx, Some(call), &msg));
        };
        // (a row: the element's string, or NA)
        enum Cell {
            Na,
            Text(Vec<u8>),
        }
        enum Stop {
            Overflow,
            Untranslatable(String),
        }
        let tz1 = tz.as_ref().and_then(|t| t.first().cloned()).unwrap_or_default();
        let cells = in_tz(cx, &tz1, !need_tz, "format.POSIXlt()", |cx, mut sess| {
            let converted = {
                let cx: &Cx = cx;
                let real = |k: usize, i: usize| match comps[k].bind(cx).view() {
                    View::Real(v) => v.get(i % nlen[k]),
                    _ => unreachable!("coerced"),
                };
                let int = |k: usize, i: usize| match comps[k].bind(cx).view() {
                    View::Int(v) => v.get(i % nlen[k]),
                    _ => unreachable!("coerced"),
                };
                let zone_of = |i: usize| -> Vec<u8> {
                    comps[9].bind(cx).as_vector::<Char<'_>>().unwrap().get(i % nlen[9]).bytes().to_vec()
                };
                let mut ns0 = -1;
                let mut cells = Vec::with_capacity(nn_out);
                let mut stop = None;
                // (memset once: tm_gmtoff stays 0 without a gmtoff component)
                let mut gmtoff_prev: i64 = 0;
                for i in 0..nn_out {
                    let secs = real(0, i);
                    let fsecs = secs.floor();
                    let mut tm = Tm {
                        // avoid (int) NAN
                        sec: if secs.is_finite() && fsecs >= i32::MIN as f64 && fsecs <= i32::MAX as f64 {
                            fsecs as i32
                        } else {
                            NA_INTEGER
                        },
                        min: int(1, i),
                        hour: int(2, i),
                        mday: int(3, i),
                        mon: int(4, i),
                        year: int(5, i),
                        wday: int(6, i),
                        yday: int(7, i),
                        isdst: int(8, i),
                        gmtoff: gmtoff_prev,
                    };
                    // strncpy(tm_zone, CHAR(zone), 19)
                    let tm_zone: Option<Vec<u8>> = have_zone.then(|| {
                        let z = zone_of(i);
                        z[..z.len().min(19)].to_vec()
                    });
                    let cell = if !secs.is_finite() {
                        if robigo_text::is_na(secs) {
                            Cell::Na
                        } else if secs.is_nan() {
                            Cell::Text(b"NaN".to_vec())
                        } else if secs > 0.0 {
                            Cell::Text(b"Inf".to_vec())
                        } else {
                            Cell::Text(b"-Inf".to_vec())
                        }
                    } else if [tm.min, tm.hour, tm.mday, tm.mon, tm.year].contains(&NA_INTEGER) {
                        Cell::Na
                    } else if validate_tm(&mut tm) < 0 || likely_strftime_overflow(&tm) {
                        Cell::Na
                    } else {
                        let q = match tr_format(cx, i % m) {
                            Ok(q) => q,
                            Err(msg) => {
                                stop = Some(Stop::Untranslatable(msg));
                                break;
                            }
                        };
                        let buf2 = os_format(&q, &tm, secs, fsecs, digits, &mut ns0);
                        let mut mktime_first = false;
                        if have_zone {
                            // (so not in UTC; coerced above)
                            let tmp = int(10, i);
                            if tmp == NA_INTEGER && buf2.windows(2).any(|w| w == b"%z") {
                                // at least on glibc mktime corrects it
                                mktime_first = true;
                            } else {
                                tm.gmtoff = tmp as i64;
                            }
                        }
                        gmtoff_prev = tm.gmtoff;
                        let r = match sess.as_deref_mut() {
                            Some(s) => s.strftime(&buf2, &tm, tm_zone.as_deref(), mktime_first, &lc),
                            None => clib::strftime(&buf2, &tm, tm_zone.as_deref(), mktime_first, &lc),
                        };
                        if r.zero && !matches!(&buf2[..], b"%Z" | b"%z" | b"%P" | b"%p") {
                            stop = Some(Stop::Overflow);
                            break;
                        }
                        let mut buff = r.bytes;
                        if use_tz != 0 {
                            if have_zone {
                                let p = zone_of(i);
                                if !p.is_empty() {
                                    buff.push(b' ');
                                    buff.extend_from_slice(&p);
                                }
                            } else if let Some(t) = &tz {
                                let ii = if t.len() == 3 {
                                    if tm.isdst > 0 {
                                        2
                                    } else if tm.isdst == 0 {
                                        1
                                    } else {
                                        0 // the base time zone name
                                    }
                                } else {
                                    0
                                };
                                let p = &t[ii];
                                if !p.is_empty() {
                                    buff.push(b' ');
                                    buff.extend_from_slice(p);
                                }
                            }
                        }
                        Cell::Text(buff)
                    };
                    cells.push(cell);
                }
                match stop {
                    Some(e) => Err(e),
                    None => Ok(cells),
                }
            };
            drop(lc);
            // (raised in the zone, before reset_tz, as GNU R raises them)
            let cells = match converted {
                Ok(v) => v,
                Err(Stop::Overflow) => return Err(tz_error(cx, "output string exceeded 2048 bytes")),
                Err(Stop::Untranslatable(m)) => return Err(tz_error(cx, &m)),
            };
            Ok(cells)
        })?;
        let ans = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut ans = cx.alloc_vector::<Char<'_>>(cells.len())?;
                for (i, c) in cells.iter().enumerate() {
                    match c {
                        Cell::Na => ans.set(i, cx.na_string()),
                        Cell::Text(b) => ans.set(i, cx.mk_char(b, Encoding::Native)?),
                    }
                }
                Ok(ans.finish().into())
            })
        })?;
        // the year's names (length nlen[5]) padded to n, then recycled to N
        if let Some(nm) = names_of(cx, s, comps[5]) {
            refuse_altrep(cx, nm, "format.POSIXlt() of year names that are a package ALTREP vector")?;
            let nm3 = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let v = nm.bind(cx).as_vector::<Char<'_>>().unwrap();
                    let mut nm3 = cx.alloc_vector::<Char<'_>>(nn_out)?;
                    for j in 0..nn_out {
                        // xlengthgets(nm, n): NA past its end
                        let k = j % n;
                        nm3.set(j, if k < v.len() { v.get(k) } else { cx.na_string() });
                    }
                    Ok(nm3.finish().into())
                })
            })?;
            crate::attrib::set::set_attrib(cx, ans, b"names", nm3)?;
        }
        out.set(cx, ans.bind(cx));
        Ok(())
    })
}

/// `.Internal(balancePOSIXlt(x, fill.only, classed))` (`OP = 0`) and
/// `.Primitive("unCfillPOSIXlt")(x)` (`OP = 1`).
// R: datetime.c:do_balancePOSIXlt, balancePOSIXlt
pub fn do_balance_posixlt<const OP: u8>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    if OP == 1 {
        crate::row!("unCfillPOSIXlt").check_arity(cx, call, args)?;
    } else {
        crate::row!("balancePOSIXlt", true).check_arity(cx, call, args)?;
    }
    let (fill_only, do_class) = if OP == 1 {
        (true, false)
    } else {
        let f = crate::util::as_logical(cx, args.get(cx, 1));
        if f == NA_INTEGER {
            return Err(cx.error("invalid 'fill.only' argument"));
        }
        let c = crate::util::as_logical(cx, args.get(cx, 2));
        if c == NA_INTEGER {
            return Err(cx.error("invalid 'classed' argument"));
        }
        (f != 0, c != 0)
    };
    cx.scope(|cx, s| {
        let x = args.root(0);
        let bal_val = crate::attrib::get_value(x.bind(cx), b"balanced").and_then(|v| {
            if v.sexptype() == LGLSXP && v.len() == Some(1) {
                Some(v.as_vector::<robigo_rtcore::Lgl>().unwrap().get(0).0)
            } else {
                None
            }
        });
        if bal_val == Some(1) || (fill_only && bal_val == Some(NA_INTEGER)) {
            if !do_class {
                let dup = s.capture(cx, |cx, o| cx.duplicate(x, o))?;
                let nil = s.root(cx, cx.nil());
                crate::attrib::set::set_attrib(cx, dup, b"class", nil)?;
                out.set(cx, dup.bind(cx));
            } else {
                out.set(cx, x.bind(cx));
            }
            return Ok(());
        }

        let comps = valid_posixlt(cx, s, x, 11, true)?;
        let n_comp = x.bind(cx).len().unwrap_or(0);
        let mut nlen = Vec::with_capacity(n_comp);
        let mut n = 0usize;
        for i in 0..n_comp {
            let elem = if i < comps.len() {
                comps[i]
            } else {
                let e = x.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i);
                s.root(cx, e)
            };
            let len_i = comp_xlength(cx, Some(call), elem, "balancePOSIXlt()")?;
            n = n.max(len_i);
            nlen.push(len_i);
        }
        let need_fill = nlen.iter().any(|&l| l != n);

        if fill_only && !need_fill {
            let dup = s.capture(cx, |cx, o| cx.duplicate(x, o))?;
            let filled = s.root(cx, cx.logical_value(NA_INTEGER));
            crate::attrib::set::set_attrib(cx, dup, b"balanced", filled)?;
            if !do_class {
                let nil = s.root(cx, cx.nil());
                crate::attrib::set::set_attrib(cx, dup, b"class", nil)?;
            }
            out.set(cx, dup.bind(cx));
            return Ok(());
        }

        if !crate::attrib::inherits(x.bind(cx), b"POSIXlt") {
            return Err(cx.error("'x' is not a \"POSIXlt\""));
        }
        if n > 0 {
            for (i, &li) in nlen.iter().enumerate() {
                if li == 0 {
                    return Err(
                        cx.error(&format!("zero-length component [[{}]] in non-empty \"POSIXlt\" structure", i + 1))
                    );
                }
            }
        }

        let nm = names_of(cx, s, comps[5]).filter(|r| r.bind(cx).sexptype() == STRSXP);
        let set_nm = (nlen[5] < n || !fill_only) && nm.is_some();

        if fill_only {
            let dup = s.capture(cx, |cx, o| cx.duplicate(x, o))?;
            if nlen[0] != n {
                let ni = nlen[0];
                let v = s.capture(cx, |cx, o| cx.build(o, |cx| crate::seq::xlengthgets(cx, comps[0].bind(cx), n)))?;
                {
                    let mut u = cx.owned_mut::<f64>(v)?;
                    let dst = u.as_mut_slice();
                    for ii in ni..n {
                        dst[ii] = dst[ii % ni];
                    }
                }
                cx.set_vector_elt_shared(dup, 0, v)?;
            }
            for i in 1..9 {
                let ni = nlen[i];
                if ni != n {
                    let v =
                        s.capture(cx, |cx, o| cx.build(o, |cx| crate::seq::xlengthgets(cx, comps[i].bind(cx), n)))?;
                    {
                        let mut u = cx.owned_mut::<i32>(v)?;
                        let dst = u.as_mut_slice();
                        for ii in ni..n {
                            dst[ii] = dst[ii % ni];
                        }
                    }
                    cx.set_vector_elt_shared(dup, i, v)?;
                }
                if i == 5 && set_nm {
                    let yr = s.root(cx, dup.bind(cx).as_vector::<Ref<'_>>().unwrap().get(5));
                    let nm_root = nm.unwrap();
                    let nm_rec = s.capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let sv = nm_root.bind(cx).as_vector::<Char<'_>>().unwrap();
                            let n_nm = sv.len();
                            let mut out_nm = cx.alloc_vector::<Char<'_>>(n)?;
                            for ii in 0..n {
                                out_nm.set(ii, if n_nm > 0 { sv.get(ii % n_nm) } else { cx.na_string() });
                            }
                            Ok(out_nm.finish().into())
                        })
                    })?;
                    crate::attrib::set::set_attrib(cx, yr, b"names", nm_rec)?;
                }
            }
            if n_comp >= 10 && nlen[9] != n {
                let ni = nlen[9];
                let v = s.capture(cx, |cx, o| cx.build(o, |cx| crate::seq::xlengthgets(cx, comps[9].bind(cx), n)))?;
                for ii in ni..n {
                    let src = s.root(cx, comps[9].bind(cx).as_vector::<Char<'_>>().unwrap().get(ii % ni).as_ref());
                    cx.owned_list(v)?.set(ii, src);
                }
                cx.set_vector_elt_shared(dup, 9, v)?;
            }
            if n_comp >= 11 && nlen[10] != n {
                let ni = nlen[10];
                let v = s.capture(cx, |cx, o| cx.build(o, |cx| crate::seq::xlengthgets(cx, comps[10].bind(cx), n)))?;
                {
                    let mut u = cx.owned_mut::<i32>(v)?;
                    let dst = u.as_mut_slice();
                    for ii in ni..n {
                        dst[ii] = dst[ii % ni];
                    }
                }
                cx.set_vector_elt_shared(dup, 10, v)?;
            }
            if !do_class {
                let nil = s.root(cx, cx.nil());
                crate::attrib::set::set_attrib(cx, dup, b"class", nil)?;
            }
            let filled = s.root(cx, cx.logical_value(NA_INTEGER));
            crate::attrib::set::set_attrib(cx, dup, b"balanced", filled)?;
            out.set(cx, dup.bind(cx));
            return Ok(());
        }

        let have_10 = n_comp >= 10;
        let have_11 = n_comp >= 11;
        let mut sec_out = Vec::with_capacity(n);
        let mut int_out: [Vec<i32>; 8] = std::array::from_fn(|_| Vec::with_capacity(n));
        let mut zone_out: Vec<Vec<u8>> = if have_10 { Vec::with_capacity(n) } else { Vec::new() };
        let mut gmtoff_out: Vec<i32> = if have_11 { Vec::with_capacity(n) } else { Vec::new() };

        {
            let sec_in = comps[0].bind(cx).as_vector::<f64>().unwrap();
            let int_in: [robigo_rtcore::Vector<'_, i32>; 8] =
                std::array::from_fn(|k| comps[k + 1].bind(cx).as_vector::<i32>().unwrap());
            let zone_in = if have_10 { Some(comps[9].bind(cx).as_vector::<Char<'_>>().unwrap()) } else { None };
            let gmtoff_in = if have_11 { Some(comps[10].bind(cx).as_vector::<i32>().unwrap()) } else { None };

            for i in 0..n {
                let secs = sec_in.get(i % nlen[0]);
                let fsecs = secs.floor();
                let mut tm = Tm {
                    sec: if secs.is_finite() { c_int(fsecs) } else { NA_INTEGER },
                    min: int_in[0].get(i % nlen[1]),
                    hour: int_in[1].get(i % nlen[2]),
                    mday: int_in[2].get(i % nlen[3]),
                    mon: int_in[3].get(i % nlen[4]),
                    year: int_in[4].get(i % nlen[5]),
                    wday: int_in[5].get(i % nlen[6]),
                    yday: int_in[6].get(i % nlen[7]),
                    isdst: int_in[7].get(i % nlen[8]),
                    gmtoff: gmtoff_in.map_or(NA_INTEGER, |g| g.get(i % nlen[10])) as i64,
                };
                let zslice = zone_in.map(|z| {
                    let b = z.get(i % nlen[9]).bytes();
                    b[..b.len().min(19)].to_vec()
                });
                let valid = secs.is_finite()
                    && tm.min != NA_INTEGER
                    && tm.hour != NA_INTEGER
                    && tm.mday != NA_INTEGER
                    && tm.mon != NA_INTEGER
                    && tm.year != NA_INTEGER;
                if valid {
                    validate_tm(&mut tm);
                    mkdate00(&mut tm);
                    sec_out.push(tm.sec as f64 + (secs - fsecs));
                    int_out[0].push(tm.min);
                    int_out[1].push(tm.hour);
                    int_out[2].push(tm.mday);
                    int_out[3].push(tm.mon);
                    int_out[4].push(tm.year);
                    int_out[5].push(tm.wday);
                    int_out[6].push(tm.yday);
                    int_out[7].push(tm.isdst);
                } else {
                    sec_out.push(if secs.is_finite() { NA_REAL } else { secs });
                    for slot in int_out.iter_mut().take(7) {
                        slot.push(NA_INTEGER);
                    }
                    int_out[7].push(-1);
                }
                if have_10 {
                    let zbytes = if valid && tm.isdst >= 0 { zslice.unwrap_or_default() } else { Vec::new() };
                    zone_out.push(zbytes);
                }
                if have_11 {
                    gmtoff_out.push(if valid { tm.gmtoff as i32 } else { NA_INTEGER });
                }
            }
        }

        let tz = crate::attrib::get_value(x.bind(cx), b"tzone").map(|v| s.root(cx, v));
        if let Some(tzr) = tz
            && tzr.bind(cx).sexptype() != STRSXP
        {
            return Err(cx.error("invalid 'attr(x, \"tzone\")'"));
        }

        let ans = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut ans = cx.alloc_vector::<Ref<'_>>(n_comp)?;
                let mut s_vec = cx.alloc_vector::<f64>(n)?;
                s_vec.as_mut_slice().copy_from_slice(&sec_out);
                ans.set(0, s_vec.finish().into());
                for (k, data) in int_out.iter().enumerate() {
                    let mut iv = cx.alloc_vector::<i32>(n)?;
                    iv.as_mut_slice().copy_from_slice(data);
                    if k == 4 && set_nm {
                        let nm_v = nm.unwrap().bind(cx).as_vector::<Char<'_>>().unwrap();
                        let ni = nm_v.len();
                        let mut nm_out = cx.alloc_vector::<Char<'_>>(n)?;
                        for ii in 0..n {
                            nm_out.set(ii, if ni > 0 { nm_v.get(ii % ni) } else { cx.na_string() });
                        }
                        let mut ya = Attrs::new();
                        ya.install(Attr { tag: cx.sym(RSym::Names), value: nm_out.finish().into() });
                        ya.apply(cx, &mut iv)?;
                    }
                    ans.set(k + 1, iv.finish().into());
                }
                if have_10 {
                    let mut zv = cx.alloc_vector::<Char<'_>>(n)?;
                    for (i, zb) in zone_out.iter().enumerate() {
                        zv.set(i, cx.mk_char(zb, Encoding::Native)?);
                    }
                    ans.set(9, zv.finish().into());
                }
                if have_11 {
                    let mut gv = cx.alloc_vector::<i32>(n)?;
                    gv.as_mut_slice().copy_from_slice(&gmtoff_out);
                    ans.set(10, gv.finish().into());
                }
                let mut ansnames = cx.alloc_vector::<Char<'_>>(n_comp)?;
                for (i, nm_b) in LTNAMES.iter().enumerate().take(n_comp) {
                    ansnames.set(i, cx.mk_char(nm_b, Encoding::Native)?);
                }
                let mut a = Attrs::new();
                a.install(Attr { tag: cx.sym(RSym::Names), value: ansnames.finish().into() });
                if do_class {
                    let mut cl = cx.alloc_vector::<Char<'_>>(2)?;
                    cl.set(0, cx.mk_char(b"POSIXlt", Encoding::Native)?);
                    cl.set(1, cx.mk_char(b"POSIXt", Encoding::Native)?);
                    a.set_class(cx.sym(RSym::Class), Some(cl.finish().into()));
                }
                if let Some(tzr) = tz {
                    a.install(Attr { tag: cx.install(b"tzone")?, value: tzr.bind(cx) });
                }
                a.install(Attr { tag: cx.install(b"balanced")?, value: cx.logical_value(1) });
                a.apply(cx, &mut ans)?;
                Ok(ans.finish().into())
            })
        })?;
        out.set(cx, ans.bind(cx));
        Ok(())
    })
}
