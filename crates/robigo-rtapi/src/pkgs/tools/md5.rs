//! Pure-Rust port of GNU R's `tools/src/md5.c` and `tools/src/Rmd5.c`.
//!
//! Standard RFC 1321 MD5 over raw vectors and files, with GNU R's exact error
//! and warning messages.

use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, RResult, Root, Scope, Sexp};
use std::fs::File;
use std::io::Read;

// R: tools/src/md5.c:md5_init_ctx, md5_process_block, md5_process_bytes, md5_finish_ctx
struct Md5Ctx {
    state: [u32; 4],
    total: u64,
    buf: [u8; 64],
    buflen: usize,
}

impl Md5Ctx {
    #[cold]
    fn new() -> Self {
        Self { state: [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476], total: 0, buf: [0u8; 64], buflen: 0 }
    }

    #[cold]
    fn process_block(&mut self, block: &[u8; 64]) {
        let mut x = [0u32; 16];
        for i in 0..16 {
            x[i] = u32::from_le_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
        }

        let mut a = self.state[0];
        let mut b = self.state[1];
        let mut c = self.state[2];
        let mut d = self.state[3];

        macro_rules! op1 {
            ($a:ident, $b:ident, $c:ident, $d:ident, $k:expr, $s:expr, $t:expr) => {
                $a = $a.wrapping_add(($d ^ ($b & ($c ^ $d))).wrapping_add(x[$k]).wrapping_add($t));
                $a = $a.rotate_left($s).wrapping_add($b);
            };
        }
        macro_rules! op2 {
            ($a:ident, $b:ident, $c:ident, $d:ident, $k:expr, $s:expr, $t:expr) => {
                $a = $a.wrapping_add(($c ^ ($d & ($b ^ $c))).wrapping_add(x[$k]).wrapping_add($t));
                $a = $a.rotate_left($s).wrapping_add($b);
            };
        }
        macro_rules! op3 {
            ($a:ident, $b:ident, $c:ident, $d:ident, $k:expr, $s:expr, $t:expr) => {
                $a = $a.wrapping_add(($b ^ $c ^ $d).wrapping_add(x[$k]).wrapping_add($t));
                $a = $a.rotate_left($s).wrapping_add($b);
            };
        }
        macro_rules! op4 {
            ($a:ident, $b:ident, $c:ident, $d:ident, $k:expr, $s:expr, $t:expr) => {
                $a = $a.wrapping_add(($c ^ ($b | !$d)).wrapping_add(x[$k]).wrapping_add($t));
                $a = $a.rotate_left($s).wrapping_add($b);
            };
        }

        // Round 1
        op1!(a, b, c, d, 0, 7, 0xd76a_a478);
        op1!(d, a, b, c, 1, 12, 0xe8c7_b756);
        op1!(c, d, a, b, 2, 17, 0x2420_70db);
        op1!(b, c, d, a, 3, 22, 0xc1bd_ceee);
        op1!(a, b, c, d, 4, 7, 0xf57c_0faf);
        op1!(d, a, b, c, 5, 12, 0x4787_c62a);
        op1!(c, d, a, b, 6, 17, 0xa830_4613);
        op1!(b, c, d, a, 7, 22, 0xfd46_9501);
        op1!(a, b, c, d, 8, 7, 0x6980_98d8);
        op1!(d, a, b, c, 9, 12, 0x8b44_f7af);
        op1!(c, d, a, b, 10, 17, 0xffff_5bb1);
        op1!(b, c, d, a, 11, 22, 0x895c_d7be);
        op1!(a, b, c, d, 12, 7, 0x6b90_1122);
        op1!(d, a, b, c, 13, 12, 0xfd98_7193);
        op1!(c, d, a, b, 14, 17, 0xa679_438e);
        op1!(b, c, d, a, 15, 22, 0x49b4_0821);

        // Round 2
        op2!(a, b, c, d, 1, 5, 0xf61e_2562);
        op2!(d, a, b, c, 6, 9, 0xc040_b340);
        op2!(c, d, a, b, 11, 14, 0x265e_5a51);
        op2!(b, c, d, a, 0, 20, 0xe9b6_c7aa);
        op2!(a, b, c, d, 5, 5, 0xd62f_105d);
        op2!(d, a, b, c, 10, 9, 0x0244_1453);
        op2!(c, d, a, b, 15, 14, 0xd8a1_e681);
        op2!(b, c, d, a, 4, 20, 0xe7d3_fbc8);
        op2!(a, b, c, d, 9, 5, 0x21e1_cde6);
        op2!(d, a, b, c, 14, 9, 0xc337_07d6);
        op2!(c, d, a, b, 3, 14, 0xf4d5_0d87);
        op2!(b, c, d, a, 8, 20, 0x455a_14ed);
        op2!(a, b, c, d, 13, 5, 0xa9e3_e905);
        op2!(d, a, b, c, 2, 9, 0xfcef_a3f8);
        op2!(c, d, a, b, 7, 14, 0x676f_02d9);
        op2!(b, c, d, a, 12, 20, 0x8d2a_4c8a);

        // Round 3
        op3!(a, b, c, d, 5, 4, 0xfffa_3942);
        op3!(d, a, b, c, 8, 11, 0x8771_f681);
        op3!(c, d, a, b, 11, 16, 0x6d9d_6122);
        op3!(b, c, d, a, 14, 23, 0xfde5_380c);
        op3!(a, b, c, d, 1, 4, 0xa4be_ea44);
        op3!(d, a, b, c, 4, 11, 0x4bde_cfa9);
        op3!(c, d, a, b, 7, 16, 0xf6bb_4b60);
        op3!(b, c, d, a, 10, 23, 0xbebf_bc70);
        op3!(a, b, c, d, 13, 4, 0x289b_7ec6);
        op3!(d, a, b, c, 0, 11, 0xeaa1_27fa);
        op3!(c, d, a, b, 3, 16, 0xd4ef_3085);
        op3!(b, c, d, a, 6, 23, 0x0488_1d05);
        op3!(a, b, c, d, 9, 4, 0xd9d4_d039);
        op3!(d, a, b, c, 12, 11, 0xe6db_99e5);
        op3!(c, d, a, b, 15, 16, 0x1fa2_7cf8);
        op3!(b, c, d, a, 2, 23, 0xc4ac_5665);

        // Round 4
        op4!(a, b, c, d, 0, 6, 0xf429_2244);
        op4!(d, a, b, c, 7, 10, 0x432a_ff97);
        op4!(c, d, a, b, 14, 15, 0xab94_23a7);
        op4!(b, c, d, a, 5, 21, 0xfc93_a039);
        op4!(a, b, c, d, 12, 6, 0x655b_59c3);
        op4!(d, a, b, c, 3, 10, 0x8f0c_cc92);
        op4!(c, d, a, b, 10, 15, 0xffef_f47d);
        op4!(b, c, d, a, 1, 21, 0x8584_5dd1);
        op4!(a, b, c, d, 8, 6, 0x6fa8_7e4f);
        op4!(d, a, b, c, 15, 10, 0xfe2c_e6e0);
        op4!(c, d, a, b, 6, 15, 0xa301_4314);
        op4!(b, c, d, a, 13, 21, 0x4e08_11a1);
        op4!(a, b, c, d, 4, 6, 0xf753_7e82);
        op4!(d, a, b, c, 11, 10, 0xbd3a_f235);
        op4!(c, d, a, b, 2, 15, 0x2ad7_d2bb);
        op4!(b, c, d, a, 9, 21, 0xeb86_d391);

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
    }

