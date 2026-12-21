//! robigo-session: typed session configuration, hook-layer assembly,
//! environment/Renviron preparation, platform stack/signal helpers, and shared
//! front-end metadata used by `robigo-rtapi`, `robigo-cli`, and `robigo-libr`.
//!
//! `robigo-session` sits between `robigo-rt` and `robigo-rtapi` in the runtime
//! dependency DAG, denying `unsafe_code` at the crate root so every front-end
//! and session startup boundary is cleanly typed and audited.

#![cfg_attr(test, allow(clippy::disallowed_methods))]
#![deny(unsafe_code)]

pub mod env;
pub mod hooks;
pub mod meta;
pub mod platform;
pub mod renviron;
pub mod session;

pub use env::{export_r_home, prepare_env};
pub use hooks::SessionHooks;
pub use meta::{CliMeta, build_commit, r_version_banner};
pub use platform::{init_cstack_globals, install_sigint, read_cstack_globals, stack_bounds};
pub use session::{
    Begun, BootOpts, CStack, Engine, EnvLocale, HeapParams, HostBindings, PreRtState, SessionBuilder, SessionConfig,
    StartError, Started, apply_process_state_post_rt, apply_process_state_pre_rt, arm_post_boundary, bind_host,
    check_env_locale, deferred_locale_warnings, new_isolate,
};
