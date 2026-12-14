//! A record's text: the head line, then a line per frame. No allocation
//! here (a crash handler renders into a buffer on its stack): `dladdr1` and
//! `core::fmt` into the caller's writer.

use std::ffi::{c_char, c_int, c_void};
use std::fmt::Write;

use super::capture::{CUT, GAP};

/// Source lines for a frame: `obj` is the object's file, `svma` the
/// address in it (the pc less the object's load bias).
pub(crate) trait Lines {
    fn write(&mut self, obj: &[u8], svma: u64, w: &mut dyn Write);
}

/// No source lines (built without `native-trace-dwarf`, or in a crash
/// handler, which may not allocate).
pub(crate) struct NoLines;

impl Lines for NoLines {
    fn write(&mut self, _: &[u8], _: u64, _: &mut dyn Write) {}
}

/// The lines an error's record shows: the DWARF ones when built with them.
#[cfg(feature = "native-trace-dwarf")]
pub(crate) fn lines() -> super::dwarf::SharedLines {
    super::dwarf::SharedLines
}

/// The lines an error's record shows: none, built without DWARF.
#[cfg(not(feature = "native-trace-dwarf"))]
pub(crate) fn lines() -> NoLines {
    NoLines
}

/// glibc's `struct link_map`, its first two members.
#[repr(C)]
struct LinkMap {
    l_addr: usize,
    l_name: *const c_char,
}

unsafe extern "C" {
    /// glibc's `dladdr1` (dlfcn.h).
    fn dladdr1(addr: *const c_void, info: *mut libc::Dl_info, extra: *mut *mut c_void, flags: c_int) -> c_int;
}

/// `RTLD_DL_LINKMAP` (dlfcn.h).
const RTLD_DL_LINKMAP: c_int = 2;

/// A C string copied into a buffer of `N` bytes (cut there), so a record
/// does not hold the loader's own strings.
struct Text<const N: usize> {
    b: [u8; N],
    n: usize,
}

impl<const N: usize> Text<N> {
    /// The string at `p` (empty if null), at most `N` bytes of it.
    ///
    /// # Safety
    /// `p` is null or a NUL-terminated string, readable up to its NUL or
    /// `N` bytes.
    unsafe fn copy(p: *const c_char) -> Self {
        let mut t = Text { b: [0; N], n: 0 };
        if !p.is_null() {
            while t.n < N {
                // SAFETY: the caller's contract; this stops at the NUL.
                let c = unsafe { *p.add(t.n) } as u8;
                if c == 0 {
                    break;
                }
                t.b[t.n] = c;
                t.n += 1;
            }
        }
        t
    }

    fn get(&self) -> &[u8] {
        &self.b[..self.n]
    }
}

/// Where a pc is: the object's file name as loaded, the file to read its
/// DWARF from (empty for the executable, whose map has no name), its load
/// bias, and the nearest dynamic symbol below. Copies: the loader's strings
/// die with the object.
struct Place {
    shown: Text<4096>,
    name: Text<4096>,
    bias: usize,
    sym: Option<(Text<1024>, usize)>,
}

impl Place {
    fn file(&self) -> &[u8] {
        let name = self.name.get();
        if name.is_empty() { b"/proc/self/exe" } else { name }
    }
}

/// `dladdr1`'s answer for `pc`. (Not async-signal-safe by POSIX: glibc
/// takes the loader's lock, so a crash inside the loader can hang here.)
fn place(pc: usize) -> Option<Place> {
    // SAFETY: Dl_info is plain C data; dladdr1 fills it and the link map
    // pointer for an address it finds. Its strings and the map belong to
    // the loader and live while the object stays loaded: they are copied at
    // once, but dladdr1 has dropped the loader's lock by then, so another
    // thread's dlclose (the R thread's dyn.unload while a worker crashes)
    // can still free them between the call and the copy. The copy narrows
    // that window to these few loads; only holding the loader's lock would
    // close it.
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        let mut map: *mut c_void = std::ptr::null_mut();
        if dladdr1(pc as *const c_void, &mut info, &mut map, RTLD_DL_LINKMAP) == 0 || map.is_null() {
            return None;
        }
        let map = map.cast::<LinkMap>();
        let (bias, name) = ((*map).l_addr, Text::copy((*map).l_name));
        let sym = (!info.dli_sname.is_null() && !info.dli_saddr.is_null())
            .then(|| (Text::copy(info.dli_sname), info.dli_saddr as usize));
        Some(Place { shown: Text::copy(info.dli_fname), name, bias, sym })
    }
}

/// Bytes as text, invalid UTF-8 as U+FFFD (no allocation).
pub(crate) fn bytes(w: &mut dyn Write, b: &[u8]) {
    for c in b.utf8_chunks() {
        let _ = w.write_str(c.valid());
        if !c.invalid().is_empty() {
            let _ = w.write_char('\u{FFFD}');
        }
    }
}

/// `head`, then each frame: `#i  pc in symbol+off (object+off)` and its
/// source lines, a line where [`GAP`] left robigo's frames out, and one
/// where [`CUT`] ended the record early. Every pc is a return address,
/// whose call is the byte before it, except a fault's first
/// (`first_exact`).
pub(crate) fn record(w: &mut dyn Write, head: &str, pcs: &[usize], first_exact: bool, lines: &mut dyn Lines) {
    let _ = writeln!(w, "{head}");
    let mut i = 0;
    for &pc in pcs {
        if pc == GAP {
            let _ = writeln!(w, "  ..  (robigo's own frames)");
            continue;
        }
        if pc == CUT {
            let _ = writeln!(w, "  ..  (the trace stops here: not all frames shown)");
            continue;
        }
        let probe = if i == 0 && first_exact { pc } else { pc.saturating_sub(1) };
        let _ = write!(w, "  #{i:<2} 0x{pc:016x}");
        match place(probe) {
            Some(p) => {
                if let Some((name, at)) = &p.sym {
                    let _ = w.write_str(" in ");
                    bytes(w, name.get());
                    let _ = write!(w, "+0x{:x}", pc.wrapping_sub(*at));
                }
                let _ = w.write_str(" (");
                bytes(w, p.shown.get());
                let _ = writeln!(w, "+0x{:x})", pc.wrapping_sub(p.bias));
                lines.write(p.file(), probe.wrapping_sub(p.bias) as u64, w);
            }
            None => {
                let _ = writeln!(w, " (in no loaded object)");
            }
        }
        i += 1;
    }
}

/// A writer into a fixed buffer, for a signal handler: what does not fit
/// is dropped.
pub(crate) struct Fixed<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl<'a> Fixed<'a> {
    pub(crate) fn new(buf: &'a mut [u8]) -> Fixed<'a> {
        Fixed { buf, len: 0 }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl Write for Fixed<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let n = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}
