//! connections.c's C view (the A5 note's decision C): `getConnection`,
//! `R_GetConnection` and `Rconn_fgetc`, and the methods a connection's
//! `struct Rconn` points at (`con->open(con)`, ...), which call
//! robigo-rt's connections. The struct is the connection's own state
//! (`robigo_rt::rconn`), so what C writes there is what R sees.

use crate::entry;
use crate::errors::not_yet;
use robigo_rt::rconn::{CMethods, RconnC};
use robigo_rtcore::{Cx, Sexp};
use std::ffi::{CStr, c_char, c_int, c_void};

unsafe extern "C" {
    pub(crate) fn robigo_rtapi_conn_vfprintf(con: *mut RconnC, format: *const c_char, ap: *mut c_void) -> c_int;
}

/// The methods every connection's `struct Rconn` points at, installed in
/// `cx`'s isolate.
pub(crate) fn install(cx: &mut Cx) {
    robigo_rt::connections::set_c_methods(
        cx,
        CMethods {
            open: robigo_rtapi_conn_open,
            close: robigo_rtapi_conn_close,
            destroy: robigo_rtapi_conn_destroy,
            vfprintf: robigo_rtapi_conn_vfprintf,
            fgetc: robigo_rtapi_conn_fgetc,
            fgetc_internal: robigo_rtapi_conn_fgetc_internal,
            seek: robigo_rtapi_conn_seek,
            truncate: robigo_rtapi_conn_truncate,
            fflush: robigo_rtapi_conn_fflush,
            read: robigo_rtapi_conn_read,
            write: robigo_rtapi_conn_write,
        },
    );
    robigo_rt::connections::set_conn_finalizer(cx, register_builtin_conn_finalizer);
}

fn register_builtin_conn_finalizer(
    cx: &mut Cx,
    ncon: i32,
    ex_ptr: robigo_rtcore::Root<'_>,
) -> robigo_rtcore::RResult<()> {
    cx.scope(|cx, s| {
        let weak = crate::memory::register_c_finalizer_ex(
            cx,
            s,
            ex_ptr,
            robigo_rtapi_conn_finalizer as *const c_void,
            false,
            robigo_inputs::Why::rebuilt(
                "a connection's finalizer (the connection table)",
                "made again with the connection table",
            ),
        )?;
        robigo_rt::connections::set_custom_ex_ptr_weak(cx, ncon, weak);
        Ok(())
    })
}

