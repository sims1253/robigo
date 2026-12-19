//! Front-end `R_ProcessEvents` polling (`FRONT_END_EVENTS`) vs
//! `Cx::has_pending_interrupt` (#1238), reconciled with per-isolate interrupt
//! flags and `ProcessRuntime::claim` (#1289), and GNU R 4.6.2's
//! `R_CheckUserInterrupt` suspended-interrupt semantics (`errors.c:141-158`).
//!
//! Runs in its own integration test binary because `set_front_end` installs a
//! process-wide `OnceLock<FrontEnd>`. Not under Miri or on a target without C
//! (`robigo_no_c`): `process_events` crosses `transition_host` (`robigo_heap_try_call6`).

#![cfg(not(any(miri, robigo_no_c)))]

use robigo_rtcore::{ExitKind, FrontEnd, OwnedIsolate, ProcessRuntime, R_interrupts_pending, Unhonoured};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static HAS_CALLBACK: AtomicBool = AtomicBool::new(false);
static EVENTS_CALLS: AtomicUsize = AtomicUsize::new(0);
static TRIGGER_INTR_IN_EVENTS: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn noop_host(_data: *mut c_void) -> usize {
    0
}

unsafe extern "C" fn mock_process_events(_data: *mut c_void) -> usize {
    EVENTS_CALLS.fetch_add(1, Ordering::Relaxed);
    if TRIGGER_INTR_IN_EVENTS.swap(false, Ordering::Relaxed) {
        R_interrupts_pending.store(1, Ordering::Relaxed);
    }
    0
}

fn mock_has_process_events() -> bool {
    HAS_CALLBACK.load(Ordering::Relaxed)
}

fn mock_reader_bypass() -> Option<&'static str> {
    None
}

fn mock_unhonoured(_which: Unhonoured) -> Option<&'static str> {
    None
}

#[test]
fn front_end_events_separate_from_pending_interrupt_and_respects_suspend() {
    robigo_rtcore::set_front_end(FrontEnd {
        show_message: noop_host,
        reset_console: noop_host,
        flush_console: noop_host,
        clearerr_console: noop_host,
        busy: noop_host,
        process_events: mock_process_events,
        has_process_events: mock_has_process_events,
        clean_up: noop_host,
        reader_bypass: mock_reader_bypass,
        read_console: noop_host,
        unhonoured: mock_unhonoured,
    });

    let mut iso1 = OwnedIsolate::new();
    let mut iso2 = OwnedIsolate::new();
    assert!(ProcessRuntime::claim(&mut iso1));

    // Arm FRONT_END_EVENTS on iso1 only (as boot::begin does for an embedded session).
    iso1.cx().arm_front_end_events();

    // 1. No active callback installed (default libR.so state):
    //    neither has_pending_interrupt nor has_front_end_events is true, and
    //    check_user_interrupt skips process_events.
    HAS_CALLBACK.store(false, Ordering::Relaxed);
    EVENTS_CALLS.store(0, Ordering::Relaxed);
    assert!(!iso1.cx().has_pending_interrupt(), "FRONT_END_EVENTS must not read as a pending interrupt");
    assert!(!iso1.cx().has_front_end_events(), "inactive callback must not report active front-end events");
    iso1.cx().check_user_interrupt().expect("check_user_interrupt ok without callback");
    assert_eq!(EVENTS_CALLS.load(Ordering::Relaxed), 0);

    // 2. Active host callback installed (e.g. ptr_R_ProcessEvents set):
    //    has_pending_interrupt STILL stays false so native loops/apply can enter,
    //    while has_front_end_events is true so native poll points yield to the VM
    //    and check_user_interrupt runs the callback.
    HAS_CALLBACK.store(true, Ordering::Relaxed);
    assert!(!iso1.cx().has_pending_interrupt(), "active front-end callback is not a pending interrupt");
    assert!(iso1.cx().has_front_end_events());
    iso1.cx().check_user_interrupt().expect("check_user_interrupt ok with callback");
    assert_eq!(EVENTS_CALLS.load(Ordering::Relaxed), 1);

    // 3. Per-isolate isolation: iso2 never armed FRONT_END_EVENTS, so it sees
    //    neither front-end events nor runs process_events.
    assert!(!iso2.cx().has_pending_interrupt());
    assert!(!iso2.cx().has_front_end_events());
    iso2.cx().check_user_interrupt().expect("unarmed isolate ok");
    assert_eq!(EVENTS_CALLS.load(Ordering::Relaxed), 1);

    // 4. GNU R 4.6.2 errors.c:141-158: while interrupts are suspended,
    //    R_CheckUserInterrupt returns immediately and does NOT run R_ProcessEvents().
    iso1.cx().set_interrupts_suspended(true);
    assert!(!iso1.cx().has_pending_interrupt());
    assert!(!iso1.cx().has_front_end_events());
    iso1.cx().check_user_interrupt().expect("suspended check_user_interrupt ok");
    assert_eq!(EVENTS_CALLS.load(Ordering::Relaxed), 1, "process_events must not run while interrupts are suspended");
    iso1.cx().set_interrupts_suspended(false);
    assert!(iso1.cx().has_front_end_events());

    // 5. If ptr_R_ProcessEvents sets R_interrupts_pending = 1, the SAME
    //    check_user_interrupt poll picks it up and delivers the interrupt.
    TRIGGER_INTR_IN_EVENTS.store(true, Ordering::Relaxed);
    let err = iso1.cx().check_user_interrupt().expect_err("interrupt set in process_events must fire immediately");
    assert_eq!(EVENTS_CALLS.load(Ordering::Relaxed), 2);
    assert_eq!(iso1.cx().exit_info(&err).kind, ExitKind::Interrupt);
    iso1.cx().resolve_exit(err, None);
    assert!(!iso1.cx().has_pending_interrupt());

    // 6. Explicit pending interrupts and active time limits still report true
    //    via has_pending_interrupt even when FRONT_END_EVENTS is armed.
    HAS_CALLBACK.store(false, Ordering::Relaxed);
    iso1.cx().set_interrupt_pending();
    assert!(iso1.cx().has_pending_interrupt());
    assert!(iso1.cx().take_user_interrupt());
    assert!(!iso1.cx().has_pending_interrupt());

    iso1.cx().set_time_limit(60.0, 60.0, false);
    assert!(iso1.cx().has_pending_interrupt(), "active time limit must still report via has_pending_interrupt");
    iso1.cx().set_time_limit(-1.0, -1.0, false);
    assert!(!iso1.cx().has_pending_interrupt());

    ProcessRuntime::release(&mut iso1);
}
