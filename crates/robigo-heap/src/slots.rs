use crate::layout::node;
pub use crate::layout::slots::*;

pub use crate::flags::SLOTS;

pub const KIND_MASK: u64 = 0xF;

pub const VALUE: u64 = 0;
pub const REAL: u64 = 1;
pub const INT: u64 = 2;
pub const LGL: u64 = 3;
pub const UNBOUND: u64 = 4;
pub const DELAYED: u64 = 5;
pub const FORCED: u64 = 6;
pub const ACTIVE: u64 = 7;
pub const CELL: u64 = 8;
pub const ALIAS: u64 = 9;

pub const META_LOCKED: u64 = 1 << 32;
pub const META_PENDING: u64 = 1 << 33;
pub const META_MISSING_SHIFT: u32 = 34;
pub const META_PRSEEN_SHIFT: u32 = 36;
pub const META_ORIGIN_SELF: u64 = 1 << 38;
pub const META_BYTECODE: u64 = 1 << 39;
pub const META_ALIASED: u64 = 1 << 40;
pub const META_STAMP: u64 = 0xFFFF_FFFF;

pub use crate::extra::env::CALL_LIVE;

#[inline]
pub const fn frame_cells(capacity: usize) -> usize {
    (frame_bytes(capacity) - node::size(crate::types::ENVSXP)) / 8
}

#[inline(always)]
pub const fn val_traced(kind: u64) -> bool {
    matches!(kind, VALUE | DELAYED | FORCED | ACTIVE | CELL | ALIAS)
}

#[inline(always)]
pub const fn aux_traced(kind: u64) -> bool {
    matches!(kind, DELAYED | FORCED)
}
