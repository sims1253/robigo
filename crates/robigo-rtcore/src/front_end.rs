//! An embedding application's front end: the callbacks of GNU R's
//! `Rinterface.h` (`ptr_R_ShowMessage`, `ptr_R_FlushConsole`, ...), which
//! GNU R calls from its evaluator, its error handling and its console.
//! robigo-libr (`libR.so`) installs them ([`set_front_end`]) as
//! `setup_Rmainloop` hands R to the application; the robigo executable
//! installs none, and every call site then does what robigo's own front end
//! does (one load of an empty cell).
//!
//! The callbacks are process globals in GNU R, so this is one per process,
//! read at every call as GNU R reads the pointers: an application may
//! change them at any time.
use crate::RResult;
use crate::isolate::Cx;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

/// A callback of the application's front end as the runtime calls it: a C
/// function of one data word, called from a bounded
/// [`crate::NativeTransition::Host`] transition ([`Cx::transition_host`]),
/// so that the application's code under it may call back into R through
/// the C API, or raise an R error, which then lands at the call. C, not
/// Rust: no Rust frame lies between the transition's trampoline and the
/// application's code, which a jump out of it would skip.
pub type HostFn = unsafe extern "C" fn(*mut c_void) -> usize;

pub struct FrontEnd {
    /// `R_ShowMessage(s)`: the message, a NUL-terminated string.
    pub show_message: HostFn,
    pub reset_console: HostFn,
    pub flush_console: HostFn,
    pub clearerr_console: HostFn,
    /// `R_Busy(which)`: `which` as the word.
    pub busy: HostFn,
    pub process_events: HostFn,
    /// Whether `R_ProcessEvents()` currently has a non-default host callback
    /// installed (`ptr_R_ProcessEvents != NULL` or `R_PolledEvents != nop`).
    /// Reads pointers only: no callback runs.
    pub has_process_events: fn() -> bool,
    /// `R_CleanUp(saveact, status, runLast)` when the application replaced
    /// `ptr_R_CleanUp`: its callback, then the process's end; returns when
    /// the pointer is still `Rf_initialize_R`'s default (robigo's own
    /// clean-up is the caller's to run). A [`CleanUpArgs`].
    pub clean_up: HostFn,
    pub reader_bypass: fn() -> Option<&'static str>,
    pub read_console: HostFn,
    pub unhonoured: fn(Unhonoured) -> Option<&'static str>,
}

#[repr(C)]
pub struct CleanUpArgs {
    pub saveact: c_int,
    pub status: c_int,
    pub run_last: c_int,
}

/// [`FrontEnd::read_console`]'s data (robigo-libr's `embed.c` declares the
/// same struct): `R_ReadConsole`'s arguments, then what the callback
/// returned (`n`) and whether it ran (`used`, 0 when `ptr_R_ReadConsole`
/// is the default).
#[repr(C)]
pub struct ReadConsoleArgs {
    pub prompt: *const c_char,
    pub buf: *mut c_void,
    pub len: c_int,
    pub hist: c_int,
    pub used: c_int,
    pub n: c_int,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unhonoured {
    ShowFiles,
    EditFile,
}

static FRONT_END: OnceLock<FrontEnd> = OnceLock::new();

pub fn set_front_end(fe: FrontEnd) {
    let _ = FRONT_END.set(fe);
}

#[inline]
pub fn front_end() -> Option<&'static FrontEnd> {
    FRONT_END.get()
}

