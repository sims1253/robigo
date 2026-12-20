//! Canonical `--vanilla` start audit for untraced heap-address words (G6 #1235).
//!
//! Boots each of the three canonical `--vanilla` configurations:
//! 1. `R_DEFAULT_PACKAGES=NULL` (base only),
//! 2. `R_DEFAULT_PACKAGES=utils,stats`,
//! 3. `R_DEFAULT_PACKAGES` unset (GNU R's default six packages:
//!    `datasets`, `utils`, `grDevices`, `graphics`, `stats`, `methods`).
//!
//! Each start runs the boot-boundary freeze collection, then audits both the
//! live heap (`Cx::audit_heap`) and the written heap image body
//! (`Cx::audit_written_body`) for any 8-byte-aligned word holding a
//! heap/shared/symbol/image address that is missing from the pointer
//! relocation bitmap.
//!
//! Each test runs in its own child process via [`common::booted`] so the
//! environment (`R_DEFAULT_PACKAGES`, `etc/Renviron`, `ROBIGO_GC_*`) is clean
//! and isolated.

#![cfg(all(target_os = "linux", not(miri)))]
#![allow(clippy::undocumented_unsafe_blocks)]

mod common;
use common::*;
use robigo_heap::image::Spec;
use robigo_rtcore::{Console, OwnedIsolate, SharedBuf};

/// Boot a clean `--vanilla` session with `default_packages` (`Some("NULL")`,
/// `Some("utils,stats")`, or `None` for the default six packages) and run one
/// post-boundary collection so the boot freeze completes.
fn boot_vanilla(default_packages: Option<&str>) -> (OwnedIsolate, SharedBuf, SharedBuf) {
    let home = boot_home();
    // SAFETY: this process is a single-threaded child of `common::booted`,
    // before any isolate is created.
    unsafe {
        for &k in db_tree::MODE_VARS {
            std::env::remove_var(k);
        }
        match default_packages {
            Some(v) => std::env::set_var("R_DEFAULT_PACKAGES", v),
            None => std::env::remove_var("R_DEFAULT_PACKAGES"),
        }
        // `--vanilla` implies `--no-environ` (`environ = false`): only system
        // `etc/Renviron` runs, not site/user Renviron.
        robigo_rtapi::boot::prepare_env(&home, false);
    }
    let (console, out, err) = Console::capture();
    let setup = robigo_rtapi::boot::Setup {
        home: &home,
        no_echo: true,
        quiet: true,
        interactive: false,
        command_args: None,
        engine: robigo_rtapi::boot::Engine::Forced(None),
        console: Some(console),
        sigint: false,
        site_file: false,
        init_file: false,
        restore: false,
        c_stack: None,
        heap: None,
        process_runtime: false,
        inputs: None,
        start_image: None,
    };
    let begun = unsafe { robigo_rtapi::boot::begin(setup) }.unwrap_or_else(|e| {
        panic!(
            "vanilla boot ({default_packages:?}) failed: {e:?}\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.take()),
            String::from_utf8_lossy(&err.take())
        )
    });
    let mut iso = begun.iso;
    iso.cx().flush_console();
    let (o, e) = (out.take(), err.take());
    assert!(
        begun.started == robigo_rtapi::boot::Started::Ready && o.is_empty() && e.is_empty(),
        "vanilla boot ({default_packages:?}) was not clean: {:?}\nstdout:\n{}\nstderr:\n{}",
        begun.started,
        String::from_utf8_lossy(&o),
        String::from_utf8_lossy(&e)
    );
    // Complete the boot-boundary freeze so frozen and ordinary segments are
    // both populated exactly as a start image captures them.
    iso.cx().collect();
    iso.cx().flush_console();
    let (o, e) = (out.take(), err.take());
    assert!(
        o.is_empty() && e.is_empty(),
        "vanilla start ({default_packages:?}) wrote to the console during the boot freeze:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&o),
        String::from_utf8_lossy(&e)
    );
    assert!(iso.cx().frozen_count() > 0, "boot freeze froze nothing for {default_packages:?}");
    (iso, out, err)
}

