//! connections.c's binary reads and writes: `readBin` and `writeBin`, of a
//! raw vector or a binary connection, through the connection's own
//! `con->read` and `con->write` (past the text buffer and the pushback, as
//! GNU R's do).
use super::{
    NA_INTEGER, close_conn, close_quiet, conn_write, flags, open_with_mode, read_items, translate_char0, with_conn,
};
use robigo_numerics::ldouble::LDouble;
use robigo_rtbuiltins::builtin::as_vec_size;
use robigo_rtbuiltins::coerce::vector::as_integer_warn;
use robigo_rtbuiltins::util::{as_logical, is_vector_atomic, not_yet};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Encoding, Lgl, Out, RResult, Rcomplex, Ref, Root, View};
use std::ffi::c_int;

const BLOCK: usize = 8096;

fn read_bytes(cx: &mut Cx, ncon: i32, buf: &mut [u8]) -> RResult<usize> {
    read_sized(cx, ncon, buf, 1)
}

fn read_sized(cx: &mut Cx, ncon: i32, buf: &mut [u8], size: usize) -> RResult<usize> {
    match read_items(cx, ncon, buf, size)? {
        Ok(k) => Ok(k),
        Err(e) if e.raw_os_error().is_none() => Err(cx.error(&e.to_string())),
        Err(_) => Ok(0),
    }
}

fn write_bytes(cx: &mut Cx, ncon: i32, buf: &[u8]) -> RResult<usize> {
    let mut offset = 0usize;
    loop {
        let allow_intr = !cx.interrupts_suspended();
        let r = with_conn(cx, ncon, |c| match conn_write(c, &buf[offset..], allow_intr) {
            Ok(super::WriteRes::Done(k)) => Ok(Ok(k)),
            Ok(super::WriteRes::Interrupted(k)) => Ok(Err(k)),
            Err(e) if e.raw_os_error().is_none() => Err(e.to_string()),
            Err(_) => Ok(Ok(0)),
        })?;
        match r {
            Ok(Ok(k)) => return Ok(offset + k),
            Ok(Err(k)) => {
                offset += k;
                cx.check_user_interrupt()?;
                if offset >= buf.len() {
                    return Ok(offset);
                }
            }
            Err(m) => return Err(cx.error(&m)),
        }
    }
}

// R: connections.c:swapb
fn swap_each(buf: &mut [u8], size: usize) {
    if size > 1 {
        buf.chunks_exact_mut(size).for_each(<[u8]>::reverse);
    }
}

/// The bytes of raw vector `x` (not a package ALTREP one).
fn raw_bytes<'g>(cx: &'g Cx, x: Root<'_>) -> &'g [u8] {
    x.bind(cx).as_vector::<u8>().and_then(|v| v.dataptr_or_null()).expect("a raw vector in standard storage")
}

enum Source<'r> {
    Raw { bytes: Root<'r>, np: usize },
    Conn(i32),
}

