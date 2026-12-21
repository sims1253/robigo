//! Pure-Rust port of GNU R's `tools/src/install.c`: `dirchmod` and
//! `codeFilesAppend`.

use robigo_rtcore::clib::{os_bytes, os_from_bytes};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Lgl, RResult, Root, Scope, Sexp};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::Path;

const R_PATH_MAX: usize = 4096;

#[cold]
#[cfg_attr(not(unix), allow(clippy::only_used_in_recursion))]
fn chmod_one(cx: &mut Cx, name: &[u8], grpwrt: bool) -> RResult<()> {
    if name == b"." || name == b".." {
        return Ok(());
    }
    let path_os = os_from_bytes(name);
    let path = Path::new(&*path_os);
    let Ok(meta) = robigo_inputs::metadata(path) else {
        return Ok(());
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let mask: u32 = if grpwrt { 0o664 } else { 0o644 };
        let dirmask: u32 = mask | 0o111;
        let new_mode = (meta.mode() | mask) & dirmask;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(new_mode));
        if meta.is_dir() {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(dirmask));
        }
    }

    if meta.is_dir() {
        if let Ok(entries) = robigo_inputs::read_dir(path) {
            for entry in entries.flatten() {
                let fname = entry.file_name();
                let fb = os_bytes(fname.as_os_str());
                if fb == b"." || fb == b".." {
                    continue;
                }
                let needed = name.len() + 1 + fb.len() + 1;
                if needed >= R_PATH_MAX {
                    return Err(cx.error("path too long"));
                }
                let mut child = Vec::with_capacity(needed);
                child.extend_from_slice(name);
                if !name.ends_with(b"/") {
                    child.push(b'/');
                }
                child.extend_from_slice(fb);
                chmod_one(cx, &child, grpwrt)?;
            }
        }
    }
    Ok(())
}

/// `.Call(C_dirchmod, dr, gwsxp)`
// R: tools/src/install.c:dirchmod
#[cold]
pub fn dirchmod(cx: &mut Cx, _s: Scope<'_>, dr: Root<'_>, gwsxp: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if dr.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'dir' argument"));
    }
    let dir_res = match dr.bind(cx).as_vector::<Char<'_>>() {
        None => Err("unsupported ALTREP character vector".to_owned()),
        Some(v) if v.len() == 1 => {
            let c = v.get(0);
            robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                .map(|b| b.into_owned())
                .map_err(|m| m.to_string())
        }
        Some(_) => Err("invalid 'dir' argument".to_owned()),
    };
    let dir_bytes = match dir_res {
        Ok(b) => b,
        Err(m) => return Err(cx.error(&m)),
    };
    let grpwrt = robigo_rtbuiltins::util::as_logical(cx, gwsxp.bind(cx)) != 0;
    chmod_one(cx, &dir_bytes, grpwrt)?;
    Ok(cx.nil().sexp())
}

/// `.Call(C_codeFilesAppend, f1, f2)`
// R: tools/src/install.c:codeFilesAppend
#[cold]
pub fn code_files_append(cx: &mut Cx, s: Scope<'_>, f1: Root<'_>, f2: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if f1.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'file1' argument"));
    }
    let f1_res = {
        let Some(v) = f1.bind(cx).as_vector::<Char<'_>>() else {
            return Err(cx.error("unsupported ALTREP character vector"));
        };
        if v.len() != 1 {
            return Err(cx.error("invalid 'file1' argument"));
        }
        let c = v.get(0);
        if c == cx.na_string() {
            Ok(None)
        } else {
            robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                .map(|b| Some(b.into_owned()))
                .map_err(|m| m.to_string())
        }
    };
    if f2.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'file2' argument"));
    }
    let n2 = {
        let Some(v) = f2.bind(cx).as_vector::<Char<'_>>() else {
            return Err(cx.error("unsupported ALTREP character vector"));
        };
        v.len()
    };
    if n2 < 1 {
        return crate::util::build_sexp(cx, s, |cx| Ok(cx.alloc_vector::<Lgl>(0)?.finish().into()));
    }

    let mut ans = vec![Lgl(0); n2];
    let f1_path = match f1_res {
        Ok(p) => p,
        Err(m) => return Err(cx.error(&m)),
    };

    if let Some(f1_raw) = f1_path {
        let f1_exp = crate::host::host(cx).expand_file_name(cx, &f1_raw)?;
        if let Ok(mut fp1) =
            robigo_inputs::open_with(OpenOptions::new().create(true).append(true), &*os_from_bytes(&f1_exp), false)
        {
            let mut buf = [0u8; 8192];
            for (i, slot) in ans.iter_mut().enumerate() {
                let f2_res = {
                    let v = f2.bind(cx).as_vector::<Char<'_>>().unwrap();
                    let c = v.get(i);
                    if c == cx.na_string() {
                        Ok(None)
                    } else {
                        let raw = c.bytes().to_vec();
                        robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                            .map(|b| Some((raw, b.into_owned())))
                            .map_err(|m| m.to_string())
                    }
                };
                let (raw_char, native_path) = match f2_res {
                    Ok(Some(pair)) => pair,
                    Ok(None) => continue,
                    Err(m) => return Err(cx.error(&m)),
                };
                let f2_exp = crate::host::host(cx).expand_file_name(cx, &native_path)?;
                let Ok(mut fp2) = robigo_inputs::open(&*os_from_bytes(&f2_exp)) else {
                    continue;
                };

                let write_ok = (|| -> std::io::Result<()> {
                    fp1.write_all(b"#line 1 \"")?;
                    fp1.write_all(&raw_char)?;
                    fp1.write_all(b"\"\n")?;
                    let mut last_byte: Option<u8> = None;
                    loop {
                        let nread = fp2.read(&mut buf)?;
                        if nread == 0 {
                            break;
                        }
                        fp1.write_all(&buf[..nread])?;
                        last_byte = Some(buf[nread - 1]);
                    }
                    if last_byte != Some(b'\n') {
                        fp1.write_all(b"\n")?;
                    }
                    Ok(())
                })();

                if write_ok.is_ok() {
                    *slot = Lgl(1);
                } else {
                    cx.warning("write error during file append")?;
                    *slot = Lgl(0);
                }
            }
        }
    }

    crate::util::build_sexp(cx, s, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))
}