impl Cx {
    #[allow(unsafe_code)]
    fn front_end_call(&mut self, pick: impl FnOnce(&'static FrontEnd) -> HostFn, data: *mut c_void) -> RResult<bool> {
        let Some(fe) = front_end() else {
            return Ok(false);
        };
        // SAFETY: a FrontEnd's callbacks are C functions of one data word
        // (robigo-libr's embed.c dispatchers); `data` is what the field's
        // contract names, alive in the caller's frame for the call; the
        // word they return is no object.
        unsafe { self.transition_host(pick(fe), data) }?;
        Ok(true)
    }

    // R: unix/system.c:R_ShowMessage
    pub fn front_end_show_message(&mut self, s: Option<&CStr>) -> RResult<bool> {
        self.front_end_call(|fe| fe.show_message, s.map_or(std::ptr::null_mut(), |s| s.as_ptr().cast_mut().cast()))
    }

    // R: errors.c:jump_to_top_ex
    pub fn reset_console(&mut self) -> RResult<()> {
        self.flush_console();
        if self.front_end_call(|fe| fe.reset_console, std::ptr::null_mut())? {
            self.front_end_call(|fe| fe.flush_console, std::ptr::null_mut())?;
            self.front_end_call(|fe| fe.clearerr_console, std::ptr::null_mut())?;
        }
        Ok(())
    }

    // R: unix/system.c:R_ClearerrConsole
    pub fn r_clearerr_console(&mut self) -> RResult<()> {
        self.front_end_call(|fe| fe.clearerr_console, std::ptr::null_mut()).map(drop)
    }

    // R: unix/system.c:R_FlushConsole
    pub fn r_flush_console(&mut self) -> RResult<()> {
        self.flush_console();
        self.front_end_call(|fe| fe.flush_console, std::ptr::null_mut()).map(drop)
    }

    // R: unix/system.c:R_Busy
    pub fn r_busy(&mut self, which: c_int) -> RResult<()> {
        self.front_end_call(|fe| fe.busy, which as isize as *mut c_void).map(drop)
    }

    /// `R_ProcessEvents()`'s callbacks (`ptr_R_ProcessEvents`,
    /// `R_PolledEvents`), when there is a front end with an active callback;
    /// the time limits are [`Cx::check_user_interrupt`]'s.
    // R: unix/sys-unix.c:R_ProcessEvents
    pub fn process_events(&mut self) -> RResult<()> {
        if front_end().is_none_or(|fe| !(fe.has_process_events)()) {
            return Ok(());
        }
        self.front_end_call(|fe| fe.process_events, std::ptr::null_mut()).map(drop)
    }

    // R: unix/system.c:R_CleanUp
    pub fn front_end_clean_up(&mut self, saveact: c_int, status: c_int, run_last: bool) -> RResult<()> {
        let mut a = CleanUpArgs { saveact, status, run_last: c_int::from(run_last) };
        self.front_end_call(|fe| fe.clean_up, (&raw mut a).cast()).map(drop)
    }

    /// # Safety
    /// As `R_ReadConsole`'s: `prompt` a NUL-terminated string, `buf` `len`
    /// writable bytes.
    // R: unix/system.c:R_ReadConsole
    #[allow(unsafe_code)]
    pub unsafe fn front_end_read_console(
        &mut self,
        prompt: *const c_char,
        buf: *mut c_void,
        len: c_int,
        hist: c_int,
    ) -> RResult<Option<c_int>> {
        let mut a = ReadConsoleArgs { prompt, buf, len, hist, used: 0, n: 0 };
        if !self.front_end_call(|fe| fe.read_console, (&raw mut a).cast())? {
            return Ok(None);
        }
        Ok((a.used != 0).then_some(a.n))
    }

    // R: unix/sys-std.c:Rstd_ReadConsole
    pub fn check_console_reader(&mut self) -> crate::RResult<()> {
        match front_end().and_then(|fe| (fe.reader_bypass)()) {
            None => Ok(()),
            Some(name) => {
                Err(self
                    .error(&format!("robigo: reading the console with an application's {name} is not implemented yet")))
            }
        }
    }

    pub fn check_front_end(&mut self, which: Unhonoured) -> crate::RResult<()> {
        match front_end().and_then(|fe| (fe.unhonoured)(which)) {
            None => Ok(()),
            Some(name) => Err(self.error(&format!("robigo: an application's {name} is not implemented yet"))),
        }
    }
}
