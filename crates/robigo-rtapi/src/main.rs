//! `robigo-rt`: G3's runtime binary (thin wrapper over [`robigo_rtapi::cli`]).

#![cfg_attr(test, allow(clippy::disallowed_methods))] // inputs: unit tests read the machine directly, no start
#![deny(unsafe_code)]

/// The commit this binary was built from (`build.rs`'s `ROBIGO_RT_COMMIT`), as
/// a marker in the file that `scripts/rt-builder.sh` reads.
#[used]
static BUILD_COMMIT: [u8; 64] = robigo_rtapi::cli::build_commit(match option_env!("ROBIGO_RT_COMMIT") {
    Some(c) => c,
    None => "unknown",
});

// Rebuild when another checkout built last in a shared target directory.
const _: Option<&str> = option_env!("ROBIGO_WORKTREE");

fn main() -> ! {
    // SAFETY: called once at process startup on the main thread before any
    // other thread exists.
    #[allow(unsafe_code)]
    unsafe {
        robigo_rtapi::cli::run_main(robigo_rtapi::cli::CliMeta {
            name: "robigo-rt",
            version: env!("CARGO_PKG_VERSION"),
            build_id: env!("ROBIGO_BUILD_ID"),
        })
    }
}