entry! {
    /// `getConnection(n)`: connection `n`'s `struct Rconn` ("invalid
    /// connection" for none).
    // R: connections.c:getConnection
    [1] fn getConnection(n: c_int) -> *mut c_void => |cx, _s| {
        Ok(robigo_rt::connections::get_connection(cx, n)?.cast())
    }

    /// `R_GetConnection(sConn)`: the connection object's `struct Rconn`.
    // R: connections.c:R_GetConnection
    [1] fn R_GetConnection(sconn: Sexp) -> *mut c_void => |cx, _s| {
        if !robigo_rtbuiltins::attrib::inherits(sconn.bind(cx), b"connection") {
            return Err(cx.error("invalid connection"));
        }
        let n = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, sconn)?;
        Ok(robigo_rt::connections::get_connection(cx, n)?.cast())
    }

    /// `Rconn_fgetc(con)`.
    // R: connections.c:Rconn_fgetc
    [1] fn Rconn_fgetc(con: *mut c_void) -> c_int => |cx, _s| {
        robigo_rt::connections::rconn_fgetc(cx, con.cast())
    }

    /// `con->open(con)`.
    [1] fn robigo_rtapi_conn_open(con: *mut RconnC) -> c_int => |cx, _s| {
        Ok(robigo_rt::connections::c_open(cx, con)? as c_int)
    }

    /// `con->close(con)`.
    [1] fn robigo_rtapi_conn_close(con: *mut RconnC) -> () => |cx, _s| {
        robigo_rt::connections::c_close(cx, con)
    }

    /// `con->destroy(con)`: GNU R's `con_destroy` frees the private part;
    /// C has no reason to call it.
    [1] fn robigo_rtapi_conn_destroy(con: *mut RconnC) -> () => |cx, _s| {
        let _ = con;
        Err(not_yet(cx, "a connection's destroy method called from C"))
    }

    /// `con->vfprintf` backend called from `api.c` after `vsnprintf`.
    [3] fn robigo_rtapi_conn_write_formatted(con: *mut RconnC, ptr: *const c_char, len: usize) -> c_int => |cx, _s| {
        let buf: &[u8] = if len == 0 {
            &[]
        } else {
            // SAFETY: `api.c` passes a valid formatted buffer of `len` bytes.
            unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) }
        };
        robigo_rt::connections::c_vfprintf(cx, con, buf)
    }

    /// `Rf_con_pushback(con, newLine, line)`.
    // R: connections.c:con_pushback
    [3] fn Rf_con_pushback(con: *mut RconnC, new_line: c_int, line: *const c_char) -> () => |cx, _s| {
        // SAFETY: GNU R's `con_pushback` takes a NUL-terminated C string.
        let bytes = if line.is_null() { &[][..] } else { unsafe { CStr::from_ptr(line) }.to_bytes() };
        robigo_rt::connections::c_push_back(cx, con, new_line != 0, bytes)
    }

    /// `con->fgetc(con)` (`dummy_fgetc`).
    [1] fn robigo_rtapi_conn_fgetc(con: *mut RconnC) -> c_int => |cx, _s| {
        robigo_rt::connections::c_fgetc(cx, con)
    }

    /// `con->fgetc_internal(con)`.
    [1] fn robigo_rtapi_conn_fgetc_internal(con: *mut RconnC) -> c_int => |cx, _s| {
        robigo_rt::connections::c_fgetc_internal(cx, con)
    }

    /// `con->seek(con, where, origin, rw)`.
    [3] fn robigo_rtapi_conn_seek(con: *mut RconnC, at: f64, origin: c_int, rw: c_int) -> f64 => |cx, _s| {
        robigo_rt::connections::c_seek(cx, con, at, origin, rw)
    }

    /// `con->truncate(con)`.
    [1] fn robigo_rtapi_conn_truncate(con: *mut RconnC) -> () => |cx, _s| {
        robigo_rt::connections::c_truncate(cx, con)
    }

    /// `con->fflush(con)`.
    [1] fn robigo_rtapi_conn_fflush(con: *mut RconnC) -> c_int => |cx, _s| {
        robigo_rt::connections::c_fflush(cx, con)
    }

    /// `con->read(ptr, size, nitems, con)`.
    [4] fn robigo_rtapi_conn_read(ptr: *mut c_void, size: usize, nitems: usize, con: *mut RconnC) -> usize => |cx, _s| {
        let n = size.saturating_mul(nitems);
        // (an empty request still goes to the method: file_read moves to the
        // read position first, which writes pending output)
        let buf: &mut [u8] = if n == 0 {
            &mut []
        } else {
            // SAFETY: C's contract: room for nitems items of size bytes.
            unsafe { std::slice::from_raw_parts_mut(ptr.cast::<u8>(), n) }
        };
        robigo_rt::connections::c_read(cx, buf, size, con)
    }

    /// `con->write(ptr, size, nitems, con)`.
    [4] fn robigo_rtapi_conn_write(ptr: *const c_void, size: usize, nitems: usize, con: *mut RconnC) -> usize => |cx, _s| {
        let n = size.saturating_mul(nitems);
        // (an empty request still goes to the method, as file_write's
        // move to the write position does)
        let buf: &[u8] = if n == 0 {
            &[]
        } else {
            // SAFETY: C's contract: nitems items of size bytes.
            unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), n) }
        };
        robigo_rt::connections::c_write(cx, buf, size, con)
    }

    /// `R_new_custom_connection(description, mode, class_name, ptr)`.
    // R: connections.c:R_new_custom_connection
    [4] fn R_new_custom_connection(
        description: *const c_char,
        mode: *const c_char,
        class_name: *const c_char,
        ptr: *mut c_void,
    ) -> Sexp => |cx, s| {
        crate::memory::safepoint(cx)?;
        // SAFETY: C's contract: `description` is NULL or a NUL-terminated string.
        let desc = if description.is_null() { &[][..] } else { unsafe { CStr::from_ptr(description) }.to_bytes() };
        // SAFETY: C's contract: `mode` is NULL or a NUL-terminated string.
        let mode_s = if mode.is_null() { "" } else { unsafe { CStr::from_ptr(mode) }.to_str().unwrap_or("") };
        // SAFETY: C's contract: `class_name` is NULL or a NUL-terminated string.
        let cls = if class_name.is_null() { &[][..] } else { unsafe { CStr::from_ptr(class_name) }.to_bytes() };
        let (ncon, con_ptr, id_ptr) = robigo_rt::connections::new_custom_connection_slot(cx, desc, mode_s, cls)?;
        let ex_ptr = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let tag = robigo_rtcore::Ref::from(cx.install(b"connection")?).sexp();
                let nil = cx.nil().sexp();
                // SAFETY: allocates an EXTPTRSXP with untraced `id_ptr`, tag, and nil prot.
                unsafe {
                    let x = cx.alloc_node_raw(robigo_rtcore::types::EXTPTRSXP, nil, nil, tag)?;
                    x.set_extptr_addr_for(
                        id_ptr.cast(),
                        robigo_inputs::Why::blocks("R_new_custom_connection(): a C package's connection"),
                    );
                    Ok(robigo_rtcore::Ref::from_sexp(x, cx))
                }
            })
        })?;
        // SAFETY: `ex_ptr` is a live EXTPTRSXP of this isolate; mark as seen by C
        // so `ROBIGO_GC_MOVE=1` keeps `con->ex_ptr` stable while `ex_ptr` lives.
        unsafe {
            let sexp = ex_ptr.bind(cx).sexp();
            cx.hand_to_c(sexp);
            (*con_ptr).ex_ptr = sexp.as_ptr().cast();
        }
        let weak = crate::memory::register_c_finalizer_ex(
            cx,
            s,
            ex_ptr,
            robigo_rtapi_conn_finalizer as *const c_void,
            false,
            robigo_inputs::Why::blocks("R_new_custom_connection(): a C package's connection and its finalizer"),
        )?;
        robigo_rt::connections::set_custom_ex_ptr_weak(cx, ncon, weak);
        let ans = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut v = cx.alloc_copy(&[ncon])?;
                let mut cl = cx.alloc_vector::<robigo_rtcore::Char<'_>>(2)?;
                cl.set(0, cx.mk_char(cls, robigo_rtcore::Encoding::Native)?);
                cl.set(1, cx.mk_char(b"connection", robigo_rtcore::Encoding::Native)?);
                let mut a = robigo_rtbuiltins::attrib::Attrs::new();
                a.set_class(cx.sym(robigo_rtcore::RSym::Class), Some(cl.finish().into()));
                a.install(robigo_rtbuiltins::attrib::Attr { tag: cx.install(b"conn_id")?, value: ex_ptr.bind(cx) });
                a.apply(cx, &mut v)?;
                Ok(v.finish().into())
            })
        })?;
        if !ptr.is_null() {
            // SAFETY: caller passed `Rconnection *ptr` (`*mut *mut RconnC`).
            unsafe { *(ptr as *mut *mut RconnC) = con_ptr };
        }
        Ok(ans.bind(cx).sexp())
    }

    /// `conFinalizer(ptr)` for custom connections.
    [1] fn robigo_rtapi_conn_finalizer(ptr: Sexp) -> () => |cx, _s| {
        let r = ptr.bind(cx);
        if r.sexptype() != robigo_rtcore::types::EXTPTRSXP {
            return Ok(());
        }
        // SAFETY: `r` is a live EXTPTRSXP; read its untraced address and clear it
        // (matching GNU R's `R_ClearExternalPtr(ptr)` in `conFinalizer`).
        let addr = unsafe {
            let sexp = r.sexp();
            let a = sexp.car().as_ptr().cast::<c_void>();
            sexp.set_extptr_addr(std::ptr::null_mut());
            a
        };
        robigo_rt::connections::finalize_connection_by_id(cx, addr)
    }

    /// `R_ReadConnection(con, buf, n)`.
    // R: connections.c:R_ReadConnection
    [3] fn R_ReadConnection(con: *mut RconnC, buf: *mut c_void, n: usize) -> usize => |cx, _s| {
        if con.is_null() {
            return Err(cx.error("invalid connection"));
        }
        // SAFETY: `con` is a live `Rconnection` from `R_GetConnection` or `R_new_custom_connection`.
        let (isopen, canread, read_fn) = unsafe { ((*con).isopen != 0, (*con).canread != 0, (*con).read) };
        if !isopen {
            return Err(cx.error("connection is not open"));
        }
        if !canread {
            return Err(cx.error("cannot read from this connection"));
        }
        let Some(f) = read_fn else {
            return Err(cx.error("cannot read from this connection"));
        };
        // SAFETY: `f` is `size_t (*read)(void *, size_t, size_t, Rconnection)`.
        match unsafe {
            cx.call_native6(
                f as *const c_void,
                [buf as usize, 1, n, con as usize, 0, 0],
                0,
                robigo_rtcore::Ret6::Word,
            )
        }? {
            robigo_rtcore::Native6::Word(w) => Ok(w),
            _ => unreachable!(),
        }
    }

    /// `R_WriteConnection(con, buf, n)`.
    // R: connections.c:R_WriteConnection
    [3] fn R_WriteConnection(con: *mut RconnC, buf: *const c_void, n: usize) -> usize => |cx, _s| {
        if con.is_null() {
            return Err(cx.error("invalid connection"));
        }
        // SAFETY: `con` is a live `Rconnection` from `R_GetConnection` or `R_new_custom_connection`.
        let (isopen, canwrite, write_fn) = unsafe { ((*con).isopen != 0, (*con).canwrite != 0, (*con).write) };
        if !isopen {
            return Err(cx.error("connection is not open"));
        }
        if !canwrite {
            return Err(cx.error("cannot write to this connection"));
        }
        let Some(f) = write_fn else {
            return Err(cx.error("cannot write to this connection"));
        };
        // SAFETY: `f` is `size_t (*write)(const void *, size_t, size_t, Rconnection)`.
        match unsafe {
            cx.call_native6(
                f as *const c_void,
                [buf as usize, 1, n, con as usize, 0, 0],
                0,
                robigo_rtcore::Ret6::Word,
            )
        }? {
            robigo_rtcore::Native6::Word(w) => Ok(w),
            _ => unreachable!(),
        }
    }

    /// `R_Serialize(object, stream)`.
    // R: serialize.c:R_Serialize
    [2] fn R_Serialize(object: Sexp, stream: *mut c_void) -> () => |cx, _s| {
        if stream.is_null() {
            return Err(cx.error("invalid output stream"));
        }
        // SAFETY: `stream` is a caller-initialized `struct R_outpstream_st`.
        let st = unsafe { &*(stream as *const ROutPStreamSt) };
        if st.out_persist_hook_func.is_some() {
            return Err(not_yet(cx, "R_Serialize with OutPersistHookFunc"));
        }
        let fmt = match st.kind {
            1 => robigo_rt::serialize::Format::Ascii,
            2 => robigo_rt::serialize::Format::Binary,
            3 => robigo_rt::serialize::Format::Xdr,
            4 => robigo_rt::serialize::Format::AsciiHex,
            _ => return Err(cx.error("unsupported serialization format")),
        };
        let version = if st.version == 0 { 3 } else { st.version };
        let (bytes, chunks) = robigo_rt::serialize::serialize_chunked(cx, object, fmt, version, None)?;
        if let Some(out_bytes) = st.out_bytes {
            let mut pos = 0usize;
            for len in chunks {
                let end = (pos + len).min(bytes.len());
                let slice = &bytes[pos..end];
                pos = end;
                let mut offset = 0usize;
                while offset < slice.len() {
                    let chunk = (slice.len() - offset).min(c_int::MAX as usize);
                    let ptr = slice[offset..].as_ptr() as usize;
                    // SAFETY: `out_bytes` is `void (*)(R_outpstream_t, void *, int)`.
                    unsafe {
                        cx.call_native6(
                            out_bytes as *const c_void,
                            [stream as usize, ptr, chunk, 0, 0, 0],
                            0,
                            robigo_rtcore::Ret6::Word,
                        )?;
                    }
                    offset += chunk;
                }
            }
        } else if let Some(out_char) = st.out_char {
            for &b in &bytes {
                // SAFETY: `out_char` is `void (*)(R_outpstream_t, int)`.
                unsafe {
                    cx.call_native6(
                        out_char as *const c_void,
                        [stream as usize, b as usize, 0, 0, 0, 0],
                        0,
                        robigo_rtcore::Ret6::Word,
                    )?;
                }
            }
        }
        Ok(())
    }
}