    #[cold]
    fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.buflen > 0 {
            let take = (64 - self.buflen).min(data.len());
            self.buf[self.buflen..self.buflen + take].copy_from_slice(&data[..take]);
            self.buflen += take;
            data = &data[take..];
            if self.buflen == 64 {
                let block = self.buf;
                self.process_block(&block);
                self.buflen = 0;
            }
        }
        while data.len() >= 64 {
            let block: &[u8; 64] = data[..64].try_into().unwrap();
            self.process_block(block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buflen = data.len();
        }
    }

    #[cold]
    fn finish(mut self) -> [u8; 16] {
        let bit_len = self.total.wrapping_mul(8);
        self.buf[self.buflen] = 0x80;
        self.buflen += 1;
        if self.buflen > 56 {
            self.buf[self.buflen..64].fill(0);
            let block = self.buf;
            self.process_block(&block);
            self.buflen = 0;
        }
        self.buf[self.buflen..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_le_bytes());
        let block = self.buf;
        self.process_block(&block);

        let mut out = [0u8; 16];
        for i in 0..4 {
            out[4 * i..4 * i + 4].copy_from_slice(&self.state[i].to_le_bytes());
        }
        out
    }
}

#[cold]
fn format_hex16(digest: &[u8; 16]) -> [u8; 32] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 32];
    for (i, &b) in digest.iter().enumerate() {
        out[2 * i] = HEX[(b >> 4) as usize];
        out[2 * i + 1] = HEX[(b & 0x0f) as usize];
    }
    out
}

