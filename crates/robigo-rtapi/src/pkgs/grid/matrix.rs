//! Pure-Rust port of GNU R 4.6.2's `grid/src/matrix.c`.
//!
//! 2D affine transformations (translation, scaling, rotation) represented as
//! 3x3 row-vector matrices `LTransform = [[f64; 3]; 3]` and homogeneous
//! locations `LLocation = [f64; 3]`.

use robigo_rtcore::{Cx, RResult};

pub(crate) type LTransform = [[f64; 3]; 3];
pub(crate) type LLocation = [f64; 3];

#[inline]
pub(crate) fn location_x(l: LLocation) -> f64 {
    l[0]
}

#[inline]
pub(crate) fn location_y(l: LLocation) -> f64 {
    l[1]
}

#[inline]
pub(crate) fn identity() -> LTransform {
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
}

// R: grid/src/matrix.c:invTransform
pub(crate) fn inv_transform(cx: &mut Cx, t: &LTransform) -> RResult<LTransform> {
    let det = t[0][0] * (t[2][2] * t[1][1] - t[2][1] * t[1][2]) - t[1][0] * (t[2][2] * t[0][1] - t[2][1] * t[0][2])
        + t[2][0] * (t[1][2] * t[0][1] - t[1][1] * t[0][2]);
    if det == 0.0 {
        return Err(cx.error("singular transformation matrix"));
    }
    let mut invt = [[0.0; 3]; 3];
    invt[0][0] = 1.0 / det * (t[2][2] * t[1][1] - t[2][1] * t[1][2]);
    invt[0][1] = -1.0 / det * (t[2][2] * t[0][1] - t[2][1] * t[0][2]);
    invt[0][2] = 1.0 / det * (t[1][2] * t[0][1] - t[1][1] * t[0][2]);
    invt[1][0] = -1.0 / det * (t[2][2] * t[1][0] - t[2][0] * t[1][2]);
    invt[1][1] = 1.0 / det * (t[2][2] * t[0][0] - t[2][0] * t[0][2]);
    invt[1][2] = -1.0 / det * (t[1][2] * t[0][0] - t[1][0] * t[0][2]);
    invt[2][0] = 1.0 / det * (t[2][1] * t[1][0] - t[2][0] * t[1][1]);
    invt[2][1] = -1.0 / det * (t[2][1] * t[0][0] - t[2][0] * t[0][1]);
    invt[2][2] = 1.0 / det * (t[1][1] * t[0][0] - t[1][0] * t[0][1]);
    Ok(invt)
}

#[inline]
pub(crate) fn translation(tx: f64, ty: f64) -> LTransform {
    let mut m = identity();
    m[2][0] = tx;
    m[2][1] = ty;
    m
}

#[inline]
pub(crate) fn rotation(theta: f64) -> LTransform {
    let thetarad = theta / 180.0 * std::f64::consts::PI;
    let costheta = thetarad.cos();
    let sintheta = thetarad.sin();
    let mut m = identity();
    m[0][0] = costheta;
    m[0][1] = sintheta;
    m[1][0] = -sintheta;
    m[1][1] = costheta;
    m
}

#[inline]
pub(crate) fn multiply(m1: &LTransform, m2: &LTransform) -> LTransform {
    let mut m = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            m[i][j] = m1[i][0] * m2[0][j] + m1[i][1] * m2[1][j] + m1[i][2] * m2[2][j];
        }
    }
    m
}

#[inline]
pub(crate) fn location(x: f64, y: f64) -> LLocation {
    [x, y, 1.0]
}

#[inline]
pub(crate) fn trans(vin: LLocation, m: &LTransform) -> LLocation {
    [
        vin[0] * m[0][0] + vin[1] * m[1][0] + vin[2] * m[2][0],
        vin[0] * m[0][1] + vin[1] * m[1][1] + vin[2] * m[2][1],
        vin[0] * m[0][2] + vin[1] * m[1][2] + vin[2] * m[2][2],
    ]
}