impl Source<'_> {
    /// Up to `n` elements of `size` bytes, appended to `out`: `rawRead`, or
    /// `con->read(p, size, n, con)` in blocks of [`BLOCK`] elements, which
    /// stops at the first block that comes back short. How many it read, as
    /// GNU R counts them (`R_xlen_t m`): a damaged gzfile's -1 is a count
    /// of `SIZE_MAX / size` elements, an error for one byte and for larger
    /// elements as many as were asked for (`out` has zeros for them: GNU R
    /// leaves the memory as it was), which the sum then wraps.
    // R: connections.c:rawRead, do_readbin
    fn read(&mut self, cx: &mut Cx, size: usize, n: usize, out: &mut Vec<u8>) -> RResult<i64> {
        match self {
            Source::Raw { bytes, np } => {
                let bytes = raw_bytes(cx, *bytes);
                let m = n.min((bytes.len() - *np) / size);
                out.extend_from_slice(&bytes[*np..*np + m * size]);
                *np += m * size;
                Ok(m as i64)
            }
            Source::Conn(ncon) => {
                let (ncon, mut m, mut n0) = (*ncon, 0i64, n);
                while n0 > 0 {
                    let n1 = n0.min(BLOCK);
                    let at = out.len();
                    out.resize(at + n1 * size, 0);
                    // fread's items: whole elements only (con->read's size_t
                    // as R_xlen_t)
                    let m0 = read_sized(cx, ncon, &mut out[at..], size)? as i64;
                    if m0 < 0 {
                        return Err(cx.error("error reading from the connection"));
                    }
                    m = m.wrapping_add(m0);
                    if (m0 as u64) < n1 as u64 {
                        out.truncate(at + m0 as usize * size);
                        break;
                    }
                    n0 -= n1;
                }
                Ok(m)
            }
        }
    }

    // R: connections.c:do_readbin
    /// Batched read for non-default element sizes (`size != sizedef`) on
    /// streams without per-call decoder warning semantics: reads in
    /// [`BLOCK`]-element chunks instead of one element per call.
    fn read_checked(&mut self, cx: &mut Cx, size: usize, n: usize, out: &mut Vec<u8>) -> RResult<usize> {
        match self {
            Source::Raw { .. } => Ok(self.read(cx, size, n, out)? as usize),
            Source::Conn(ncon) => {
                let (ncon, mut m, mut n0) = (*ncon, 0usize, n);
                while n0 > 0 {
                    let n1 = n0.min(BLOCK);
                    let at = out.len();
                    out.resize(at + n1 * size, 0);
                    let m0 = read_sized(cx, ncon, &mut out[at..], size)?;
                    if m0 > n1 {
                        out.truncate(at);
                        return Err(cx.error("error reading from the connection"));
                    }
                    m += m0;
                    if m0 < n1 {
                        out.truncate(at + m0 * size);
                        break;
                    }
                    n0 -= n1;
                }
                Ok(m)
            }
        }
    }

    // R: connections.c:do_readbin
    fn read_one(&mut self, cx: &mut Cx, size: usize, out: &mut Vec<u8>) -> RResult<bool> {
        let Source::Conn(ncon) = *self else { return Ok(self.read(cx, size, 1, out)? == 1) };
        let at = out.len();
        out.resize(at + size, 0);
        let s = read_sized(cx, ncon, &mut out[at..], size)? as c_int;
        if s < 0 {
            return Err(cx.error("error reading from the connection"));
        }
        if s == 0 {
            out.truncate(at);
        }
        Ok(s != 0)
    }

    // R: connections.c:rawOneString, readOneString
    fn string(&mut self, cx: &mut Cx) -> RResult<Option<Vec<u8>>> {
        match self {
            Source::Raw { bytes, np } => {
                let bytes = raw_bytes(cx, *bytes);
                let rest = &bytes[*np..];
                let s = match rest.iter().position(|&b| b == 0) {
                    Some(z) => {
                        *np += z + 1;
                        rest[..z].to_vec()
                    }
                    None => {
                        *np = bytes.len();
                        rest.to_vec()
                    }
                };
                Ok(Some(s))
            }
            Source::Conn(ncon) => {
                let ncon = *ncon;
                let mut buf = Vec::new();
                while buf.len() < 10000 {
                    let mut b = [0u8; 1];
                    let m = read_bytes(cx, ncon, &mut b)? as c_int;
                    if m < 0 {
                        return Err(cx.error("error reading from the connection"));
                    }
                    if m == 0 {
                        if !buf.is_empty() {
                            cx.warning("incomplete string at end of file has been discarded")?;
                        }
                        return Ok(None);
                    }
                    if b[0] == 0 {
                        return Ok(Some(buf));
                    }
                    buf.push(b[0]);
                }
                cx.warning("null terminator not found: breaking string at 10000 bytes")?;
                Ok(Some(buf))
            }
        }
    }
}

