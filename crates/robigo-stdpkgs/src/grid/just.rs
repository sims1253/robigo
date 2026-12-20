//! Pure-Rust port of GNU R 4.6.2's `grid/src/just.c`.

#[inline]
pub(crate) fn justify_x(x: f64, width: f64, hjust: f64) -> f64 {
    x - width * hjust
}

#[inline]
pub(crate) fn justify_y(y: f64, height: f64, vjust: f64) -> f64 {
    y - height * vjust
}

#[inline]
pub(crate) fn justification(width: f64, height: f64, hjust: f64, vjust: f64) -> (f64, f64) {
    (-width * hjust, -height * vjust)
}
