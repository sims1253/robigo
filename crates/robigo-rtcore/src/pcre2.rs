//! Safe Rust facade over PCRE2's 8-bit library (`pcre2-sys`), as GNU R's
//! `grep.c` uses it. Every `unsafe` FFI call is audited here so
//! `robigo-rtbuiltins` stays `#![forbid(unsafe_code)]`.
//!
//! A [`Regex`] is a compiled pattern. A builtin makes one [`Matcher`] from it
//! and matches all its strings with that: the matcher owns the offsets
//! (`pcre2_match_data`), and shares the thread's one JIT stack, which is a
//! mapping of up to 64 MiB and so too dear to make per string.
//!
//! What makes the interface safe is [`Subject`]: PCRE2 skips its UTF-8 check
//! of the subject (`PCRE2_NO_UTF_CHECK`, O(length) on every match) only for a
//! `&str` matched from a character boundary, and checks anything else itself.
#![allow(unsafe_code)]

use pcre2_sys::*;
use std::cell::RefCell;
use std::ffi::{c_int, c_void};
use std::ptr::{self, NonNull};
use std::rc::Rc;

/// A PCRE2 error code (of `pcre2_compile`, `pcre2_jit_compile` or
/// `pcre2_match`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error(c_int);

impl Error {
    /// `PCRE2_ERROR_JIT_BADOPTION`: this PCRE2 was built without JIT support.
    pub fn is_jit_unsupported(self) -> bool {
        self.0 == PCRE2_ERROR_JIT_BADOPTION
    }

    /// `pcre2_get_error_message` into GNU R's 256-byte buffer.
    pub fn message(self) -> String {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is writable for the length passed; PCRE2 writes at
        // most that much. It returns the message's length, or a negative code
        // for an unknown error (then the buffer holds what was written).
        let n = unsafe { pcre2_get_error_message_8(self.0, buf.as_mut_ptr(), buf.len()) };
        let len = usize::try_from(n).ok().or_else(|| buf.iter().position(|&b| b == 0)).unwrap_or(0);
        String::from_utf8_lossy(&buf[..len.min(buf.len())]).into_owned()
    }
}

/// `pcre2_config(PCRE2_CONFIG_JIT)`.
pub fn is_jit_available() -> bool {
    let mut jit = 0u32;
    // SAFETY: PCRE2_CONFIG_JIT writes one `uint32_t`, which `jit` is.
    let rc = unsafe { pcre2_config_8(PCRE2_CONFIG_JIT, (&raw mut jit).cast()) };
    rc >= 0 && jit == 1
}

/// `pcre2_config(PCRE2_CONFIG_VERSION)`: the linked library's version and
/// date, as in `extSoftVersion()`.
pub fn version() -> String {
    // SAFETY: with a null pointer it only returns the size needed, in code
    // units and with the terminating NUL.
    let needed = unsafe { pcre2_config_8(PCRE2_CONFIG_VERSION, ptr::null_mut()) };
    let mut buf = vec![0u8; usize::try_from(needed).unwrap_or(0)];
    if !buf.is_empty() {
        // SAFETY: `buf` has the size the call above asked for.
        unsafe { pcre2_config_8(PCRE2_CONFIG_VERSION, buf.as_mut_ptr().cast()) };
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..len]).into_owned()
}

/// A compiled pattern.
pub struct Regex {
    code: NonNull<pcre2_code_8>,
    /// `pcre2_jit_compile` succeeded: matching runs on the JIT stack.
    jit: bool,
}

impl Drop for Regex {
    fn drop(&mut self) {
        // SAFETY: `code` came from `pcre2_compile` and is freed once; every
        // `Matcher` of it borrows `self`, so none is left.
        unsafe { pcre2_code_free_8(self.code.as_ptr()) }
    }
}

impl Regex {
    /// `pcre2_compile`. The error comes with its offset in `pattern`.
    pub fn new(pattern: &[u8], utf: bool, caseless: bool) -> Result<Regex, (Error, usize)> {
        let mut options = 0;
        if utf {
            options |= PCRE2_UTF;
        }
        if caseless {
            options |= PCRE2_CASELESS;
        }
        let (mut code, mut offset) = (0, 0);
        // SAFETY: the pattern is passed with its length and need not live
        // past the call; with PCRE2_UTF, PCRE2 checks that it is valid UTF-8.
        // A null compile context means the defaults.
        let re = unsafe {
            pcre2_compile_8(pattern.as_ptr(), pattern.len(), options, &mut code, &mut offset, ptr::null_mut())
        };
        match NonNull::new(re) {
            Some(code) => Ok(Regex { code, jit: false }),
            None => Err((Error(code), offset.min(pattern.len()))),
        }
    }

