use robigo_rtbuiltins::coerce::vector::as_integer_warn;
use robigo_rtcore::{Args, Cx, Out, RResult, Root};
use std::ffi::{CStr, c_char, c_int, c_uint, c_ulong, c_ulonglong, c_void};
use std::io::{Read, Write};
#[cfg(unix)]
use std::sync::OnceLock;

const ZSTD_CONTENTSIZE_UNKNOWN: c_ulonglong = u64::MAX;
const ZSTD_CONTENTSIZE_ERROR: c_ulonglong = u64::MAX - 1;

struct ZstdLib {
    compress_bound: unsafe extern "C" fn(usize) -> usize,
    compress: unsafe extern "C" fn(*mut c_void, usize, *const c_void, usize, c_int) -> usize,
    is_error: unsafe extern "C" fn(usize) -> u32,
    get_error_name: unsafe extern "C" fn(usize) -> *const c_char,
    get_frame_content_size: unsafe extern "C" fn(*const c_void, usize) -> c_ulonglong,
    decompress: unsafe extern "C" fn(*mut c_void, usize, *const c_void, usize) -> usize,
    decompress_bound: Option<unsafe extern "C" fn(*const c_void, usize) -> c_ulonglong>,
}

#[cfg(unix)]
static ZSTD: OnceLock<Option<ZstdLib>> = OnceLock::new();

struct LibDeflate {
    alloc_compressor: unsafe extern "C" fn(c_int) -> *mut c_void,
    zlib_compress_bound: unsafe extern "C" fn(*mut c_void, usize) -> usize,
    zlib_compress: unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_void, usize) -> usize,
    free_compressor: unsafe extern "C" fn(*mut c_void),
}

struct LibDeflateComp {
    lib: &'static LibDeflate,
    ptr: *mut c_void,
}

impl LibDeflateComp {
    fn new(lib: &'static LibDeflate) -> Option<Self> {
        // SAFETY: `lib.alloc_compressor` matches `<libdeflate.h>` and returns a
        // newly allocated compressor or NULL on OOM.
        #[allow(unsafe_code)]
        let ptr = unsafe { (lib.alloc_compressor)(6) };
        if ptr.is_null() { None } else { Some(Self { lib, ptr }) }
    }

    fn zlib_compress(&mut self, from: &[u8]) -> Result<Vec<u8>, String> {
        // SAFETY: `self.ptr` is a live compressor allocated by `self.lib`,
        // exclusively borrowed via `&mut self`, and `from`/`buf` are valid slices.
        #[allow(unsafe_code)]
        unsafe {
            let bound = (self.lib.zlib_compress_bound)(self.ptr, from.len());
            let mut buf = vec![0u8; bound];
            let res = (self.lib.zlib_compress)(
                self.ptr,
                from.as_ptr().cast(),
                from.len(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            );
            if res == 0 {
                Err("internal libdeflate error in memCompress".to_string())
            } else {
                buf.truncate(res);
                Ok(buf)
            }
        }
    }
}

impl Drop for LibDeflateComp {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was allocated by `self.lib.alloc_compressor` and
        // is freed once on drop.
        #[allow(unsafe_code)]
        unsafe {
            (self.lib.free_compressor)(self.ptr);
        }
    }
}

/// Per-isolate reusable libdeflate level-6 compressor for `memCompress("gzip")`
/// (stored as an isolate extension, never in `thread_local!` or mutable `static`).
#[derive(Default)]
struct MemDeflateCache(std::cell::Cell<Option<LibDeflateComp>>);
robigo_rtcore::impl_rebuilt_ext!(MemDeflateCache);

#[cfg(unix)]
static LIBDEFLATE: OnceLock<Option<LibDeflate>> = OnceLock::new();

