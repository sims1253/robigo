use super::relop::NA_LOGICAL;

pub const NA: i32 = NA_LOGICAL;

// R: logic.c:binaryLogic
#[inline(always)]
pub fn and(x: i32, y: i32) -> i32 {
    if x == 0 || y == 0 {
        0
    } else if x == NA_LOGICAL || y == NA_LOGICAL {
        NA_LOGICAL
    } else {
        1
    }
}

// R: logic.c:binaryLogic
#[inline(always)]
pub fn or(x: i32, y: i32) -> i32 {
    if (x != NA_LOGICAL && x != 0) || (y != NA_LOGICAL && y != 0) {
        1
    } else if x == 0 && y == 0 {
        0
    } else {
        NA_LOGICAL
    }
}

// R: logic.c:lunary
#[inline(always)]
pub fn not(x: i32) -> i32 {
    if x == NA_LOGICAL { NA_LOGICAL } else { (x == 0) as i32 }
}

// R: logic.c:lunary
#[inline(always)]
pub fn not_real(x: f64) -> i32 {
    if x.is_nan() { NA_LOGICAL } else { (x == 0.0) as i32 }
}

// R: coerce.c:LogicalFromReal
#[inline(always)]
pub fn from_real(x: f64) -> i32 {
    if x.is_nan() { NA_LOGICAL } else { (x != 0.0) as i32 }
}

// R: coerce.c:LogicalFromInteger
#[inline(always)]
pub fn from_int(x: i32) -> i32 {
    if x == NA_LOGICAL { NA_LOGICAL } else { (x != 0) as i32 }
}