/// `if (m < n) ans = xlengthgets(ans, m)`: the elements `readBin` returns
/// of the `m` it counted ([`Source::read`]) and the `n` it allocated
/// (`bytes` made that many elements of `size`), or `xlengthgets`'s error
/// for a count the sum wrapped below 0. (GNU R swaps the bytes of `m`
/// elements, past its vector for a count above `n`; robigo-rt swaps the
/// elements it returns.)
// R: connections.c:do_readbin, builtin.c:xlengthgets
fn lengthgets(cx: &mut Cx, m: i64, n: usize, size: usize, bytes: &mut Vec<u8>) -> RResult<usize> {
    if m < 0 {
        return Err(cx.error("invalid value"));
    }
    let len = (m as u64).min(n as u64) as usize;
    bytes.resize(len * size, 0);
    Ok(len)
}

fn check_int_size(cx: &mut Cx, size: i32, def: i32) -> RResult<i32> {
    let size = if size == NA_INTEGER { def } else { size };
    match size {
        1 | 2 | 4 | 8 => Ok(size),
        _ => Err(cx.error(&format!("size {size} is unknown on this machine"))),
    }
}

// R: connections.c:do_readbin
pub fn do_readbin(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "readBin", 6, true)?;
    let mut src = match args.get(cx, 0).sexptype() {
        RAWSXP if args.get(cx, 0).needs_rooted_altrep() => {
            return Err(not_yet(cx, Some(call), "readBin() of a package ALTREP raw vector"));
        }
        RAWSXP => Source::Raw { bytes: args.root(0), np: 0 },
        _ => {
            let n = as_integer_warn(cx, args.root(0))?;
            if flags(cx, n)?.text {
                return Err(cx.error("can only read from a binary connection"));
            }
            Source::Conn(n)
        }
    };
    let what: Vec<u8> = {
        let w = args.get(cx, 1);
        match w.as_vector::<Char<'_>>() {
            Some(v) if v.len() == 1 => v.get(0).bytes().to_vec(),
            _ => return Err(cx.error("invalid 'what' argument")),
        }
    };
    let n = match as_vec_size(cx, args, 2)? {
        Ok(Some(n)) => n,
        Ok(None) => return Err(cx.error("invalid 'n' argument")),
        Err(m) => return Err(cx.error(m)),
    };
    let size = as_integer_warn(cx, args.root(3))?;
    let signd = as_logical(cx, args.get(cx, 4));
    if signd == NA_INTEGER {
        return Err(cx.error("invalid 'signed' argument"));
    }
    let swap = as_logical(cx, args.get(cx, 5));
    if swap == NA_INTEGER {
        return Err(cx.error("invalid 'swap' argument"));
    }
    let (signd, swap) = (signd != 0, swap != 0);
    let ncon = match src {
        Source::Conn(ncon) => Some(ncon),
        Source::Raw { .. } => None,
    };
    let wasopen = match ncon {
        Some(ncon) => flags(cx, ncon)?.isopen,
        None => true,
    };
    if let Some(ncon) = ncon
        && !wasopen
    {
        // Documented behaviour
        if !open_with_mode(cx, ncon, "rb")? {
            return Err(cx.error("cannot open the connection"));
        }
    }
    // the read; an error in it closes a connection readBin opened (the
    // context's cend, con_cleanup's checkClose)
    let id = match ncon {
        Some(ncon) => with_conn(cx, ncon, |c| c.id)?,
        None => 0,
    };
    let body = read_bin(cx, &mut src, &what, n, size, signd, swap);
    if let Some(ncon) = ncon
        && !wasopen
    {
        // (quiet: a handler may have closed it; the read's error unwinds)
        let err = close_quiet(cx, ncon, id);
        if body.is_err()
            && let Some(w) = err
        {
            cx.warning(&w)?;
        }
    }
    let res = body?;
    cx.build(out, |cx| {
        Ok(match &res {
            Read::Str(v) => {
                let mut r = cx.alloc_vector::<Char<'_>>(v.len())?;
                for (i, s) in v.iter().enumerate() {
                    r.set(i, cx.mk_char(s, Encoding::Native)?);
                }
                r.finish().into()
            }
            Read::Int(v) => cx.alloc_copy::<i32>(v)?.finish().into(),
            Read::Lgl(v) => cx.alloc_with::<Lgl>(v.len(), |i| Lgl(v[i]))?.finish().into(),
            Read::Real(v) => cx.alloc_copy::<f64>(v)?.finish().into(),
            Read::Cplx(v) => cx.alloc_copy::<Rcomplex>(v)?.finish().into(),
            Read::Raw(v) => cx.alloc_copy::<u8>(v)?.finish().into(),
        })
    })
}

