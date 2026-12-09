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

use crate::isolate::Cx;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

/// The front end's callbacks, as robigo-libr dispatches them through the
/// application's pointers (each reads its pointer at the call).
pub struct FrontEnd {
    /// `R_ShowMessage(s)`.
    pub show_message: fn(&CStr),
    /// `R_ResetConsole()`.
    pub reset_console: fn(),
    /// `R_FlushConsole()`.
    pub flush_console: fn(),
    /// `R_ClearerrConsole()`.
    pub clearerr_console: fn(),
    /// `R_Busy(which)`.
    pub busy: fn(c_int),
    /// `R_ProcessEvents()`'s callbacks: `ptr_R_ProcessEvents`, then
    /// `R_PolledEvents`.
    pub process_events: fn(),
    /// `R_CleanUp(saveact, status, runLast)` when the application replaced
    /// `ptr_R_CleanUp`: its callback, then the process's end; returns when
    /// the pointer is still `Rf_initialize_R`'s default (robigo's own
    /// clean-up is the caller's to run).
    pub clean_up: fn(c_int, c_int, c_int),
    /// The first of the application's settings that robigo's console reader
    /// (`Rstd_ReadConsole`'s port) does not honour, by its C name
    /// (`ptr_R_ReadConsole`, `R_timeout_handler`, ...), or `None`.
    pub reader_bypass: fn() -> Option<&'static str>,
    /// `R_ReadConsole(prompt, buf, len, addtohistory)` through the
    /// application's `ptr_R_ReadConsole`, or `None` when it is still
    /// `Rf_initialize_R`'s default (robigo's reader).
    ///
    /// # Safety
    /// As `R_ReadConsole`'s: `prompt` a NUL-terminated string, `buf` `len`
    /// writable bytes.
    pub read_console: unsafe fn(*const c_char, *mut c_void, c_int, c_int) -> Option<c_int>,
    /// Whether the application set `ptr_R_ShowFiles` (`file.show`) or
    /// `ptr_R_EditFile` (`edit`), which robigo does not call yet: the name
    /// of the first, or `None`.
    pub unhonoured: fn(Unhonoured) -> Option<&'static str>,
}

/// The callbacks robigo has no call through yet ([`FrontEnd::unhonoured`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unhonoured {
    /// `file.show`'s `R_ShowFiles`.
    ShowFiles,
    /// `edit`'s `ptr_R_EditFile`.
    EditFile,
}

static FRONT_END: OnceLock<FrontEnd> = OnceLock::new();

/// Install the process's front end (robigo-libr, once). A second call
/// leaves the first.
pub fn set_front_end(fe: FrontEnd) {
    let _ = FRONT_END.set(fe);
}

/// The process's front end, if an embedding application has one.
#[inline]
pub fn front_end() -> Option<&'static FrontEnd> {
    FRONT_END.get()
}

impl Cx {
    /// Run `f` with the capability suspended (the callback may call back
    /// into R through the C API).
    fn front_end_call<R>(&mut self, f: impl FnOnce(&'static FrontEnd) -> R) -> Option<R> {
        let fe = front_end()?;
        Some(self.call_out(|_| f(fe)))
    }

    /// `R_ShowMessage(s)` through the application's callback: false when
    /// there is no front end (the caller shows it on the console).
    pub fn front_end_show_message(&mut self, s: &CStr) -> bool {
        self.front_end_call(|fe| (fe.show_message)(s)).is_some()
    }

    /// `jump_to_top_ex`'s `R_ResetConsole(); R_FlushConsole();
    /// R_ClearerrConsole();`: the console's output flushed, then the
    /// application's callbacks.
    // R: errors.c:jump_to_top_ex
    pub fn reset_console(&mut self) {
        self.flush_console();
        self.front_end_call(|fe| {
            (fe.reset_console)();
            (fe.flush_console)();
            (fe.clearerr_console)();
        });
    }

    /// `R_FlushConsole()`: the console's output flushed, then the
    /// application's callback (`flush.console()`).
    // R: unix/system.c:R_FlushConsole
    pub fn r_flush_console(&mut self) {
        self.flush_console();
        self.front_end_call(|fe| (fe.flush_console)());
    }

    /// `R_Busy(which)`: the application's callback (none in the executable,
    /// whose `Rstd_Busy` does nothing).
    // R: unix/system.c:R_Busy
    pub fn r_busy(&mut self, which: c_int) {
        self.front_end_call(|fe| (fe.busy)(which));
    }

    /// `R_ProcessEvents()`'s callbacks (`ptr_R_ProcessEvents`,
    /// `R_PolledEvents`), when there is a front end; the time limits are
    /// [`Cx::check_user_interrupt`]'s.
    // R: unix/sys-unix.c:R_ProcessEvents
    pub fn process_events(&mut self) {
        self.front_end_call(|fe| (fe.process_events)());
    }

    /// `R_CleanUp(saveact, status, runLast)` through the application's
    /// `ptr_R_CleanUp`, which ends the process; returns when there is no
    /// front end or the pointer is the default (robigo's clean-up follows).
    // R: unix/system.c:R_CleanUp
    pub fn front_end_clean_up(&mut self, saveact: c_int, status: c_int, run_last: bool) {
        self.front_end_call(|fe| (fe.clean_up)(saveact, status, c_int::from(run_last)));
    }

    /// Refuse to read the console with robigo's reader when the
    /// application's front end has settings it would bypass
    /// ([`FrontEnd::reader_bypass`]): GNU R's reader would call them.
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

    /// Refuse what calls `which` in GNU R when the application set it
    /// ([`FrontEnd::unhonoured`]).
    pub fn check_front_end(&mut self, which: Unhonoured) -> crate::RResult<()> {
        match front_end().and_then(|fe| (fe.unhonoured)(which)) {
            None => Ok(()),
            Some(name) => Err(self.error(&format!("robigo: an application's {name} is not implemented yet"))),
        }
    }
}