    /// `pcre2_jit_compile`. After an error the pattern still matches, with
    /// PCRE2's interpreter.
    pub fn jit_compile(&mut self) -> Result<(), Error> {
        // SAFETY: `code` is a live compiled pattern, and `&mut self` says no
        // `Matcher` is using it.
        let rc = unsafe { pcre2_jit_compile_8(self.code.as_ptr(), PCRE2_JIT_COMPLETE) };
        self.jit = rc == 0;
        if self.jit { Ok(()) } else { Err(Error(rc)) }
    }

    fn info_u32(&self, what: u32) -> usize {
        assert!(matches!(what, PCRE2_INFO_CAPTURECOUNT | PCRE2_INFO_NAMECOUNT | PCRE2_INFO_NAMEENTRYSIZE));
        let mut v = 0u32;
        // SAFETY: `code` is live, and the three items asked for are each
        // stored as one `uint32_t`.
        let rc = unsafe { pcre2_pattern_info_8(self.code.as_ptr(), what, (&raw mut v).cast()) };
        assert_eq!(rc, 0, "robigo: pcre2_pattern_info({what})");
        v as usize
    }

    /// The name of each capture group in order, empty for one without a name.
    pub fn capture_names(&self) -> Vec<String> {
        let mut names = vec![String::new(); self.info_u32(PCRE2_INFO_CAPTURECOUNT)];
        let (count, size) = (self.info_u32(PCRE2_INFO_NAMECOUNT), self.info_u32(PCRE2_INFO_NAMEENTRYSIZE));
        if count == 0 {
            return names;
        }
        let mut table: *const u8 = ptr::null();
        // SAFETY: `code` is live and this item is stored as one pointer.
        let rc = unsafe { pcre2_pattern_info_8(self.code.as_ptr(), PCRE2_INFO_NAMETABLE, (&raw mut table).cast()) };
        assert!(rc == 0 && !table.is_null(), "robigo: pcre2_pattern_info(PCRE2_INFO_NAMETABLE)");
        // SAFETY: the name table is `count` entries of `size` bytes inside
        // the compiled pattern, which `self` keeps alive.
        let table = unsafe { std::slice::from_raw_parts(table, count * size) };
        // an entry: the group's number, big-endian, then its name and a NUL
        for entry in table.chunks_exact(size) {
            let group = usize::from(u16::from_be_bytes([entry[0], entry[1]]));
            let name = &entry[2..];
            let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
            names[group - 1] = String::from_utf8_lossy(&name[..len]).into_owned();
        }
        names
    }

    /// A matcher for this pattern, whose JIT stack may grow to
    /// `max_jit_stack` bytes (0: the machine stack's 32 KiB, as after GNU R's
    /// failed `pcre2_jit_stack_create`).
    pub fn matcher(&self, max_jit_stack: usize) -> Matcher<'_> {
        let context = self.jit.then(|| MatchContext::of_thread(max_jit_stack));
        // SAFETY: `code` is live. The block has room for every group's
        // offsets, so `pcre2_match` never returns 0 (too small).
        let data = unsafe { pcre2_match_data_create_from_pattern_8(self.code.as_ptr(), ptr::null_mut()) };
        let data = NonNull::new(data).expect("robigo: no memory for PCRE2's match data");
        Matcher { re: self, data, context, groups: 0 }
    }
}

/// A `pcre2_match_context` with a JIT stack assigned to it.
struct MatchContext {
    context: NonNull<pcre2_match_context_8>,
    /// Null when PCRE2 could not make one (`max_jit_stack` 0).
    stack: *mut pcre2_jit_stack_8,
    max: usize,
}

impl Drop for MatchContext {
    fn drop(&mut self) {
        // SAFETY: both came from their `create` functions and are freed once
        // (a null stack is ignored); a `Matcher` holds an `Rc` while it can
        // still match with them.
        unsafe {
            pcre2_match_context_free_8(self.context.as_ptr());
            pcre2_jit_stack_free_8(self.stack);
        }
    }
}

impl MatchContext {
    /// This thread's context. GNU R has one JIT stack for the process; here
    /// each thread may run an isolate, and one stack serves one match at a time.
    // R: grep.c:setup_jit
    fn of_thread(max: usize) -> Rc<MatchContext> {
        thread_local! {
            static CONTEXT: RefCell<Option<Rc<MatchContext>>> = const { RefCell::new(None) };
        }
        CONTEXT.with_borrow_mut(|c| match c {
            Some(c) if c.max == max => Rc::clone(c),
            _ => Rc::clone(c.insert(Rc::new(MatchContext::new(max)))),
        })
    }

