//! File and line of a frame from its object's DWARF (`addr2line`), with
//! the `native-trace-dwarf` feature. An object's debug information is read
//! once, on its first frame, and kept for the process.

use super::render::{Lines, bytes};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;

/// The objects read so far (`None`: no DWARF could be read from it).
#[derive(Default)]
pub(crate) struct Resolver {
    objects: HashMap<(Vec<u8>, (u64, u64, i64, i64)), Option<addr2line::Loader>>,
}

impl Lines for Resolver {
    /// A line per function at `svma`, innermost first (an inlined call's
    /// own, then each caller it was inlined into):
    /// `        function at file:line`. Nothing when the object has no
    /// DWARF for it.
    fn write(&mut self, obj: &[u8], svma: u64, w: &mut dyn Write) {
        let path = OsStr::from_bytes(obj);
        // (by file identity too: dyn.unload, a rebuild and dyn.load of the
        // same path in one session is another object)
        #[allow(clippy::disallowed_methods)] // inputs: the trace's DWARF cache key, a diagnostic
        let id = std::fs::metadata(path).map(|m| (m.dev(), m.ino(), m.mtime(), m.mtime_nsec())).unwrap_or_default();
        let loader = self.objects.entry((obj.to_vec(), id)).or_insert_with(|| addr2line::Loader::new(path).ok());
        let Some(loader) = loader else { return };
        let Ok(mut frames) = loader.find_frames(svma) else { return };
        let mut first = true;
        while let Ok(Some(f)) = frames.next() {
            let _ = w.write_str(if first { "        " } else { "        inlined into " });
            first = false;
            match f.function.as_ref().and_then(|n| n.demangle().ok()) {
                Some(n) => {
                    let _ = w.write_str(&n);
                }
                None => {
                    let _ = w.write_str("??");
                }
            }
            match f.location {
                Some(l) => {
                    let _ = w.write_str(" at ");
                    bytes(w, l.file.unwrap_or("??").as_bytes());
                    match l.line {
                        Some(n) => {
                            let _ = writeln!(w, ":{n}");
                        }
                        None => {
                            let _ = writeln!(w);
                        }
                    }
                }
                None => {
                    let _ = writeln!(w);
                }
            }
        }
    }
}

/// The process's [`Resolver`], kept across records (a diagnostic's cache
/// of files read, not R state: process-wide, as the trace stream is).
static RESOLVER: std::sync::Mutex<Option<Resolver>> = std::sync::Mutex::new(None);

/// The process's [`Resolver`], kept across records.
pub(crate) struct SharedLines;

impl Lines for SharedLines {
    fn write(&mut self, obj: &[u8], svma: u64, w: &mut dyn Write) {
        let mut r = RESOLVER.lock().unwrap_or_else(|e| e.into_inner());
        r.get_or_insert_with(Resolver::default).write(obj, svma, w);
    }
}
