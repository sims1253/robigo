//! Double operations with the NaN payload x86-64 SSE gives the compiled C:
//! robigo-numerics' [`sse`](robigo_numerics::sse), which its own ports of
//! GNU R's C (`%%`, `%/%`) use too.
pub use robigo_numerics::sse::{INDEFINITE, add, div, hw_add, hw_div, hw_mul, hw_sub, libm2, mul, quiet, sub};
