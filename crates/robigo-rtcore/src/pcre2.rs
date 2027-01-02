//! Safe Rust facade over PCRE2's 8-bit library (`pcre2-sys`), as GNU R's
//! `grep.c` uses it. Every `unsafe` FFI call is audited here so
//! `robigo-rtbuiltins` stays `#![forbid(unsafe_code)]`.
//!
//! Each isolate lazily owns one [`MatchContext`] and its JIT stack. A
//! builtin borrows it and a compiled [`Regex`] for one [`Matcher`] per
//! vector. Each matcher owns its own offsets, including on re-entry.
//!
//! What makes the interface safe is [`Subject`]: PCRE2 skips its UTF-8 check
//! of the subject (`PCRE2_NO_UTF_CHECK`, O(length) on every match) only for
//! [`Subject::Utf8`], whose `&str` invariant guarantees the whole buffer is
//! valid UTF-8 starting at a character boundary (including when matching from
//! a mid-character `start` offset, matching GNU R's `grep.c:818,2329,2371,2826`),
//! and checks anything else itself.
#![allow(unsafe_code)]

use pcre2_sys::*;
use std::ffi::{c_int, c_void};
use std::ptr::{self, NonNull};

/// An empty Rust slice can have a dangling address. As in rust-pcre2,
/// supply a readable byte even for older libraries that peek at empty
/// subjects. The explicit length passed to PCRE2 stays zero.
fn input_ptr(bytes: &[u8]) -> *const u8 {
    if bytes.is_empty() { c"".as_ptr().cast() } else { bytes.as_ptr() }
}

/// A PCRE2 error code (of `pcre2_compile`, `pcre2_jit_compile` or
/// `pcre2_match`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error(c_int);

impl Error {
    /// `PCRE2_ERROR_JIT_BADOPTION` (this PCRE2 was built without JIT support)
    /// or `PCRE2_ERROR_JIT_UNSUPPORTED` (the pattern uses a feature such as
    /// `\C` in UTF mode that PCRE2's JIT skips and falls back to its
    /// interpreter for).
    pub fn is_jit_unsupported(self) -> bool {
        matches!(self.0, PCRE2_ERROR_JIT_BADOPTION | PCRE2_ERROR_JIT_UNSUPPORTED)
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
        // past the call. PCRE2 validates UTF-8 if enabled, even by (*UTF).
        // Both error outputs are writable and have the required C types.
        // A null compile context means the defaults.
        let re = unsafe {
            pcre2_compile_8(input_ptr(pattern), pattern.len(), options, &mut code, &mut offset, ptr::null_mut())
        };
        match NonNull::new(re) {
            Some(code) => Ok(Regex { code }),
            None => Err((Error(code), offset.min(pattern.len()))),
        }
    }

    /// `pcre2_jit_compile`. After an error the pattern still matches, with
    /// PCRE2's interpreter.
    // R: grep.c:450 — GNU R passes options = 0 (not PCRE2_JIT_COMPLETE),
    // which leaves PCRE2 in interpreter mode where patterns like `(?R)?a`
    // diagnose `nested recursion at the same subject position`.
    pub fn jit_compile(&mut self) -> Result<(), Error> {
        // SAFETY: `code` is a live compiled pattern, and `&mut self` says no
        // `Matcher` is using it.
        let rc = unsafe { pcre2_jit_compile_8(self.code.as_ptr(), 0) };
        if rc == 0 { Ok(()) } else { Err(Error(rc)) }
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
        let len = count.checked_mul(size).expect("robigo: PCRE2 name table overflow");
        assert!(len <= isize::MAX as usize);
        // SAFETY: PCRE2 reports `count` contiguous entries of `size` bytes
        // inside the live, immutable pattern. The pointer is non-null and
        // the length fits a Rust slice, including on 32-bit targets.
        let table = unsafe { std::slice::from_raw_parts(table, len) };
        // an entry: the group's number, big-endian, then its name and a NUL
        for entry in table.chunks_exact(size) {
            let group = usize::from(u16::from_be_bytes([entry[0], entry[1]]));
            let name = &entry[2..];
            let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
            names[group - 1] = String::from_utf8_lossy(&name[..len]).into_owned();
        }
        names
    }