// System zlib (`libz.so.1`) for `gzfile` and `gzcon` writes so deflate output
// matches GNU R's `deflateInit2` across all compression levels 0..=9 (R: gzio.h:225,
// connections.c:6314) without adding a link-time `DT_NEEDED` on `libz`.
const Z_NO_FLUSH: c_int = 0;
const Z_FINISH: c_int = 4;
const Z_OK: c_int = 0;
const Z_STREAM_END: c_int = 1;
const Z_BUF_ERROR: c_int = -5;
const Z_DEFLATED: c_int = 8;
const Z_DEFAULT_STRATEGY: c_int = 0;

/// Exact C ABI layout of `<zlib.h>`'s `z_stream`.
#[repr(C)]
struct SysZStream {
    next_in: *const u8,
    avail_in: c_uint,
    total_in: c_ulong,
    next_out: *mut u8,
    avail_out: c_uint,
    total_out: c_ulong,
    msg: *const c_char,
    state: *mut c_void,
    zalloc: *const c_void,
    zfree: *const c_void,
    opaque: *mut c_void,
    data_type: c_int,
    adler: c_ulong,
    reserved: c_ulong,
}

impl SysZStream {
    fn zeroed() -> Self {
        Self {
            next_in: std::ptr::null(),
            avail_in: 0,
            total_in: 0,
            next_out: std::ptr::null_mut(),
            avail_out: 0,
            total_out: 0,
            msg: std::ptr::null(),
            state: std::ptr::null_mut(),
            zalloc: std::ptr::null(),
            zfree: std::ptr::null(),
            opaque: std::ptr::null_mut(),
            data_type: 0,
            adler: 0,
            reserved: 0,
        }
    }
}

struct SysZlib {
    version: unsafe extern "C" fn() -> *const c_char,
    deflate_init2:
        unsafe extern "C" fn(*mut SysZStream, c_int, c_int, c_int, c_int, c_int, *const c_char, c_int) -> c_int,
    deflate: unsafe extern "C" fn(*mut SysZStream, c_int) -> c_int,
    deflate_end: unsafe extern "C" fn(*mut SysZStream) -> c_int,
}

#[cfg(unix)]
static SYS_ZLIB: OnceLock<Option<SysZlib>> = OnceLock::new();

fn sys_zlib() -> Option<&'static SysZlib> {
    #[cfg(not(unix))]
    {
        None
    }
    #[cfg(unix)]
    robigo_heap::once_excluding_fork(&SYS_ZLIB, || {
        // SAFETY: dynamically loading `libz` and resolving its standard C API
        // symbols whose signatures match `<zlib.h>`. The `dlopen` handle is
        // intentionally kept resident for the process lifetime (never
        // `dlclose`d) so the stored function pointers remain valid.
        #[allow(unsafe_code)]
        unsafe {
            let mut handle: *mut c_void = std::ptr::null_mut();
            for name in [c"libz.so.1", c"libz.so"] {
                handle = robigo_inputs::dlopen(name, libc::RTLD_LAZY | libc::RTLD_LOCAL);
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return None;
            }
            macro_rules! sym {
                ($s:literal) => {{
                    let p = libc::dlsym(handle, concat!($s, "\0").as_ptr().cast());
                    if p.is_null() {
                        return None;
                    }
                    #[allow(clippy::missing_transmute_annotations)]
                    std::mem::transmute::<*mut c_void, _>(p)
                }};
            }
            Some(SysZlib {
                version: sym!("zlibVersion"),
                deflate_init2: sym!("deflateInit2_"),
                deflate: sym!("deflate"),
                deflate_end: sym!("deflateEnd"),
            })
        }
    })
    .as_ref()
}

/// Raw deflate encoder (`windowBits = -15`) backed by system `libz.so.1`
/// when available (matching GNU R's `deflateInit2` with `mem_level`), falling
/// back to `flate2`'s `zlib-rs` backend otherwise.
pub(super) struct RawDeflate {
    inner: RawDeflateInner,
}