    fn new(max: usize) -> MatchContext {
        // SAFETY: a null general context means malloc and free.
        let context = unsafe { pcre2_match_context_create_8(ptr::null_mut()) };
        let context = NonNull::new(context).expect("robigo: no memory for PCRE2's match context");
        // SAFETY: as above; it returns null for a maximum of 0 or when there
        // is no memory.
        let stack = unsafe { pcre2_jit_stack_create_8(32 * 1024, max, ptr::null_mut()) };
        if !stack.is_null() {
            // SAFETY: with no callback, the data argument is the stack
            // itself. It lives as long as the context (`Drop` frees both).
            unsafe { pcre2_jit_stack_assign_8(context.as_ptr(), None, stack.cast::<c_void>()) };
        }
        MatchContext { context, stack, max }
    }
}

/// A string to match.
#[derive(Clone, Copy, Debug)]
pub enum Subject<'a> {
    /// Any bytes. A pattern in UTF mode has PCRE2 check them on each match.
    Bytes(&'a [u8]),
    /// Valid UTF-8, which PCRE2 need not check again.
    Utf8(&'a str),
}

impl<'a> Subject<'a> {
    pub fn as_bytes(self) -> &'a [u8] {
        match self {
            Subject::Bytes(b) => b,
            Subject::Utf8(s) => s.as_bytes(),
        }
    }

    /// The subject from byte `start` on, or `None` if that is past its end or
    /// inside a character.
    pub fn tail(self, start: usize) -> Option<Subject<'a>> {
        match self {
            Subject::Bytes(b) => b.get(start..).map(Subject::Bytes),
            Subject::Utf8(s) => s.get(start..).map(Subject::Utf8),
        }
    }
}

/// Matches strings against one [`Regex`], and holds the last match's offsets.
pub struct Matcher<'r> {
    re: &'r Regex,
    data: NonNull<pcre2_match_data_8>,
    context: Option<Rc<MatchContext>>,
    /// How many of `data`'s offset pairs the last match set (`pcre2_match`'s
    /// result): 0 when it did not match.
    groups: usize,
}

impl Drop for Matcher<'_> {
    fn drop(&mut self) {
        // SAFETY: `data` came from its `create` function and is freed once.
        unsafe { pcre2_match_data_free_8(self.data.as_ptr()) }
    }
}

impl Matcher<'_> {
    /// `pcre2_match(re, subject, len, start, notbol ? PCRE2_NOTBOL : 0, ...)`:
    /// whether it matched, with the offsets then in [`Matcher::get`]. A
    /// `start` past the end or inside a character is PCRE2's error for it.
    #[inline]
    pub fn match_at(&mut self, subject: Subject<'_>, start: usize, notbol: bool) -> Result<bool, Error> {
        let mut options = if notbol { PCRE2_NOTBOL } else { 0 };
        if let Subject::Utf8(s) = subject
            && s.is_char_boundary(start)
        {
            options |= PCRE2_NO_UTF_CHECK;
        }
        let bytes = subject.as_bytes();
        let context = self.context.as_ref().map_or(ptr::null_mut(), |c| c.context.as_ptr());
        self.groups = 0;
        // SAFETY: `code` is live (`re` borrows it) and `data` was made for
        // it. The subject is passed with its length and is not kept
        // (only `pcre2_substring_*`, not used here, would read it again). PCRE2 checks `start`
        // against the length. PCRE2_NO_UTF_CHECK needs valid UTF-8 and a
        // `start` on a character boundary: a `str` and the test above. The
        // context's JIT stack is in use by no other match: it belongs to this
        // thread, and a match runs no callback.
        let rc = unsafe {
            pcre2_match_8(
                self.re.code.as_ptr(),
                bytes.as_ptr(),
                bytes.len(),
                start,
                options,
                self.data.as_ptr(),
                context,
            )
        };
        match rc {
            PCRE2_ERROR_NOMATCH => Ok(false),
            _ if rc > 0 => {
                self.groups = rc as usize;
                Ok(true)
            }
            _ => Err(Error(rc)),
        }
    }

    /// The byte offsets of group `i` (0: the whole match) in the last match,
    /// `None` if it took no part in it or there was none.
    #[inline]
    pub fn get(&self, i: usize) -> Option<(usize, usize)> {
        if i >= self.groups {
            return None;
        }
        // SAFETY: `pcre2_match` returned `groups`, one more than the highest
        // group it set, so it wrote `groups` pairs of offsets, which the block
        // keeps until the next match (`&mut self`).
        let [so, eo] = unsafe { pcre2_get_ovector_pointer_8(self.data.as_ptr()).cast::<[usize; 2]>().add(i).read() };
        (so != PCRE2_UNSET).then_some((so, eo))
    }
}

#[cfg(all(test, not(miri)))] // FFI
mod tests {
    use super::{Regex, Subject, version};

    const STACK: usize = 64 * 1024 * 1024;

