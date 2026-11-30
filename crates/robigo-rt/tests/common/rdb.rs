//! GNU R's lazy-load databases read record by record, for the tests that
//! read the oracle image's (`ROBIGO_ORACLE_LIBRARY`): robigo-rt's
//! rdb_roundtrip.rs and robigo-rtapi's rdb_crosscheck.rs, which includes
//! this file by its path (`#[path = ...] mod rdb;`). The hooks restore each
//! persistent name and namespace reference to a stand-in environment of its
//! own, and write the same name back.
//!
//! Compiled into robigo-rtapi's test target too: every `use` here resolves
//! against robigo-rtapi's dependencies as well (its Cargo.toml keeps flate2
//! for this file), and moving or renaming the file breaks that crate's tests.

#![allow(dead_code)]

use robigo_rt::serialize::unserialize_bytes;
use robigo_rtcore::{Args, Cx, Global, Out, RError, RResult, Ref, Root, View};
use std::cell::RefCell;
use std::io::Read;

/// The message of the error `e`, its exit resolved (unlike robigo-rt's
/// `common::message`, with no `[call head]` prefix).
pub fn exit_message(cx: &mut Cx, e: RError) -> String {
    let (v, _, _) = cx.exit_objects(&e);
    let m = match v.as_vector::<robigo_rtcore::Char<'_>>() {
        Some(s) if s.len() == 1 => String::from_utf8_lossy(s.get(0).bytes()).into_owned(),
        _ => format!("<exit {:?}>", cx.exit_info(&e)),
    };
    cx.resolve_exit(e, None);
    m
}

thread_local! {
    static ENVS: RefCell<Vec<(Vec<u8>, Global)>> = const { RefCell::new(Vec::new()) };
}

/// The restore hook: an environment per persistent name.
pub fn in_hook(cx: &mut Cx, _call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let name = match args.get(cx, 0).view() {
        View::Str(v) => v.get(0).bytes().to_vec(),
        _ => panic!("a persistent name that is not a string"),
    };
    let found = ENVS.with(|e| e.borrow().iter().find(|(n, _)| *n == name).map(|(_, g)| g.bind(cx).sexp()));
    if let Some(x) = found {
        // SAFETY: rooted by its global.
        out.set(cx, unsafe { Ref::from_sexp(x, cx) });
        return Ok(());
    }
    let o = out.root();
    cx.build(out, |cx| cx.new_env(cx.empty_env(), true, 29))?;
    let g = cx.global(o.bind(cx));
    ENVS.with(|e| e.borrow_mut().push((name, g)));
    Ok(())
}

/// The serialize hook: an environment's persistent name, if it has one.
pub fn out_hook(cx: &mut Cx, _call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let x = args.get(cx, 0).sexp();
    let name = ENVS.with(|e| e.borrow().iter().find(|(_, g)| g.bind(cx).sexp() == x).map(|(n, _)| n.clone()));
    match name {
        Some(n) => cx.build(out, |cx| cx.mk_string(&n, robigo_rtcore::Encoding::Native)),
        None => {
            out.set(cx, cx.nil());
            Ok(())
        }
    }
}

/// `..getNamespace(info, where)`: a stand-in namespace per name, which
/// `R_IsNamespaceEnv` takes for one (its `.__NAMESPACE__.$spec` is the
/// name), so it is written back as the same NAMESPACESXP.
pub fn get_namespace(cx: &mut Cx, _call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let mut key = b"ns:".to_vec();
    match args.get(cx, 0).view() {
        View::Str(v) => {
            for i in 0..v.len() {
                key.extend_from_slice(v.get(i).bytes());
                key.push(0);
            }
        }
        _ => panic!("a namespace spec that is not a string"),
    }
    let found = ENVS.with(|e| e.borrow().iter().find(|(n, _)| *n == key).map(|(_, g)| g.bind(cx).sexp()));
    if let Some(x) = found {
        // SAFETY: rooted by its global.
        out.set(cx, unsafe { Ref::from_sexp(x, cx) });
        return Ok(());
    }
    cx.scope(|cx, s| {
        let ns = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.empty_env(), true, 29)))?;
        let info = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.empty_env(), true, 29)))?;
        let spec = args.root(0);
        let spec_sym = cx.install_rooted(s, b"spec")?;
        cx.define_var(spec_sym, spec, info)?;
        let ns_sym = cx.install_rooted(s, b".__NAMESPACE__.")?;
        cx.define_var(ns_sym, info, ns)?;
        let g = cx.global(ns.bind(cx));
        ENVS.with(|e| e.borrow_mut().push((key, g)));
        out.set(cx, ns.bind(cx));
        Ok(())
    })
}

pub fn gunzip(what: &str, b: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    flate2::read::GzDecoder::new(b).read_to_end(&mut v).unwrap_or_else(|e| panic!("{what}: not gzip: {e}"));
    v
}

/// A record of an `.rdb`: its uncompressed length (4 bytes, big-endian),
/// then the zlib stream.
pub fn inflate_record(what: &str, b: &[u8]) -> Vec<u8> {
    assert!(b.len() >= 4, "{what}: a record of {} bytes, shorter than its length header", b.len());
    let n = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
    let mut v = Vec::with_capacity(n);
    flate2::read::ZlibDecoder::new(&b[4..]).read_to_end(&mut v).unwrap_or_else(|e| panic!("{what}: not zlib: {e}"));
    assert_eq!(v.len(), n, "{what}: the record inflates to {} bytes, its header says {n}", v.len());
    v
}

/// The records an `.rdx` names (its `variables` and `references`): name,
/// offset and length, each checked to lie inside the `.rdb` of
/// `rdb_len` bytes.
pub fn rdx_records(cx: &mut Cx, pkg: &str, rdx: &[u8], rdb_len: usize) -> Vec<(String, usize, usize)> {
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let idx = o.root();
        let what = format!("{pkg}.rdx");
        if let Err(e) = unserialize_bytes(cx, gunzip(&what, rdx), None, o) {
            panic!("{what} does not unserialize: {}", exit_message(cx, e));
        }
        let mut v = Vec::new();
        let l = idx.bind(cx).as_vector::<Ref<'_>>().unwrap_or_else(|| panic!("{what}: not a list"));
        assert!(l.len() >= 2, "{what}: no variables and references");
        for part in [l.get(0), l.get(1)] {
            let items = part.as_vector::<Ref<'_>>().unwrap_or_else(|| panic!("{what}: a part that is not a list"));
            let names = robigo_rtbuiltins::attrib::get_attrib(cx, part, b"names")
                .ok()
                .flatten()
                .and_then(|n| n.as_vector::<robigo_rtcore::Char<'_>>())
                .unwrap_or_else(|| panic!("{what}: a part without names"));
            for i in 0..items.len() {
                let name = String::from_utf8_lossy(names.get(i).bytes()).into_owned();
                let k = items.get(i).as_ints().unwrap_or_else(|| panic!("{what}: {name}'s key is not integers"));
                assert!(
                    k.len() == 2 && k[0] >= 0 && k[1] >= 0,
                    "{what}: {name}'s key {k:?} is not an offset and a length"
                );
                let (off, len) = (k[0] as usize, k[1] as usize);
                assert!(
                    off.checked_add(len).is_some_and(|end| end <= rdb_len),
                    "{what}: {name} at {off}+{len} runs past the .rdb's {rdb_len} bytes"
                );
                v.push((name, off, len));
            }
        }
        v
    })
}