    /// Reuse the caller's JIT stack, or PCRE2's default when absent.
    pub fn matcher<'a>(&'a self, context: Option<&'a MatchContext>) -> Matcher<'a> {
        // SAFETY: `code` is live. The block has room for every group's
        // offsets, so `pcre2_match` never returns 0 (too small).
        let data = unsafe { pcre2_match_data_create_from_pattern_8(self.code.as_ptr(), ptr::null_mut()) };
        let data = NonNull::new(data).expect("robigo: no memory for PCRE2's match data");
        Matcher { re: self, data, context, groups: 0 }
    }
}

/// One isolate's PCRE2 context and JIT stack. The raw handles make it
/// neither Send nor Sync. Matching is synchronous and installs no callouts.
pub struct MatchContext {
    context: NonNull<pcre2_match_context_8>,
    /// Null when PCRE2 could not make one (`max_jit_stack` 0).
    stack: *mut pcre2_jit_stack_8,
}

impl Drop for MatchContext {
    fn drop(&mut self) {
        // SAFETY: both came from their `create` functions and are freed once
        // (PCRE2 ignores a null stack). Matchers borrow this context, so
        // none can use it during teardown. Free the context before its
        // stack, which PCRE2 borrows but never frees for us.
        unsafe {
            pcre2_match_context_free_8(self.context.as_ptr());
            pcre2_jit_stack_free_8(self.stack);
        }
    }
}

impl MatchContext {
    /// Create a JIT stack that can grow to `max` bytes. A maximum of zero
    /// or a stack allocation failure leaves PCRE2's default stack in use.
    // R: grep.c:setup_jit
    pub fn new(max: usize) -> MatchContext {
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
        MatchContext { context, stack }
    }
}

/// A string to match.
#[derive(Clone, Copy, Debug)]
pub enum Subject<'a> {
    /// Any bytes. A pattern in UTF mode has PCRE2 check them on each match.
    Bytes(&'a [u8]),
    /// Valid UTF-8, which PCRE2 need not check again (including when matched
    /// from an arbitrary byte offset inside a character, matching GNU R
    /// `grep.c:818,2329,2371,2826`). Because `&str` always begins on a valid
    /// UTF-8 character boundary and ends with complete sequences, `BACKCHAR`,
    /// `OP_REVERSE`, and `OP_VREVERSE` always stay within `[subject, end)`.
    Utf8(&'a str),
}

impl<'a> Subject<'a> {
    pub fn as_bytes(self) -> &'a [u8] {
        match self {
            Subject::Bytes(b) => b,
            Subject::Utf8(s) => s.as_bytes(),
        }
    }

    pub fn is_utf8(self) -> bool {
        matches!(self, Subject::Utf8(_))
    }

    /// The subject from byte `start` on, or `None` if `start` is past its end
    /// or inside a UTF-8 character.
    pub fn tail(self, start: usize) -> Option<Subject<'a>> {
        match self {
            Subject::Bytes(b) => b.get(start..).map(Subject::Bytes),
            Subject::Utf8(s) => s.get(start..).map(Subject::Utf8),
        }
    }

    /// A valid slice of `self` starting at or before byte `start`, paired with
    /// the byte offset of `start` within that slice. When `self` is
    /// [`Subject::Utf8`] and `start` falls inside a UTF-8 character, the slice
    /// begins at that character's lead byte so byte 0 is always a valid UTF-8
    /// boundary for `PCRE2_NO_UTF_CHECK` (`BACKCHAR`/`OP_VREVERSE` safety).
    /// Returns `None` if `start` is past the end.
    pub fn slice_from(self, start: usize) -> Option<(Subject<'a>, usize)> {
        match self {
            Subject::Bytes(b) => b.get(start..).map(|t| (Subject::Bytes(t), 0)),
            Subject::Utf8(s) => {
                if start > s.len() {
                    return None;
                }
                let mut base = start;
                while base > 0 && !s.is_char_boundary(base) {
                    base -= 1;
                }
                Some((Subject::Utf8(&s[base..]), start - base))
            }
        }
    }
}