/// GNU R's `struct R_outpstream_st` (`Rinternals.h`).
#[repr(C)]
struct ROutPStreamSt {
    data: *mut c_void,
    kind: c_int,
    version: c_int,
    out_char: Option<unsafe extern "C" fn(*mut c_void, c_int)>,
    out_bytes: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, c_int)>,
    out_persist_hook_func: Option<unsafe extern "C" fn(Sexp, Sexp) -> Sexp>,
    out_persist_hook_data: Sexp,
}

/// `R_InitOutPStream(stream, data, type, version, outchar, outbytes, phook, pdata)`.
///
/// # Safety
/// `stream` must point to a writable `struct R_outpstream_st`.
// R: serialize.c:R_InitOutPStream
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_InitOutPStream(
    stream: *mut c_void,
    data: *mut c_void,
    kind: c_int,
    version: c_int,
    out_char: Option<unsafe extern "C" fn(*mut c_void, c_int)>,
    out_bytes: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, c_int)>,
    phook: Option<unsafe extern "C" fn(Sexp, Sexp) -> Sexp>,
    pdata: Sexp,
) {
    let default_ver = || {
        robigo_inputs::var("R_DEFAULT_SERIALIZE_VERSION")
            .ok()
            .and_then(|s| s.parse::<c_int>().ok())
            .filter(|&v| v == 2 || v == 3)
            .unwrap_or(3)
    };
    let ver = if version != 0 { version } else { default_ver() };
    // SAFETY: caller's contract: `stream` points to a valid `struct R_outpstream_st`.
    unsafe {
        *(stream as *mut ROutPStreamSt) = ROutPStreamSt {
            data,
            kind,
            version: ver,
            out_char,
            out_bytes,
            out_persist_hook_func: phook,
            out_persist_hook_data: pdata,
        };
    }
}