    fn compile(p: &[u8], utf: bool) -> Regex {
        let mut re = Regex::new(p, utf, false).unwrap();
        if let Err(e) = re.jit_compile() {
            assert!(e.is_jit_unsupported(), "{}", e.message());
        }
        re
    }

    #[test]
    fn groups_unset_groups_and_no_match() {
        let re = compile(b"(a)|(?<b>b)|(c)", false);
        assert_eq!(re.capture_names(), ["", "b", ""]);
        let mut m = re.matcher(STACK);
        assert_eq!(m.get(0), None);
        assert_eq!(m.match_at(Subject::Bytes(b"xb"), 0, false), Ok(true));
        assert_eq!([m.get(0), m.get(1), m.get(2), m.get(3)], [Some((1, 2)), None, Some((1, 2)), None]);
        assert_eq!(m.get(usize::MAX), None);
        assert_eq!(m.match_at(Subject::Bytes(b""), 0, false), Ok(false));
        assert_eq!(m.get(0), None);
    }

    #[test]
    fn invalid_utf8_and_offsets_are_errors() {
        let re = compile(b".", true);
        let mut m = re.matcher(STACK);
        // not a `str`, so PCRE2 checks it
        let bad = Subject::Bytes(b"a\xff");
        assert!(m.match_at(bad, 0, false).is_err());
        // inside a character, and past the end
        let s = Subject::Utf8("\u{e9}a");
        assert!(m.match_at(s, 1, false).is_err());
        assert!(m.match_at(s, 4, false).is_err());
        assert_eq!(m.get(0), None);
        assert_eq!(m.match_at(s, 2, false), Ok(true));
        assert_eq!(m.get(0), Some((2, 3)));
        assert!(s.tail(1).is_none() && s.tail(4).is_none());
        assert_eq!(s.tail(2).unwrap().as_bytes(), b"a");
        // a pattern can turn UTF mode on itself
        assert!(compile(b"(*UTF).", false).matcher(STACK).match_at(Subject::Bytes(b"\xff"), 0, false).is_err());
    }

    #[test]
    fn byte_patterns_reach_pcre2_verbatim() {
        for (pat, yes, no) in [
            (&b"[\\Q]\xff\\E]"[..], &b"\xff"[..], &b"a"[..]),
            (b"[\\Q]\xff\\E]", b"]", b"a"),
            (b"\\c[\xff", b"\x1b\xff", b"[\xff"),
            (b"[^^]\xff", b"a\xff", b"^\xff"),
        ] {
            let re = compile(pat, false);
            let mut m = re.matcher(STACK);
            assert_eq!(m.match_at(Subject::Bytes(yes), 0, false), Ok(true));
            assert_eq!(m.match_at(Subject::Bytes(no), 0, false), Ok(false));
        }
        assert!(Regex::new(b"\\c\xff", false, false).is_err());
    }

    #[test]
    fn notbol_and_byte_patterns() {
        let re = compile(b"(?<=^)a", false);
        let mut m = re.matcher(STACK);
        assert_eq!(m.match_at(Subject::Bytes(b"aa"), 0, false), Ok(true));
        assert_eq!(m.match_at(Subject::Bytes(b"aa"), 0, true), Ok(false));
        let re = compile(b"[\xe9\xfc]", false);
        assert_eq!(re.matcher(STACK).match_at(Subject::Bytes(b"a\xfc"), 0, false), Ok(true));
        let (e, off) = Regex::new(b"\xe9(", false, false).err().unwrap();
        assert_eq!((e.message().as_str(), off), ("missing closing parenthesis", 2));
        assert!(Regex::new(b"\xe9", true, false).is_err());
    }

    /// Matchers share the thread's JIT stack; its size may change between
    /// them, and 0 (`R_PCRE_JIT_STACK_MAXSIZE=0`) leaves the machine stack.
    #[test]
    fn matchers_share_a_stack() {
        let (a, b) = (compile(b"(?:(a)|b)*c", false), compile(b"b+", false));
        let deep = [b"ab".repeat(20_000), b"c".to_vec()].concat();
        let (mut ma, mut mb) = (a.matcher(STACK), b.matcher(STACK));
        for _ in 0..2 {
            assert_eq!(ma.match_at(Subject::Bytes(&deep), 0, false), Ok(true));
            assert_eq!(mb.match_at(Subject::Bytes(b"abb"), 0, false), Ok(true));
            assert_eq!((ma.get(0), mb.get(0)), (Some((0, deep.len())), Some((1, 3))));
        }
        let mut small = b.matcher(0);
        assert_eq!(small.match_at(Subject::Bytes(b"abb"), 0, false), Ok(true));
        assert_eq!(ma.match_at(Subject::Bytes(&deep), 0, false), Ok(true));
    }

    #[test]
    fn version_is_the_library_s() {
        assert!(version().starts_with("10."), "{}", version());
    }
}