enum RawDeflateInner {
    Sys { lib: &'static SysZlib, strm: Box<SysZStream>, total_in: u64 },
    Fallback(flate2::Compress),
}

impl RawDeflate {
    // R: gzio.h:225 (mem_level = MAX_MEM_LEVEL = 9 for gzfile),
    // connections.c:6314 (mem_level = 8 for gzcon).
    pub(super) fn new(level: u32, mem_level: i32) -> Self {
        let clamped = level.min(9);
        if let Some(lib) = sys_zlib() {
            let mut strm = Box::new(SysZStream::zeroed());
            // SAFETY: `strm` is a valid zero-initialized `SysZStream` whose
            // size is passed to `deflateInit2_` for ABI verification.
            #[allow(unsafe_code)]
            let rc = unsafe {
                let ver = (lib.version)();
                (lib.deflate_init2)(
                    &mut *strm,
                    clamped as c_int,
                    Z_DEFLATED,
                    -15,
                    mem_level as c_int,
                    Z_DEFAULT_STRATEGY,
                    ver,
                    std::mem::size_of::<SysZStream>() as c_int,
                )
            };
            if rc == Z_OK {
                return Self { inner: RawDeflateInner::Sys { lib, strm, total_in: 0 } };
            }
        }
        Self { inner: RawDeflateInner::Fallback(flate2::Compress::new(flate2::Compression::new(clamped), false)) }
    }

    pub(super) fn total_in(&self) -> u64 {
        match &self.inner {
            RawDeflateInner::Sys { total_in, .. } => *total_in,
            RawDeflateInner::Fallback(c) => c.total_in(),
        }
    }

    /// Compress bytes from `input` into `out`'s spare capacity, returning
    /// `(bytes_consumed, stream_end)`.
    ///
    /// Resume contract: `input` may be only partially consumed, and a full
    /// `out` yields `(0, false)`; while `stream_end` is `false`, callers must
    /// re-invoke with the remaining input and fresh spare capacity. Calling
    /// again after `stream_end` is `true` returns an error.
    pub(super) fn compress_vec(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        finish: bool,
    ) -> std::io::Result<(usize, bool)> {
        match &mut self.inner {
            RawDeflateInner::Sys { lib, strm, total_in } => {
                let chunk_in = input.len().min(u32::MAX as usize);
                let old_len = out.len();
                let spare = (out.capacity() - old_len).min(u32::MAX as usize);
                strm.next_in = if chunk_in == 0 { std::ptr::null() } else { input.as_ptr() };
                strm.avail_in = chunk_in as c_uint;
                // SAFETY: `out.as_mut_ptr().add(old_len)` points to `spare`
                // writable bytes inside `out`'s allocation; `deflate` writes
                // `produced <= spare` initialized bytes, and we clear both
                // pointers before returning.
                #[allow(unsafe_code)]
                let (rc, _produced) = unsafe {
                    strm.next_out = out.as_mut_ptr().add(old_len);
                    strm.avail_out = spare as c_uint;
                    let rc = (lib.deflate)(&mut **strm, if finish { Z_FINISH } else { Z_NO_FLUSH });
                    let produced = spare - strm.avail_out as usize;
                    out.set_len(old_len + produced);
                    (rc, produced)
                };
                let consumed = chunk_in - strm.avail_in as usize;
                strm.next_in = std::ptr::null();
                strm.avail_in = 0;
                strm.next_out = std::ptr::null_mut();
                strm.avail_out = 0;
                *total_in = total_in.wrapping_add(consumed as u64);
                match rc {
                    Z_OK | Z_BUF_ERROR => Ok((consumed, false)),
                    Z_STREAM_END => Ok((consumed, true)),
                    _ => {
                        let detail = if strm.msg.is_null() {
                            String::new()
                        } else {
                            // SAFETY: `strm.msg` points to a NUL-terminated
                            // string inside resident `libz`; copied immediately.
                            #[allow(unsafe_code)]
                            let s = unsafe { std::ffi::CStr::from_ptr(strm.msg) }.to_string_lossy();
                            format!(": {s}")
                        };
                        Err(std::io::Error::other(format!("zlib deflate failed ({rc}){detail}")))
                    }
                }
            }
            RawDeflateInner::Fallback(c) => {
                let before = c.total_in();
                let flush = if finish { flate2::FlushCompress::Finish } else { flate2::FlushCompress::None };
                let st = c.compress_vec(input, out, flush).map_err(std::io::Error::other)?;
                let consumed = (c.total_in() - before) as usize;
                Ok((consumed, st == flate2::Status::StreamEnd))
            }
        }
    }
}

impl Drop for RawDeflate {
    fn drop(&mut self) {
        if let RawDeflateInner::Sys { lib, strm, .. } = &mut self.inner {
            // SAFETY: `strm` was successfully initialized by `deflateInit2_`
            // and is finalized once on drop.
            #[allow(unsafe_code)]
            unsafe {
                (lib.deflate_end)(&mut **strm);
            }
        }
    }
}

fn libdeflate() -> Option<&'static LibDeflate> {
    #[cfg(not(unix))]
    {
        None
    }
    #[cfg(unix)]
    robigo_heap::once_excluding_fork(&LIBDEFLATE, || {
        // SAFETY: dynamically loading `libdeflate` and resolving its C API symbols
        // matching `<libdeflate.h>`.
        #[allow(unsafe_code)]
        unsafe {
            let mut handle: *mut c_void = std::ptr::null_mut();
            for name in [c"libdeflate.so.0", c"libdeflate.so"] {
                handle = robigo_inputs::dlopen(name, libc::RTLD_LAZY | libc::RTLD_LOCAL);
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return None;
            }
            macro_rules! sym {
                ($s:literal) => {{
                    let p = libc::dlsym(handle, concat!($s, "\0").as_ptr().cast());
                    if p.is_null() {
                        return None;
                    }
                    #[allow(clippy::missing_transmute_annotations)]
                    std::mem::transmute::<*mut c_void, _>(p)
                }};
            }
            Some(LibDeflate {
                alloc_compressor: sym!("libdeflate_alloc_compressor"),
                zlib_compress_bound: sym!("libdeflate_zlib_compress_bound"),
                zlib_compress: sym!("libdeflate_zlib_compress"),
                free_compressor: sym!("libdeflate_free_compressor"),
            })
        }
    })
    .as_ref()
}