/// Matches strings against one [`Regex`], and holds the last match's offsets.
pub struct Matcher<'r> {
    re: &'r Regex,
    data: NonNull<pcre2_match_data_8>,
    context: Option<&'r MatchContext>,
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
    /// `pcre2_match(re, subject, len, start, options, ...)`: whether it matched,
    /// with the offsets then in [`Matcher::get`]. A `start` past the end is
    /// PCRE2's error for it (`PCRE2_ERROR_BADOFFSET`). Passes
    /// `PCRE2_NO_UTF_CHECK` for [`Subject::Utf8`], matching GNU R
    /// `grep.c:818,2329,2371,2826`.
    #[inline]
    pub fn match_at(&mut self, subject: Subject<'_>, start: usize, notbol: bool) -> Result<bool, Error> {
        let mut options = if notbol { PCRE2_NOTBOL } else { 0 };
        if matches!(subject, Subject::Utf8(_)) {
            // R: grep.c:818,2329,2371,2826 — `s` is valid UTF-8, so byte 0 is
            // never a continuation byte (bounding `BACKCHAR`/`OP_VREVERSE`/
            // `OP_REVERSE` at `start_subject`) and no lead byte is truncated at
            // `end_subject`.
            options |= PCRE2_NO_UTF_CHECK;
        }
        let bytes = subject.as_bytes();
        let context = self.context.map_or(ptr::null_mut(), |c| c.context.as_ptr());
        self.groups = 0;
        // SAFETY: the matcher borrows the compiled code and optional context
        // and exclusively owns the corresponding match data. The context is
        // single-threaded and PCRE2 runs no callbacks, so the stack is free
        // for this call even if another matcher exists. PCRE2 checks `start`
        // against the explicit byte length (`bytes.len()`) before reading the
        // subject (embedded NULs are data). `PCRE2_NO_UTF_CHECK` is set only
        // for `Subject::Utf8(&str)`, whose entire buffer is valid UTF-8
        // starting on a character boundary. Match data can retain the subject
        // pointer, but we only read the offsets, never use substring APIs or
        // request `PCRE2_COPY_MATCHED_SUBJECT`.
        let rc = unsafe {
            pcre2_match_8(
                self.re.code.as_ptr(),
                input_ptr(bytes),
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
    use super::{MatchContext, Regex, Subject, version};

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
        let context = MatchContext::new(STACK);
        let mut m = re.matcher(Some(&context));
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
        let context = MatchContext::new(STACK);
        let mut m = re.matcher(Some(&context));
        // not a `str`, so PCRE2 checks it
        let bad = Subject::Bytes(b"a\xff");
        assert!(m.match_at(bad, 0, false).is_err());
        // past the end is still an error even with PCRE2_NO_UTF_CHECK
        let s = Subject::Utf8("\u{e9}a");
        assert!(m.match_at(s, 4, false).is_err());
        assert_eq!(m.get(0), None);
        assert_eq!(m.match_at(s, 2, false), Ok(true));
        assert_eq!(m.get(0), Some((2, 3)));
        assert!(s.tail(1).is_none());
        assert!(s.tail(4).is_none());
        assert_eq!(s.tail(2).unwrap().as_bytes(), b"a");
        assert!(s.slice_from(4).is_none());
        let (mid, off) = s.slice_from(1).unwrap();
        assert_eq!((mid.as_bytes(), off), ("\u{e9}a".as_bytes(), 1));
        let (boundary, off) = s.slice_from(2).unwrap();
        assert_eq!((boundary.as_bytes(), off), (b"a".as_slice(), 0));
        // a pattern can turn UTF mode on itself
        assert!(
            compile(b"(*UTF).", false).matcher(Some(&context)).match_at(Subject::Bytes(b"\xff"), 0, false).is_err()
        );
    }

    #[test]
    fn utf8_mid_character_offsets_and_tails_match_gnur() {
        let context = MatchContext::new(STACK);
        let s = Subject::Utf8("\u{e9}a"); // [0xC3, 0xA9, 0x61]
        let s3 = Subject::Utf8("\u{20ac}a"); // [0xE2, 0x82, 0xAC, 0x61]

        // gregexpr("", "\u00e9a", perl = TRUE): empty matches at byte offsets 0, 1, 2
        let re_empty = compile(b"", true);
        let mut m = re_empty.matcher(Some(&context));
        assert_eq!(m.match_at(s, 0, false), Ok(true));
        assert_eq!(m.get(0), Some((0, 0)));
        assert_eq!(m.match_at(s, 1, false), Ok(true));
        assert_eq!(m.get(0), Some((1, 1)));
        assert_eq!(m.match_at(s, 2, false), Ok(true));
        assert_eq!(m.get(0), Some((2, 2)));

        // gsub("\\C", "-", "\u00e9a", perl = TRUE): single-byte matches across char boundary
        // (`\C` in UTF mode returns PCRE2_ERROR_JIT_UNSUPPORTED and runs on PCRE2's interpreter)
        let re_byte = compile(b"\\C", true);
        let mut m = re_byte.matcher(Some(&context));
        assert_eq!(m.match_at(s, 0, false), Ok(true));
        assert_eq!(m.get(0), Some((0, 1)));
        assert_eq!(m.match_at(s, 1, true), Ok(true));
        assert_eq!(m.get(0), Some((1, 2)));
        assert_eq!(m.match_at(s, 2, true), Ok(true));
        assert_eq!(m.get(0), Some((2, 3)));

        // strsplit("\u00e9a", "\\C", perl = TRUE): slice_from keeps a valid UTF-8
        // lead byte at byte 0 and passes the mid-character byte offset to PCRE2.
        let (tail1, off1) = s.slice_from(1).expect("mid-character slice");
        assert!(tail1.is_utf8());
        assert_eq!((tail1.as_bytes(), off1), ("\u{e9}a".as_bytes(), 1));
        assert_eq!(m.match_at(tail1, off1, false), Ok(true));
        assert_eq!(m.get(0), Some((1, 2)));
        let (tail2, off2) = s.slice_from(2).expect("char-boundary slice");
        assert_eq!((tail2.as_bytes(), off2), (b"a".as_slice(), 0));
        assert_eq!(m.match_at(tail2, off2, false), Ok(true));
        assert_eq!(m.get(0), Some((0, 1)));

        // Regression: variable-length lookbehind (OP_VREVERSE), fixed lookbehind
        // (OP_REVERSE), and word boundaries (\b/\B) at mid-character offsets must
        // stay within the valid UTF-8 buffer without underflowing or seeing a
        // synthetic NUL byte.
        for pat in [b"\\C(?<=.{0,3})|\\C".as_slice(), b"\\C(?<=.)|\\C", b"\\C\\b|\\C", b"\\C\\B|\\C"] {
            let re = compile(pat, true);
            let mut m = re.matcher(Some(&context));
            for (subj, start) in [(s, 1usize), (s3, 1), (s3, 2)] {
                let (tail, off) = subj.slice_from(start).unwrap();
                assert_eq!(m.match_at(tail, off, false), Ok(true));
                assert_eq!(m.get(0), Some((off, off + 1)));
            }
        }

        // Same lookbehind / boundary assertions on JIT-compiled patterns (no `\C`)
        for pat in [b"(?<=.{0,3})".as_slice(), b"(?<=.)", b"\\b", b"\\X"] {
            let re = compile(pat, true);
            let mut m = re.matcher(Some(&context));
            for (subj, start) in [(s, 1usize), (s3, 1), (s3, 2)] {
                let (tail, off) = subj.slice_from(start).unwrap();
                assert!(m.match_at(tail, off, false).is_ok());
            }
        }
    }

    #[test]
    fn empty_buffers_match_with_zero_length() {
        let empty = Vec::new();
        let re = compile(&empty, false);
        let context = MatchContext::new(STACK);
        let mut m = re.matcher(Some(&context));
        assert_eq!(m.match_at(Subject::Bytes(&empty), 0, false), Ok(true));
        assert_eq!(m.get(0), Some((0, 0)));
        assert_eq!(m.match_at(Subject::Utf8(""), 0, false), Ok(true));
        assert_eq!(m.get(0), Some((0, 0)));
    }

    #[test]
    fn explicit_lengths_and_capture_reset_after_errors() {
        let re = compile(b"(?<left>a)\0(b)", true);
        let context = MatchContext::new(STACK);
        let text = "é".repeat(1 << 20) + "a\0b";
        for ctx in [None, Some(&context)] {
            let mut m = re.matcher(ctx);
            assert_eq!(m.match_at(Subject::Utf8(&text), 0, false), Ok(true));
            assert_eq!(m.get(2), Some((text.len() - 1, text.len())));
            assert!(m.match_at(Subject::Bytes(b"a\0b\xff"), 0, false).is_err());
            assert_eq!(m.get(0), None);
            assert_eq!(m.get(2), None);
            assert_eq!(m.match_at(Subject::Bytes(b"a\0b"), 0, false), Ok(true));
            assert_eq!(m.get(1), Some((0, 1)));
        }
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
            let context = MatchContext::new(STACK);
            let mut m = re.matcher(Some(&context));
            assert_eq!(m.match_at(Subject::Bytes(yes), 0, false), Ok(true));
            assert_eq!(m.match_at(Subject::Bytes(no), 0, false), Ok(false));
        }
        assert!(Regex::new(b"\\c\xff", false, false).is_err());
    }

    #[test]
    fn notbol_and_byte_patterns() {
        let re = compile(b"(?<=^)a", false);
        let context = MatchContext::new(STACK);
        let mut m = re.matcher(Some(&context));
        assert_eq!(m.match_at(Subject::Bytes(b"aa"), 0, false), Ok(true));
        assert_eq!(m.match_at(Subject::Bytes(b"aa"), 0, true), Ok(false));
        let re = compile(b"[\xe9\xfc]", false);
        assert_eq!(re.matcher(Some(&context)).match_at(Subject::Bytes(b"a\xfc"), 0, false), Ok(true));
        let (e, off) = Regex::new(b"\xe9(", false, false).err().unwrap();
        assert_eq!((e.message().as_str(), off), ("missing closing parenthesis", 2));
        assert!(Regex::new(b"\xe9", true, false).is_err());
    }

    /// Live matchers may share a stack, but never their capture offsets.
    #[test]
    fn matchers_share_a_stack() {
        let (a, b) = (compile(b"(?:(a)|b)*c", false), compile(b"b+", false));
        let deep = [b"ab".repeat(20_000), b"c".to_vec()].concat();
        let context = MatchContext::new(STACK);
        let (mut ma, mut mb) = (a.matcher(Some(&context)), b.matcher(Some(&context)));
        for _ in 0..2 {
            assert_eq!(ma.match_at(Subject::Bytes(&deep), 0, false), Ok(true));
            assert_eq!(mb.match_at(Subject::Bytes(b"abb"), 0, false), Ok(true));
            assert_eq!((ma.get(0), mb.get(0)), (Some((0, deep.len())), Some((1, 3))));
        }
        let small_context = MatchContext::new(0);
        let mut small = b.matcher(Some(&small_context));
        assert_eq!(small.match_at(Subject::Bytes(b"abb"), 0, false), Ok(true));
        assert_eq!(ma.match_at(Subject::Bytes(&deep), 0, false), Ok(true));
    }

    #[test]
    fn nested_recursion_at_same_position_is_diagnosed() {
        let re = compile(b"(?R)?a", false);
        let context = MatchContext::new(STACK);
        let mut m = re.matcher(Some(&context));
        let err = m.match_at(Subject::Bytes(b"a"), 0, false).unwrap_err();
        assert_eq!(err.message(), "nested recursion at the same subject position");
    }

    #[test]
    fn version_is_the_library_s() {
        assert!(version().starts_with("10."), "{}", version());
    }
}
