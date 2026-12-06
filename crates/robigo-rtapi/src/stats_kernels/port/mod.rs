//! PORT optimization library (nlminb & nls algorithm="port").
//!
//! Pure-Rust, 100% safe port of the complete transitive call graph from
//! GNU R 4.6.2 `src/library/stats/src/port.c` into `portsrc.f` (58 Fortran
//! units), plus the pure-numeric helpers from `port.c`. The 11 unreachable
//! sparse/separable NLS routines in `portsrc.f` (`drnsg`, `drnsgb`, `dq7rfh`,
//! `dsm`, `s7etr`, `s7rtdt`, `d7egr`, `i7do`, `m7slo`, `m7seq`, `n7msrt`) are
//! never called by R's `port.c` and are intentionally omitted.

mod assess;
mod drivers;
mod linalg;
mod n2g;
mod trust;
mod util;

pub use drivers::{drmnf, drmnfb, drmng, drmngb, drmnh, drmnhb, nlminb_iterate};
pub use n2g::{drn2g, drn2gb, nlsb_iterate};
pub use util::{
    NoopPortCallbacks, PortCallbacks, dd7tpr, divset, dr7mdc, dv2axy, dv2nrm, dv7cpy, dv7dfl, dv7ipr, dv7prm, dv7scl,
    dv7scp, dv7swp, i7copy, i7pnvr,
};