fn zstd_lib() -> Option<&'static ZstdLib> {
    #[cfg(not(unix))]
    {
        None
    }
    #[cfg(unix)]
    robigo_heap::once_excluding_fork(&ZSTD, || {
        // SAFETY: dynamically loading `libzstd` and resolving its C API symbols
        // whose signatures match `<zstd.h>`.
        #[allow(unsafe_code)]
        unsafe {
            let mut handle: *mut c_void = std::ptr::null_mut();
            for name in [c"libzstd.so.1", c"libzstd.so"] {
                handle = robigo_inputs::dlopen(name, libc::RTLD_LAZY | libc::RTLD_LOCAL);
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return None;
            }
            macro_rules! sym {
                ($s:literal) => {{
                    let p = libc::dlsym(handle, concat!($s, "\0").as_ptr().cast());
                    if p.is_null() {
                        return None;
                    }
                    #[allow(clippy::missing_transmute_annotations)]
                    std::mem::transmute::<*mut c_void, _>(p)
                }};
            }
            let db_ptr = libc::dlsym(handle, c"ZSTD_decompressBound".as_ptr());
            #[allow(clippy::missing_transmute_annotations)]
            let decompress_bound =
                if db_ptr.is_null() { None } else { Some(std::mem::transmute::<*mut c_void, _>(db_ptr)) };
            Some(ZstdLib {
                compress_bound: sym!("ZSTD_compressBound"),
                compress: sym!("ZSTD_compress"),
                is_error: sym!("ZSTD_isError"),
                get_error_name: sym!("ZSTD_getErrorName"),
                get_frame_content_size: sym!("ZSTD_getFrameContentSize"),
                decompress: sym!("ZSTD_decompress"),
                decompress_bound,
            })
        }
    })
    .as_ref()
}