enum Read {
    Str(Vec<Vec<u8>>),
    Int(Vec<i32>),
    Lgl(Vec<i32>),
    Real(Vec<f64>),
    Cplx(Vec<Rcomplex>),
    Raw(Vec<u8>),
}

/// `do_readbin`'s read, after the connection is open: the size checks, the
/// elements of the type's own size read as they are, other sizes element
/// by element. (GNU R allocates the `n` elements first; this grows to what
/// it reads, so an `n` too large to allocate reads what there is.)
// R: connections.c:do_readbin
fn read_bin(cx: &mut Cx, src: &mut Source, what: &[u8], n: usize, size: i32, signd: bool, swap: bool) -> RResult<Read> {
    if let Source::Conn(ncon) = *src
        && !flags(cx, ncon)?.canread
    {
        return Err(cx.error("cannot read from this connection"));
    }
    if what == b"character" {
        let mut v = Vec::new();
        for _ in 0..n {
            match src.string(cx)? {
                Some(s) => v.push(s),
                None => break,
            }
        }
        return Ok(Read::Str(v));
    }
    let mut bytes = Vec::new();
    if what == b"complex" {
        let size = if size == NA_INTEGER { 16 } else { size };
        if size != 16 {
            return Err(cx.error("size changing is not supported for complex vectors"));
        }
        let m = src.read(cx, 16, n, &mut bytes)?;
        let m = lengthgets(cx, m, n, 16, &mut bytes)?;
        if swap {
            swap_each(&mut bytes, 8);
        }
        let v = (0..m)
            .map(|i| {
                let e = |k: usize| f64::from_ne_bytes(bytes[16 * i + k..16 * i + k + 8].try_into().unwrap());
                Rcomplex { r: e(0), i: e(8) }
            })
            .collect();
        return Ok(Read::Cplx(v));
    }
    // mode 1 (an integer result) or 2 (a double one)
    let (sizedef, int_mode, size) = match what {
        b"integer" | b"int" | b"logical" => (4, true, check_int_size(cx, size, 4)?),
        b"raw" => {
            let size = if size == NA_INTEGER { 1 } else { size };
            if size != 1 {
                return Err(cx.error("raw is always of size 1"));
            }
            (1, true, 1)
        }
        b"numeric" | b"double" => {
            let size = if size == NA_INTEGER { 8 } else { size };
            if !matches!(size, 4 | 8 | 16) {
                return Err(cx.error(&format!("size {size} is unknown on this machine")));
            }
            (8, false, size)
        }
        _ => return Err(cx.error("invalid 'what' argument")),
    };
    if !signd && (!int_mode || size > 2) {
        cx.warning("'signed = FALSE' is only valid for integers of sizes 1 and 2")?;
    }
    let size = size as usize;
    let m = if size == sizedef {
        let m = src.read(cx, size, n, &mut bytes)?;
        lengthgets(cx, m, n, size, &mut bytes)?
    } else if match *src {
        Source::Raw { .. } => true,
        Source::Conn(ncon) => super::can_batch_binary_read(cx, ncon),
    } {
        src.read_checked(cx, size, n, &mut bytes)?
    } else {
        // element by element, as `con->read(&u, size, 1, con)` (preserves
        // exact warning counts on compressed/corrupt streams)
        let mut m = 0;
        while m < n && src.read_one(cx, size, &mut bytes)? {
            m += 1;
        }
        m
    };
    if swap {
        swap_each(&mut bytes, size);
    }
    let chunks = bytes.chunks_exact(size);
    debug_assert_eq!(chunks.len(), m);
    Ok(match (what, size) {
        (b"raw", _) => Read::Raw(bytes),
        (b"numeric" | b"double", 8) => Read::Real(chunks.map(|b| f64::from_ne_bytes(b.try_into().unwrap())).collect()),
        // (double) of a float
        (b"numeric" | b"double", 4) => {
            Read::Real(chunks.map(|b| f32::from_ne_bytes(b.try_into().unwrap()) as f64).collect())
        }
        // (double) of an x87 long double
        (b"numeric" | b"double", _) => {
            Read::Real(chunks.map(|b| LDouble::from_bytes(b.try_into().unwrap()).to_f64()).collect())
        }
        (_, s) => {
            let f: fn(&[u8], bool) -> i32 = match s {
                1 => |b, signd| if signd { b[0] as i8 as i32 } else { b[0] as i32 },
                2 => |b, signd| {
                    let b = [b[0], b[1]];
                    if signd { i16::from_ne_bytes(b) as i32 } else { u16::from_ne_bytes(b) as i32 }
                },
                4 => |b, _| i32::from_ne_bytes(b.try_into().unwrap()),
                // (int) of a long
                _ => |b, _| i64::from_ne_bytes(b.try_into().unwrap()) as i32,
            };
            let v = chunks.map(|b| f(b, signd)).collect();
            if what == b"logical" { Read::Lgl(v) } else { Read::Int(v) }
        }
    })
}