#[cold]
fn md5_reader(mut f: File) -> std::io::Result<[u8; 16]> {
    let mut ctx = Md5Ctx::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(ctx.finish())
}

/// `.Call(C_Rmd5, files)`
// R: tools/src/Rmd5.c:Rmd5
#[cold]
pub(crate) fn r_md5(cx: &mut Cx, s: Scope<'_>, files: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    if files.bind(cx).sexptype() == RAWSXP {
        let mut ctx = Md5Ctx::new();
        {
            let Some(v) = files.bind(cx).as_vector::<u8>() else {
                return Err(cx.error("unsupported ALTREP raw vector"));
            };
            if let Some(bytes) = v.as_slice() {
                ctx.update(bytes);
            } else {
                return Err(cx.error("unsupported ALTREP raw vector"));
            }
        }
        let hex = format_hex16(&ctx.finish());
        return crate::memory::build(cx, s, |cx| {
            let ch = cx.mk_char(&hex, Encoding::Native)?;
            let mut v = cx.alloc_vector::<Char<'_>>(1)?;
            v.set(0, ch);
            Ok(v.finish().into())
        });
    }
    if files.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("argument 'files' must be character"));
    }
    let nfiles = match files.bind(cx).as_vector::<Char<'_>>() {
        Some(v) => v.len(),
        None => return Err(cx.error("unsupported ALTREP character vector")),
    };
    let mut results: Vec<Option<[u8; 32]>> = Vec::with_capacity(nfiles);
    for i in 0..nfiles {
        let path_res = {
            let Some(v) = files.bind(cx).as_vector::<Char<'_>>() else {
                return Err(cx.error("unsupported ALTREP character vector"));
            };
            let c = v.get(i);
            if c == cx.na_string() {
                Ok(None)
            } else {
                robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                    .map(|b| Some(b.into_owned()))
                    .map_err(|m| m.to_string())
            }
        };
        let path_bytes = match path_res {
            Ok(Some(b)) => b,
            Ok(None) => {
                results.push(None);
                continue;
            }
            Err(m) => return Err(cx.error(&m)),
        };
        #[cfg(unix)]
        let path = {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            OsStr::from_bytes(&path_bytes)
        };
        match File::open(path) {
            Err(_) => results.push(None),
            Ok(f) => match md5_reader(f) {
                Ok(digest) => results.push(Some(format_hex16(&digest))),
                Err(_) => {
                    let display = String::from_utf8_lossy(&path_bytes);
                    cx.warning(&format!("md5 failed on file '{display}'"))?;
                    results.push(None);
                }
            },
        }
    }
    crate::memory::build(cx, s, |cx| {
        let mut v = cx.alloc_vector::<Char<'_>>(nfiles)?;
        for (i, item) in results.iter().enumerate() {
            match item {
                Some(hex) => {
                    let ch = cx.mk_char(hex, Encoding::Native)?;
                    v.set(i, ch);
                }
                None => v.set(i, cx.na_string()),
            }
        }
        Ok(v.finish().into())
    })
}
