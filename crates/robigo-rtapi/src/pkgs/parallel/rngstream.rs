//! L'Ecuyer-CMRG RNG stream advancement (`nextStream`, `nextSubStream`).
//!
//! Ported directly from GNU R 4.6.2 `src/library/parallel/src/rngstream.c`.

use crate::pkgs::copy_vec;
use robigo_rtcore::Sexp;

const M1: u64 = 4_294_967_087;
const M2: u64 = 4_294_944_443;

const A1P76: [[u64; 3]; 3] = [
    [82_758_667, 1_871_391_091, 4_127_413_238],
    [3_672_831_523, 69_195_019, 1_871_391_091],
    [3_672_091_415, 3_528_743_235, 69_195_019],
];

const A2P76: [[u64; 3]; 3] = [
    [1_511_326_704, 3_759_209_742, 1_610_795_712],
    [4_292_754_251, 1_511_326_704, 3_889_917_532],
    [3_859_662_829, 4_292_754_251, 3_708_466_080],
];

const A1P127: [[u64; 3]; 3] = [
    [2_427_906_178, 3_580_155_704, 949_770_784],
    [226_153_695, 1_230_515_664, 3_580_155_704],
    [1_988_835_001, 986_791_581, 1_230_515_664],
];

const A2P127: [[u64; 3]; 3] = [
    [1_464_411_153, 277_697_599, 1_610_723_613],
    [32_183_930, 1_464_411_153, 1_022_607_788],
    [2_824_425_944, 32_183_930, 2_093_834_863],
];

fn advance_seed(x: &[i32], a1: &[[u64; 3]; 3], a2: &[[u64; 3]; 3]) -> [i32; 7] {
    let mut seed = [0u64; 6];
    let mut nseed = [0u64; 6];
    for i in 0..6 {
        seed[i] = x[i + 1] as u32 as u64;
    }
    for i in 0..3 {
        let mut tmp = 0u64;
        for j in 0..3 {
            tmp += a1[i][j] * seed[j];
            tmp %= M1;
        }
        nseed[i] = tmp;
    }
    for i in 0..3 {
        let mut tmp = 0u64;
        for j in 0..3 {
            tmp += a2[i][j] * seed[j + 3];
            tmp %= M2;
        }
        nseed[i + 3] = tmp;
    }
    let mut ans = [0i32; 7];
    ans[0] = x[0];
    for i in 0..6 {
        ans[i + 1] = nseed[i] as u32 as i32;
    }
    ans
}

crate::entry! {
    /// `nextStream(x)`: advance L'Ecuyer-CMRG seed by 2^127 steps.
    // R: parallel/src/rngstream.c:nextStream
    [1] fn robigo_rtapi_parallel_nextStream(x: Sexp) -> Sexp => |cx, s| {
        crate::memory::safepoint(cx)?;
        let sl = match x.bind(cx).as_vector::<i32>() {
            Some(v) => copy_vec(v),
            None => return Err(cx.error("invalid seed vector")),
        };
        if sl.len() < 7 {
            return Err(cx.error("invalid seed vector"));
        }
        let out = advance_seed(&sl, &A1P127, &A2P127);
        let res = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&out)?.finish().into())))?;
        Ok(res.bind(cx).sexp())
    }

    /// `nextSubStream(x)`: advance L'Ecuyer-CMRG seed by 2^76 steps.
    // R: parallel/src/rngstream.c:nextSubStream
    [1] fn robigo_rtapi_parallel_nextSubStream(x: Sexp) -> Sexp => |cx, s| {
        crate::memory::safepoint(cx)?;
        let sl = match x.bind(cx).as_vector::<i32>() {
            Some(v) => copy_vec(v),
            None => return Err(cx.error("invalid seed vector")),
        };
        if sl.len() < 7 {
            return Err(cx.error("invalid seed vector"));
        }
        let out = advance_seed(&sl, &A1P76, &A2P76);
        let res = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&out)?.finish().into())))?;
        Ok(res.bind(cx).sexp())
    }
}