// R: connections.c:do_writebin
pub fn do_writebin(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "writeBin", 5, true)?;
    if !is_vector_atomic(args.get(cx, 0)) {
        return Err(cx.error("'x' is not an atomic vector type"));
    }
    let ncon = if args.get(cx, 1).sexptype() == RAWSXP {
        None
    } else {
        let n = as_integer_warn(cx, args.root(1))?;
        let f = flags(cx, n)?;
        if f.text {
            return Err(cx.error("can only write to a binary connection"));
        }
        if !f.canwrite {
            return Err(cx.error("cannot write to this connection"));
        }
        Some(n)
    };
    let wasopen = match ncon {
        Some(n) => flags(cx, n)?.isopen,
        None => true,
    };
    let size = as_integer_warn(cx, args.root(2))?;
    let swap = as_logical(cx, args.get(cx, 3));
    if swap == NA_INTEGER {
        return Err(cx.error("invalid 'swap' argument"));
    }
    let use_bytes = as_logical(cx, args.get(cx, 4));
    if use_bytes == NA_INTEGER {
        return Err(cx.error("invalid 'useBytes' argument"));
    }
    let (swap, use_bytes) = (swap != 0, use_bytes != 0);
    if args.get(cx, 0).len() == Some(0) {
        // (R_Visible as the call left it: visible)
        match ncon {
            None => cx.build(out, |cx| Ok(cx.alloc_vector::<u8>(0)?.finish().into()))?,
            Some(_) => out.set(cx, cx.nil()),
        }
        return Ok(());
    }
    if let Some(n) = ncon
        && !wasopen
    {
        // Documented behaviour
        if !open_with_mode(cx, n, "wb")? {
            return Err(cx.error("cannot open the connection"));
        }
    }
    let body = write_bin(cx, call, args.root(0), ncon, wasopen, size, swap, use_bytes);
    if let Some(n) = ncon
        && !wasopen
    {
        // endcontext and checkClose, or con_cleanup's checkClose
        if let Some(w) = with_conn(cx, n, close_conn)? {
            cx.warning(&w)?;
        }
    }
    match body? {
        Some(bytes) => {
            cx.build(out, |cx| Ok(cx.alloc_copy::<u8>(&bytes)?.finish().into()))?;
            cx.set_visible(true);
        }
        None => {
            out.set(cx, cx.nil());
            cx.set_visible(false);
        }
    }
    Ok(())
}

