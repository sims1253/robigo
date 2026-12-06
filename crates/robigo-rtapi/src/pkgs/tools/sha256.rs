//! Pure-Rust port of GNU R's `tools/src/sha256.c` and `tools/src/Rsha256.c`.
//!
//! Standard FIPS 180-4 SHA-256 over raw vectors and files, with GNU R's exact
//! error and warning messages.

use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, RResult, Root, Scope, Sexp};
use std::fs::File;
use std::io::Read;

// R: tools/src/sha256.c
const K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

struct Sha256Ctx {
    state: [u32; 8],
    total: u64,
    buf: [u8; 64],
    buflen: usize,
}

impl Sha256Ctx {
    #[cold]
    fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            total: 0,
            buf: [0u8; 64],
            buflen: 0,
        }
    }

    #[cold]
    fn process_block(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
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
    fn finish(mut self) -> [u8; 32] {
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
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.process_block(&block);

        let mut out = [0u8; 32];
        for i in 0..8 {
            out[4 * i..4 * i + 4].copy_from_slice(&self.state[i].to_be_bytes());
        }
        out
    }
}

#[cold]
fn format_hex32(digest: &[u8; 32]) -> [u8; 64] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 64];
    for (i, &b) in digest.iter().enumerate() {
        out[2 * i] = HEX[(b >> 4) as usize];
        out[2 * i + 1] = HEX[(b & 0x0f) as usize];
    }
    out
}

#[cold]
fn sha256_reader(mut f: File) -> std::io::Result<[u8; 32]> {
    let mut ctx = Sha256Ctx::new();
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

/// `.Call(C_Rsha256, files)`
// R: tools/src/Rsha256.c:Rsha256
#[cold]
pub(crate) fn r_sha256(cx: &mut Cx, s: Scope<'_>, files: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    if files.bind(cx).sexptype() == RAWSXP {
        let mut ctx = Sha256Ctx::new();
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
        let hex = format_hex32(&ctx.finish());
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
    let mut results: Vec<Option<[u8; 64]>> = Vec::with_capacity(nfiles);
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
            Ok(f) => match sha256_reader(f) {
                Ok(digest) => results.push(Some(format_hex32(&digest))),
                Err(_) => {
                    let display = String::from_utf8_lossy(&path_bytes);
                    cx.warning(&format!("sha256 failed on file '{display}'"))?;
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