fn check_canonical(label: &str, default_packages: Option<&str>, expected_packages: &[&str]) {
    let (mut iso, out, err) = boot_vanilla(default_packages);
    let cx = iso.cx();

    // Confirm the expected packages are attached on the search path.
    let search = run_in(cx, "search()").expect("search() failed");
    let Val::Str(attached) = search else { panic!("search() returned {search:?}") };
    for pkg in expected_packages {
        assert!(attached.iter().any(|s| s == pkg), "{label}: expected {pkg} on search path, got {attached:?}");
    }

    // 1. Live heap audit across EVERY reachable object (including any
    //    image-refused kinds like rdynload weakrefs / C extptrs).
    let live = cx.audit_heap();
    eprintln!(
        "[{label}] live audit: objects={}, symbols={}, words_scanned={}, traced_words={}, \
         untraced={}, atomic_payload_hits={}, refusals={:?}",
        live.objects,
        live.symbols,
        live.words_scanned,
        live.traced_words,
        live.untraced.len(),
        live.atomic_payload_hits.len(),
        live.refusals,
    );
    assert!(
        live.untraced.is_empty(),
        "[{label}] live heap has {} untraced heap-address word(s); first 10: {:#?}",
        live.untraced.len(),
        &live.untraced[..live.untraced.len().min(10)]
    );
    assert!(
        live.atomic_payload_hits.is_empty(),
        "[{label}] live heap has {} atomic payload collision(s): {:#?}",
        live.atomic_payload_hits.len(),
        &live.atomic_payload_hits[..live.atomic_payload_hits.len().min(10)]
    );

    // 2. Written heap image body scan across EVERY segment (Shared, Symbols,
    //    Names, Frozen, Ordinary, Large) and EVERY 8-byte-aligned word against
    //    both the pointer relocation bitmap (`[link_base, link_base + body_len)`)
    //    and the writer's live heap/shared/symbol address ranges.
    let spec = Spec::new([0x12; 32], [0x34; 16], cx.numeric_policy());
    let written = cx
        .audit_written_body(&spec)
        .unwrap_or_else(|r| panic!("[{label}] audit_written_body failed unexpectedly: {r}"));
    eprintln!(
        "[{label}] written-body audit: image_bytes={}, objects={}, words_scanned={}, bitmap_words={}, \
         binary_words={}, untraced={}, atomic_payload_hits={}, stale_writer_words={}",
        written.image_bytes,
        written.body.objects,
        written.body.words_scanned,
        written.body.bitmap_words,
        written.body.binary_words,
        written.body.untraced.len(),
        written.body.atomic_payload_hits.len(),
        written.stale_writer_words.len(),
    );
    assert!(written.body.objects >= live.objects, "[{label}] written body missed objects");
    assert!(written.body.bitmap_words > 0, "[{label}] written body has empty pointer bitmap");
    assert!(
        written.body.untraced.is_empty(),
        "[{label}] written image body has {} untraced in-range word(s); first 10: {:#?}",
        written.body.untraced.len(),
        &written.body.untraced[..written.body.untraced.len().min(10)]
    );
    assert!(
        written.body.atomic_payload_hits.is_empty(),
        "[{label}] written image body has {} atomic payload hit(s): {:#?}",
        written.body.atomic_payload_hits.len(),
        &written.body.atomic_payload_hits[..written.body.atomic_payload_hits.len().min(10)]
    );
    assert!(
        written.stale_writer_words.is_empty(),
        "[{label}] written image body has {} stale writer-heap word(s); first 10: {:#?}",
        written.stale_writer_words.len(),
        &written.stale_writer_words[..written.stale_writer_words.len().min(10)]
    );
    cx.flush_console();
    let (o, e) = (out.take(), err.take());
    assert!(
        o.is_empty() && e.is_empty(),
        "[{label}] wrote to the console during audit:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&o),
        String::from_utf8_lossy(&e)
    );
}

#[test]
fn canonical_vanilla_null_start_has_zero_untraced_words() {
    booted(|| {
        check_canonical("vanilla-NULL", Some("NULL"), &["package:base"]);
    });
}

#[test]
fn canonical_vanilla_utils_stats_start_has_zero_untraced_words() {
    booted(|| {
        check_canonical("vanilla-utils-stats", Some("utils,stats"), &["package:utils", "package:stats"]);
    });
}

#[test]
fn canonical_vanilla_default_six_start_has_zero_untraced_words() {
    booted(|| {
        check_canonical(
            "vanilla-default-6",
            None,
            &[
                "package:datasets",
                "package:utils",
                "package:grDevices",
                "package:graphics",
                "package:stats",
                "package:methods",
            ],
        );
    });
}