// R: connections.c:do_writebin
#[allow(clippy::too_many_arguments)]
fn write_bin(
    cx: &mut Cx,
    call: Root<'_>,
    object: Root<'_>,
    ncon: Option<i32>,
    wasopen: bool,
    size: i32,
    swap: bool,
    use_bytes: bool,
) -> RResult<Option<Vec<u8>>> {
    if let Some(n) = ncon
        && !wasopen
        && !flags(cx, n)?.canwrite
    {
        return Err(cx.error("cannot write to this connection"));
    }
    if object.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "writeBin() of a package ALTREP vector"));
    }
    let typ = object.bind(cx).sexptype();
    if typ == STRSXP {
        const CHUNK: usize = 32 * 1024;
        let len = object.bind(cx).len().unwrap_or(0);
        let Some(n) = ncon else {
            let v = object.bind(cx).as_vector::<Char<'_>>().expect("a character vector");
            let mut out = Vec::with_capacity(len.saturating_mul(8));
            for i in 0..len {
                let s = translate_char0(cx, v.get(i), use_bytes);
                out.extend_from_slice(&s);
                out.push(0);
            }
            return Ok(Some(out));
        };
        let mut buf = Vec::with_capacity(CHUNK);
        for i in 0..len {
            {
                let v = object.bind(cx).as_vector::<Char<'_>>().expect("a character vector");
                let s = translate_char0(cx, v.get(i), use_bytes);
                buf.extend_from_slice(&s);
                buf.push(0);
            }
            if buf.len() >= CHUNK {
                let nw = write_bytes(cx, n, &buf)?;
                if nw < buf.len() {
                    cx.warning("problem writing to connection")?;
                    return Ok(None);
                }
                buf.clear();
            }
        }
        if !buf.is_empty() {
            let nw = write_bytes(cx, n, &buf)?;
            if nw < buf.len() {
                cx.warning("problem writing to connection")?;
            }
        }
        return Ok(None);
    }
    let size = match typ {
        LGLSXP | INTSXP => check_int_size(cx, size, 4)?,
        REALSXP => {
            let size = if size == NA_INTEGER { 8 } else { size };
            if !matches!(size, 4 | 8 | 16) {
                return Err(cx.error(&format!("size {size} is unknown on this machine")));
            }
            size
        }
        CPLXSXP => {
            if size != NA_INTEGER && size != 16 {
                return Err(cx.error("size changing is not supported for complex vectors"));
            }
            16
        }
        _ => {
            if size != NA_INTEGER && size != 1 {
                return Err(cx.error("size changing is not supported for raw vectors"));
            }
            1
        }
    } as usize;
    let mut buf = encode(object.bind(cx), size).map_err(|m| cx.error(&m))?;
    if swap {
        // a complex's parts swapped each
        swap_each(&mut buf, if typ == CPLXSXP { 8 } else { size });
    }
    let Some(n) = ncon else { return Ok(Some(buf)) };
    let len = buf.len() / size;
    if write_bytes(cx, n, &buf)? / size < len {
        cx.warning("problem writing to connection")?;
    }
    Ok(None)
}