/// Detect compression format from memory (`comp_type_from_memory`).
/// Returns `(type_code, subtype)` where `type_code` matches
/// `do_memDecompress` (`2` = gzip/zlib, `3` = bzip2, `4` = xz/lzma,
/// `6` = zstd, `-1` = lzop, which the caller reports), or `None` for
/// unknown. `with_zlib` also takes zlib's default header as gzip
/// (`memDecompress`; files do not).
// R: connections.c:comp_type_from_memory
pub(super) fn detect_compression(p: &[u8], with_zlib: bool) -> Option<(i32, i32)> {
    // gzip
    if p.len() >= 2 && p[0] == 0x1f && p[1] == 0x8b {
        return Some((2, 0));
    }
    // zlib default header (with_zlib = TRUE in comp_type_from_memory)
    if with_zlib && p.len() >= 2 && p[0] == 0x78 && p[1] == 0x9c {
        return Some((2, 0));
    }
    // bzip2: "BZh" + block size '1'..'9' + block/eos magic (PR#18768)
    if p.len() >= 10
        && &p[..3] == b"BZh"
        && (b'1'..=b'9').contains(&p[3])
        && (&p[4..10] == b"\x31\x41\x59\x26\x53\x59" || &p[4..10] == b"\x17\x72\x45\x38\x50\x90")
    {
        return Some((3, 0));
    }
    // xz
    if p.len() >= 5 && p[0] == 0xfd && &p[1..5] == b"7zXZ" {
        return Some((4, 0));
    }
    // legacy lzma (alone)
    if p.len() >= 5 && ((p[0] == 0xff && &p[1..5] == b"LZMA") || &p[..5] == b"]\x00\x00\x80\x00") {
        return Some((4, 1));
    }
    // lzop (R errors on lzop)
    if p.len() >= 4 && p[0] == 0x89 && &p[1..4] == b"LZO" {
        return Some((-1, 0));
    }
    // zstd
    if p.len() >= 4 && p[..4] == [0x28, 0xb5, 0x2f, 0xfd] {
        return Some((6, 0));
    }
    None
}

