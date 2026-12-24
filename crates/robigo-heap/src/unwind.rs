#[cfg(not(robigo_no_c))]
mod c;
#[cfg(not(robigo_no_c))]
pub use c::*;
#[cfg(robigo_no_c)]
mod none;
#[cfg(robigo_no_c)]
pub use none::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Ret6 {
    Word = 0,
    Double = 1,
    Complex = 2,
    Void = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ret65 {
    Object,
    Void,
}