/// The elements of a logical, integer, double, complex or raw vector as
/// `size`-byte C values, in the machine's order (not a package ALTREP
/// vector: an instance of robigo's own classes computes its elements); the
/// error `R_Calloc` gives when the buffer cannot be allocated.
// R: connections.c:do_writebin, memory.c:R_chk_calloc
fn encode(x: Ref<'_>, size: usize) -> Result<Vec<u8>, String> {
    let len = x.len().unwrap_or(0);
    let mut buf = Vec::new();
    if len.checked_mul(size).is_none_or(|b| buf.try_reserve_exact(b).is_err()) {
        return Err(format!("'R_Calloc' could not allocate memory ({len} of {size} bytes)"));
    }
    let int = |buf: &mut Vec<u8>, x: i32| match size {
        4 => buf.extend_from_slice(&x.to_ne_bytes()),
        // (long)
        8 => buf.extend_from_slice(&(x as i64).to_ne_bytes()),
        // (short)
        2 => buf.extend_from_slice(&(x as i16).to_ne_bytes()),
        // (signed char): compiler-defined conversion behavior
        _ => buf.push(x as i8 as u8),
    };
    match x.view() {
        View::Lgl(v) => (0..v.len()).for_each(|i| int(&mut buf, v.get(i).0)),
        View::Int(v) => (0..v.len()).for_each(|i| int(&mut buf, v.get(i))),
        View::Real(v) => {
            for x in (0..v.len()).map(|i| v.get(i)) {
                match size {
                    8 => buf.extend_from_slice(&x.to_ne_bytes()),
                    // (float)
                    4 => buf.extend_from_slice(&(x as f32).to_ne_bytes()),
                    // (long double), its padding the static's zeros
                    _ => buf.extend_from_slice(&LDouble::from_f64(x).to_bytes()),
                }
            }
        }
        View::Cplx(v) => {
            for x in (0..v.len()).map(|i| v.get(i)) {
                buf.extend_from_slice(&x.r.to_ne_bytes());
                buf.extend_from_slice(&x.i.to_ne_bytes());
            }
        }
        View::Raw(v) => buf.extend((0..v.len()).map(|i| v.get(i))),
        _ => unreachable!("an atomic vector"),
    }
    Ok(buf)
}

