//! PORT optimization library (nlminb & nls algorithm="port").
//!
//! Pure-Rust, 100% safe port of GNU R 4.6.2 `src/library/stats/src/portsrc.f`
//! and the pure-numeric helpers from `port.c`.

pub mod assess;
pub mod drivers;
pub mod linalg;
pub mod n2g;
pub mod trust;
pub mod util;

pub use drivers::{drmnf, drmnfb, drmng, drmngb, drmnh, drmnhb, nlminb_iterate};
pub use n2g::{drn2g, drn2gb, nlsb_iterate};
pub use util::{
    NoopPortCallbacks, PortCallbacks, dd7tpr, divset, dr7mdc, dv2axy, dv2nrm, dv7cpy, dv7dfl, dv7ipr, dv7prm, dv7scl,
    dv7scp, dv7swp, i7copy, i7pnvr,
};