// R: connections.c:do_memCompress
pub fn do_memcompress(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "memCompress", 2, true)?;
    if args.get(cx, 0).as_vector::<u8>().is_none() {
        return Err(cx.error("'from' must be raw or character"));
    }
    let ty = as_integer_warn(cx, args.root(1))?;
    if !matches!(ty, 2..=5) {
        out.set(cx, args.get(cx, 0));
        return Ok(());
    }
    if ty == 2
        && let Some(ld) = libdeflate()
    {
        if cx.ext::<MemDeflateCache>().is_none() {
            cx.set_ext(MemDeflateCache::default());
        }
        let comp = cx.ext::<MemDeflateCache>().and_then(|c| c.0.take()).or_else(|| LibDeflateComp::new(ld));
        let Some(mut comp) = comp else {
            return Err(cx.error("allocation error in memCompress with libdeflate"));
        };
        let res = {
            let rv = args.get(cx, 0).as_vector::<u8>().expect("raw checked above");
            let owned;
            let from: &[u8] = match rv.as_slice() {
                Some(s) => s,
                None => {
                    owned = (0..rv.len()).map(|i| rv.get(i)).collect::<Vec<u8>>();
                    &owned
                }
            };
            comp.zlib_compress(from)
        };
        if let Some(c) = cx.ext::<MemDeflateCache>() {
            c.0.set(Some(comp));
        }
        let res = res.map_err(|m| cx.error(&m))?;
        return cx.build(out, |cx| Ok(cx.alloc_copy(&res)?.finish().into()));
    }
    let res: Vec<u8> = {
        let rv = args.get(cx, 0).as_vector::<u8>().expect("raw checked above");
        let owned;
        let from: &[u8] = match rv.as_slice() {
            Some(s) => s,
            None => {
                owned = (0..rv.len()).map(|i| rv.get(i)).collect::<Vec<u8>>();
                &owned
            }
        };
        match ty {
            2 => {
                // fallback when libdeflate is unavailable
                let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                enc.write_all(from).and_then(|()| enc.finish()).map_err(|_| "internal error in memCompress".to_string())
            }
            3 => {
                // bzip2 (level 9)
                let mut enc = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::best());
                enc.write_all(from).and_then(|()| enc.finish()).map_err(|_| "internal error in memCompress".to_string())
            }
            4 => {
                // xz (LZMA2, preset 9 | EXTREME, CRC32)
                let opts = liblzma::stream::LzmaOptions::new_preset(9 | liblzma::stream::PRESET_EXTREME)
                    .map_err(|_| "problem setting presets".to_string());
                opts.and_then(|opts| {
                    let mut filters = liblzma::stream::Filters::new();
                    filters.lzma2(&opts);
                    let stream = liblzma::stream::Stream::new_stream_encoder(&filters, liblzma::stream::Check::Crc32)
                        .map_err(|e| format!("internal error {} in memCompress", e as i32))?;
                    let mut enc = liblzma::write::XzEncoder::new_stream(Vec::new(), stream);
                    enc.write_all(from)
                        .and_then(|()| enc.finish())
                        .map_err(|_| "internal error in memCompress".to_string())
                })
            }
            5 => {
                // zstd (level 3)
                match zstd_lib() {
                    None => Err("Zstd compression support was not included in this R binary.".to_string()),
                    Some(lib) => {
                        // SAFETY: calling libzstd's `ZSTD_compressBound` / `ZSTD_compress`
                        // with valid input/output slices.
                        #[allow(unsafe_code)]
                        unsafe {
                            let bound = (lib.compress_bound)(from.len());
                            let mut buf = vec![0u8; bound];
                            let n =
                                (lib.compress)(buf.as_mut_ptr().cast(), buf.len(), from.as_ptr().cast(), from.len(), 3);
                            if (lib.is_error)(n) != 0 {
                                let msg = CStr::from_ptr((lib.get_error_name)(n)).to_string_lossy();
                                Err(format!("internal libzstd error ({msg}) in memCompress"))
                            } else {
                                buf.truncate(n);
                                Ok(buf)
                            }
                        }
                    }
                }
            }
            _ => unreachable!(),
        }
    }
    .map_err(|m| cx.error(&m))?;
    cx.build(out, |cx| Ok(cx.alloc_copy(&res)?.finish().into()))
}