// R: connections.c:do_writechar
pub fn do_writechar(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "writeChar", 5, true)?;
    if args.get(cx, 0).sexptype() != STRSXP {
        return Err(cx.error("invalid 'object' argument"));
    }
    let is_raw = args.get(cx, 1).sexptype() == RAWSXP;
    let (ncon, wasopen) = if is_raw {
        (-1, true)
    } else {
        let i = as_integer_warn(cx, args.root(1))?;
        let f = flags(cx, i)?;
        if !f.canwrite {
            return Err(cx.error("cannot write to this connection"));
        }
        (i, f.isopen)
    };
    let use_bytes = as_logical(cx, args.get(cx, 4));
    if use_bytes == NA_INTEGER {
        return Err(cx.error("invalid 'useBytes' argument"));
    }
    let use_bytes = use_bytes != 0;
    let sep_bytes: Option<Vec<u8>> = if args.get(cx, 3).sexptype() == NILSXP {
        None
    } else {
        let Some(sv) = args.get(cx, 3).as_vector::<Char<'_>>() else {
            return Err(cx.error("invalid 'sep' argument"));
        };
        if sv.len() != 1 {
            return Err(cx.error("invalid 'sep' argument"));
        }
        let mut s = translate_char0(cx, sv.get(0), use_bytes).into_owned();
        s.push(0); // NUL terminator included in slen = strlen(ssep) + 1
        Some(s)
    };
    let nchars_vals: Vec<i32> = match args.get(cx, 2).as_ints() {
        Some(iv) => iv.to_vec(),
        None => return Err(cx.error("invalid 'nchars' argument")),
    };
    let obj_len = args
        .get(cx, 0)
        .as_vector::<Char<'_>>()
        .map(|v| v.len())
        .ok_or_else(|| not_yet(cx, Some(call), "writeChar() of a package ALTREP character vector"))?;
    let n = nchars_vals.len();
    if obj_len < n {
        return Err(cx.error("'object' is too short"));
    }
    if n == 0 {
        if is_raw {
            cx.build(out, |cx| Ok(cx.alloc_copy::<u8>(&[])?.finish().into()))?;
            cx.set_visible(true);
        } else {
            out.set(cx, cx.nil());
            cx.set_visible(false);
        }
        return Ok(());
    }
    for &tt in &nchars_vals {
        if tt == NA_INTEGER || tt < 0 {
            return Err(cx.error("invalid 'nchars' argument"));
        }
    }
    if !wasopen && !open_with_mode(cx, ncon, "wb")? {
        return Err(cx.error("cannot open the connection"));
    }
    let r = (|| -> RResult<Option<Vec<u8>>> {
        const CHUNK: usize = 32 * 1024;
        if !wasopen && !flags(cx, ncon)?.canwrite {
            return Err(cx.error("cannot write to this connection"));
        }
        let mut buf = Vec::with_capacity(if is_raw { n.saturating_mul(8) } else { CHUNK });
        let utf8_loc = cx.locale().utf8;
        let obj = args.root(0);
        for (i, &req_i32) in nchars_vals.iter().enumerate() {
            let req = req_i32 as usize;
            let pad_zeros: Option<usize> = {
                let sv = obj.bind(cx).as_vector::<Char<'_>>().expect("checked");
                let cow = translate_char0(cx, sv.get(i), use_bytes);
                let bytes: &[u8] = cow.as_ref();
                if !utf8_loc || bytes.is_ascii() {
                    if req > bytes.len() {
                        Some(req - bytes.len())
                    } else {
                        buf.extend_from_slice(&bytes[..req]);
                        None
                    }
                } else {
                    let s: std::borrow::Cow<'_, str> = match std::str::from_utf8(bytes) {
                        Ok(valid) => std::borrow::Cow::Borrowed(valid),
                        Err(_) => String::from_utf8_lossy(bytes),
                    };
                    let mut char_count = 0usize;
                    let mut byte_end = None;
                    for (idx, _) in s.char_indices() {
                        if char_count == req {
                            byte_end = Some(idx);
                            break;
                        }
                        char_count += 1;
                    }
                    if let Some(end) = byte_end {
                        buf.extend_from_slice(&s.as_bytes()[..end]);
                        None
                    } else if req > char_count {
                        Some(req - char_count)
                    } else {
                        buf.extend_from_slice(bytes);
                        None
                    }
                }
            };
            if let Some(pad) = pad_zeros {
                if !is_raw && !buf.is_empty() {
                    let nw = write_bytes(cx, ncon, &buf)?;
                    if nw < buf.len() {
                        cx.warning("problem writing to connection")?;
                        return Ok(None);
                    }
                    buf.clear();
                }
                cx.warning("writeChar: more characters requested than are in the string - will zero-pad")?;
                let sv = obj.bind(cx).as_vector::<Char<'_>>().expect("checked");
                let cow = translate_char0(cx, sv.get(i), use_bytes);
                buf.extend_from_slice(cow.as_ref());
                buf.resize(buf.len() + pad, 0);
            }
            if let Some(ref sep) = sep_bytes {
                buf.extend_from_slice(sep);
            }
            if !is_raw && buf.len() >= CHUNK {
                let nw = write_bytes(cx, ncon, &buf)?;
                if nw < buf.len() {
                    cx.warning("problem writing to connection")?;
                    return Ok(None);
                }
                buf.clear();
            }
        }
        if is_raw {
            Ok(Some(buf))
        } else {
            if !buf.is_empty() {
                let nw = write_bytes(cx, ncon, &buf)?;
                if nw < buf.len() {
                    cx.warning("problem writing to connection")?;
                }
            }
            Ok(None)
        }
    })();
    if !wasopen {
        if let Some(w) = with_conn(cx, ncon, close_conn)? {
            cx.warning(&w)?;
        }
    }
    let raw_out = r?;
    if let Some(buf) = raw_out {
        cx.build(out, |cx| Ok(cx.alloc_copy(&buf)?.finish().into()))?;
        cx.set_visible(true);
    } else {
        out.set(cx, cx.nil());
        cx.set_visible(false);
    }
    Ok(())
}
