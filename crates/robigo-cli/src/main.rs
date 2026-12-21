//! `robigo`: the R language runtime binary (G3, `docs/g3.md` §14.2), sharing
//! its front end with `robigo-rt` via [`robigo_rtapi::cli`] and
//! [`robigo_session`].

#![deny(unsafe_code)]

/// The commit this binary was built from (`build.rs`'s `ROBIGO_RT_COMMIT`), as
/// a marker in the file that `scripts/rt-builder.sh` reads so `rt-home-db.sh`
/// can build trees with `robigo`.
#[used]
static BUILD_COMMIT: [u8; 64] = robigo_session::build_commit(match option_env!("ROBIGO_RT_COMMIT") {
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
        robigo_rtapi::cli::run_main(robigo_session::CliMeta {
            name: "robigo",
            version: env!("CARGO_PKG_VERSION"),
            build_id: env!("ROBIGO_BUILD_ID"),
        })
    }
}