// R: connections.c:do_memDecompress
pub fn do_memdecompress(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "memDecompress", 2, true)?;
    if args.get(cx, 0).as_vector::<u8>().is_none() {
        return Err(cx.error("'from' must be raw or character"));
    }
    let mut ty = as_integer_warn(cx, args.root(1))?;
    let mut subtype = 0;
    if ty == 5 {
        let mut hdr = [0u8; 10];
        let hlen = {
            let rv = args.get(cx, 0).as_vector::<u8>().expect("raw checked above");
            let n = rv.len().min(hdr.len());
            for (i, b) in hdr.iter_mut().take(n).enumerate() {
                *b = rv.get(i);
            }
            n
        };
        match detect_compression(&hdr[..hlen], true) {
            Some((-1, _)) => {
                return Err(cx.error("this is a lzop-compressed file which this build of R does not support"));
            }
            Some((t, sub)) => {
                ty = t;
                subtype = sub;
            }
            None => {
                cx.warning("unknown compression, assuming none")?;
                ty = 1;
            }
        }
    }
    if !matches!(ty, 2 | 3 | 4 | 6) {
        out.set(cx, args.get(cx, 0));
        return Ok(());
    }
    let res: Vec<u8> = {
        let rv = args.get(cx, 0).as_vector::<u8>().expect("raw checked above");
        let owned;
        let from: &[u8] = match rv.as_slice() {
            Some(s) => s,
            None => {
                owned = (0..rv.len()).map(|i| rv.get(i)).collect::<Vec<u8>>();
                &owned
            }
        };
        match ty {
            2 => {
                // gzip or zlib (single stream, matching GNU R / libdeflate)
                let mut buf = Vec::new();
                let r = if from.len() >= 2 && from[0] == 0x1f && from[1] == 0x8b {
                    let mut dec = flate2::read::GzDecoder::new(from);
                    dec.read_to_end(&mut buf)
                } else {
                    let mut dec = flate2::read::ZlibDecoder::new(from);
                    dec.read_to_end(&mut buf)
                };
                r.map(|_| buf).map_err(|_| "internal error 1 in memDecompress(type = \"libdeflate\")".to_string())
            }
            3 => {
                // bzip2 (single stream, matching BZ2_bzBuffToBuffDecompress)
                let mut buf = Vec::new();
                let mut dec = bzip2::read::BzDecoder::new(from);
                dec.read_to_end(&mut buf).map(|_| buf).map_err(|e| {
                    let code = if from.len() < 4 || &from[..3] != b"BZh" || !(b'1'..=b'9').contains(&from[3]) {
                        -5 // BZ_DATA_ERROR_MAGIC
                    } else if e.kind() == std::io::ErrorKind::UnexpectedEof {
                        -7 // BZ_UNEXPECTED_EOF
                    } else {
                        -4 // BZ_DATA_ERROR
                    };
                    format!("internal error {code} in memDecompress(type = \"bzip2\")")
                })
            }
            4 => 'xz: {
                // R: connections.c:do_memDecompress (case 4: xz / legacy lzma)
                // Keep a single streaming decoder across buffer doublings instead of
                // restarting LZMA2 from byte 0 on every growth.
                let mut stream = match if subtype == 1 {
                    liblzma::stream::Stream::new_lzma_decoder(536_870_912)
                } else {
                    liblzma::stream::Stream::new_stream_decoder(536_870_912, liblzma::stream::CONCATENATED)
                } {
                    Ok(s) => s,
                    Err(e) => break 'xz Err(format!("cannot initialize lzma decoder, error {}", e as i32)),
                };
                let mut buf = vec![0u8; from.len().saturating_mul(3).max(64)];
                loop {
                    let in_pos = stream.total_in() as usize;
                    let out_pos = stream.total_out() as usize;
                    if out_pos == buf.len() {
                        let new_len = buf.len().saturating_mul(2).max(buf.len().saturating_add(64));
                        if buf.try_reserve(new_len - buf.len()).is_err() {
                            break Err("cannot allocate memory for xz decompression".to_string());
                        }
                        buf.resize(new_len, 0);
                    }
                    let res = stream.process(&from[in_pos..], &mut buf[out_pos..], liblzma::stream::Action::Finish);
                    let consumed = stream.total_in() as usize;
                    let produced = stream.total_out() as usize;
                    if consumed < from.len() {
                        match res {
                            // R: connections.c:7382: grow output buffer on LZMA_OK or
                            // LZMA_BUF_ERROR (mapped to Status::MemNeeded by liblzma-rs).
                            Ok(liblzma::stream::Status::Ok | liblzma::stream::Status::MemNeeded) => {
                                if produced == buf.len() {
                                    let new_len = buf.len().saturating_mul(2).max(buf.len().saturating_add(64));
                                    if buf.try_reserve(new_len - buf.len()).is_err() {
                                        break Err("cannot allocate memory for xz decompression".to_string());
                                    }
                                    buf.resize(new_len, 0);
                                } else {
                                    // Decoder made no forward progress with spare output space:
                                    // avoid an infinite loop on malformed input.
                                    break Err(format!(
                                        "internal error 10 in memDecompress(type = \"xz\") at {}",
                                        from.len() - consumed
                                    ));
                                }
                            }
                            Ok(liblzma::stream::Status::StreamEnd) => {
                                // LZMA_STREAM_END = 1
                                break Err(format!(
                                    "internal error 1 in memDecompress(type = \"xz\") at {}",
                                    from.len() - consumed
                                ));
                            }
                            Ok(liblzma::stream::Status::GetCheck) => {
                                // LZMA_GET_CHECK = 3
                                break Err(format!(
                                    "internal error 3 in memDecompress(type = \"xz\") at {}",
                                    from.len() - consumed
                                ));
                            }
                            Err(e) => {
                                let code = match e {
                                    liblzma::stream::Error::Mem => 5,
                                    liblzma::stream::Error::MemLimit => 6,
                                    liblzma::stream::Error::Format => 7,
                                    liblzma::stream::Error::Options => 8,
                                    liblzma::stream::Error::Data => 9,
                                    liblzma::stream::Error::Program => 11,
                                    _ => 9,
                                };
                                break Err(format!(
                                    "internal error {code} in memDecompress(type = \"xz\") at {}",
                                    from.len() - consumed
                                ));
                            }
                        }
                    } else if matches!(res, Ok(liblzma::stream::Status::Ok | liblzma::stream::Status::MemNeeded))
                        && produced == buf.len()
                    {
                        // All input consumed into decoder's internal buffer, but output filled
                        // `buf` completely: double `buf` and drain remaining decompressed bytes.
                        let new_len = buf.len().saturating_mul(2).max(buf.len().saturating_add(64));
                        if buf.try_reserve(new_len - buf.len()).is_err() {
                            break Err("cannot allocate memory for xz decompression".to_string());
                        }
                        buf.resize(new_len, 0);
                    } else {
                        buf.truncate(produced);
                        break Ok(buf);
                    }
                }
            }
            6 => {
                // zstd
                match zstd_lib() {
                    None => Err("Zstd compression support was not included in this R binary.".to_string()),
                    Some(lib) => {
                        // SAFETY: calling libzstd's frame size and decompress C APIs with
                        // valid input/output slices.
                        #[allow(unsafe_code)]
                        unsafe {
                            let mut outlen = (lib.get_frame_content_size)(from.as_ptr().cast(), from.len());
                            if outlen == ZSTD_CONTENTSIZE_UNKNOWN {
                                if let Some(bound_fn) = lib.decompress_bound {
                                    outlen = bound_fn(from.as_ptr().cast(), from.len());
                                }
                            }
                            if outlen == ZSTD_CONTENTSIZE_ERROR || outlen == ZSTD_CONTENTSIZE_UNKNOWN {
                                Err("internal error in memDecompress(type = \"zstd\")".to_string())
                            } else if let Ok(cap) = usize::try_from(outlen) {
                                let mut buf = Vec::new();
                                if buf.try_reserve_exact(cap).is_err() {
                                    Err("cannot allocate memory for zstd decompression".to_string())
                                } else {
                                    buf.resize(cap, 0u8);
                                    let n = (lib.decompress)(
                                        buf.as_mut_ptr().cast(),
                                        buf.len(),
                                        from.as_ptr().cast(),
                                        from.len(),
                                    );
                                    if (lib.is_error)(n) != 0 {
                                        let msg = CStr::from_ptr((lib.get_error_name)(n)).to_string_lossy();
                                        Err(format!("internal error in memDecompress({msg})"))
                                    } else {
                                        buf.truncate(n);
                                        Ok(buf)
                                    }
                                }
                            } else {
                                Err("cannot allocate memory for zstd decompression".to_string())
                            }
                        }
                    }
                }
            }
            _ => unreachable!(),
        }
    }
    .map_err(|m| cx.error(&m))?;
    cx.build(out, |cx| Ok(cx.alloc_copy(&res)?.finish().into()))
}
