use robigo_rtcore::RSym;
use robigo_rtcore::{Args, Char, Cx, Encoding, Out, RResult, Ref, Root};

const MAJOR: &str = "4";
const MINOR: &str = "6.2";
const STATUS: &str = "";
const YEAR: &str = "2026";
const MONTH: &str = "10";
const DAY: &str = "29";
const SVN_REVISION: i32 = 90784;
const NICK: &str = "Diversified Portfolio";

fn platform() -> Option<(&'static str, &'static str, String)> {
    let cpu = std::env::consts::ARCH;
    if cfg!(all(target_os = "linux", target_env = "gnu")) {
        // config.guess: x86_64-pc-linux-gnu, otherwise <cpu>-unknown-linux-gnu
        let vendor = if cpu == "x86_64" { "pc" } else { "unknown" };
        Some((cpu, "linux-gnu", format!("{cpu}-{vendor}-linux-gnu")))
    } else if cfg!(target_os = "windows") {
        // GNU R on 64-bit Windows reports x86_64-w64-mingw32 / mingw32
        Some((cpu, "mingw32", format!("{cpu}-w64-mingw32")))
    } else if cfg!(target_os = "macos") {
        Some((cpu, "darwin", format!("{cpu}-apple-darwin")))
    } else if cfg!(target_os = "wasi") {
        Some((cpu, "wasi", format!("{cpu}-unknown-wasi")))
    } else {
        None
    }
}

// R: version.c:PrintVersionString
fn version_string() -> String {
    format!("R version {MAJOR}.{MINOR} ({YEAR}-{MONTH}-{DAY})")
}

pub fn version_header_no_platform() -> String {
    let mut s = version_string();
    if !NICK.is_empty() {
        s.push_str(&format!(" -- \"{NICK}\""));
    }
    s.push_str(&format!("\nCopyright (C) {YEAR} The R Foundation for Statistical Computing\n"));
    s
}

// R: version.c:PrintVersion_part_1
pub fn print_version_part_1() -> Option<String> {
    let (_, _, plat) = platform()?;
    let mut s = version_header_no_platform();
    s.push_str(&format!("Platform: {plat}"));
    // (no R_ARCH; a 64-bit build has no " (32-bit)")
    if size_of::<*const u8>() != 8 {
        s.push_str(&format!(" ({}-bit)", 8 * size_of::<*const u8>()));
    }
    s.push('\n');
    Some(s)
}

// R: version.c:do_version
pub fn do_version(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("Version", true).check_arity(cx, call, args)?;
    let Some((cpu, os, plat)) = platform() else {
        return Err(crate::util::not_yet(cx, Some(call), "R.version on this platform"));
    };
    let system = format!("{cpu}, {os}");
    let svn = SVN_REVISION.to_string();
    let vs = version_string();
    let fields: [(&str, &str); 14] = [
        ("platform", &plat),
        ("arch", cpu),
        ("os", os),
        ("system", &system),
        ("status", STATUS),
        ("major", MAJOR),
        ("minor", MINOR),
        ("year", YEAR),
        ("month", MONTH),
        ("day", DAY),
        ("svn rev", &svn),
        ("language", "R"),
        ("version.string", &vs),
        ("nickname", NICK),
    ];
    cx.build(out, |cx| {
        let mut value = cx.alloc_vector::<Ref<'_>>(fields.len())?;
        let mut names = cx.alloc_vector::<Char<'_>>(fields.len())?;
        for (i, (n, v)) in fields.iter().enumerate() {
            names.set(i, cx.mk_char(n.as_bytes(), Encoding::Native)?);
            value.set(i, cx.mk_string(v.as_bytes(), Encoding::Native)?);
        }
        let mut a = crate::attrib::Attrs::new();
        a.install(crate::attrib::Attr { tag: cx.sym(RSym::Names), value: names.finish().into() });
        a.apply(cx, &mut value)?;
        Ok(value.finish().into())
    })
}

// R: platform.c:do_compilerVersion
#[cold]
pub fn do_compiler_version(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("compilerVersion", true).check_arity(cx, call, args)?;
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(2)?;
        let empty = cx.mk_char(b"", Encoding::Native)?;
        ans.set(0, empty);
        ans.set(1, empty);
        let mut names = cx.alloc_vector::<Char<'_>>(2)?;
        names.set(0, cx.mk_char(b"C", Encoding::Native)?);
        names.set(1, cx.mk_char(b"Fortran", Encoding::Native)?);
        let mut a = crate::attrib::Attrs::new();
        a.install(crate::attrib::Attr { tag: cx.sym(RSym::Names), value: names.finish().into() });
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_platform_is_configures() {
        let want = if cfg!(all(target_os = "linux", target_env = "gnu", target_arch = "x86_64")) {
            Some(("x86_64", "linux-gnu", "x86_64-pc-linux-gnu".to_string()))
        } else if cfg!(all(target_os = "linux", target_env = "gnu", target_arch = "aarch64")) {
            Some(("aarch64", "linux-gnu", "aarch64-unknown-linux-gnu".to_string()))
        } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            Some(("aarch64", "darwin", "aarch64-apple-darwin".to_string()))
        } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            Some(("x86_64", "darwin", "x86_64-apple-darwin".to_string()))
        } else if cfg!(all(target_os = "wasi", target_arch = "wasm32")) {
            Some(("wasm32", "wasi", "wasm32-unknown-wasi".to_string()))
        } else {
            return;
        };
        assert_eq!(super::platform(), want);
    }
}
