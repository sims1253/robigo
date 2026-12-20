// libdeflate's zlib decompressor (vendor/libdeflate in this crate, MIT, so
// that the package carries it: docs/distribution.md): what GNU R's
// R_decompress1 calls for the lazy-load databases' records
// (serialize::inflate). Built with upstream's release flags (CMakeLists.txt:
// `-O2 -DNDEBUG`), fixed here rather than taken from cargo's profile, so the
// decoder's instructions are the same in every profile the perf rows build.
#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start

// Rebuild the build script itself when another checkout built last in a shared
// target directory (`.cargo/config.toml` sets `ROBIGO_WORKTREE`).
const _: Option<&str> = option_env!("ROBIGO_WORKTREE");
fn main() {
    // Rerun when another checkout built last (.cargo/config.toml).
    println!("cargo:rerun-if-env-changed=ROBIGO_WORKTREE");
    // (the package's directory now, from cargo's environment, not
    // `env!` when this script was compiled: cargo reuses a compiled build
    // script across the checkouts that share a target directory, so a
    // compile-time path would build another checkout's sources)
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("robigo-rt: cargo sets CARGO_MANIFEST_DIR");
    emit_tcache_fingerprint(std::path::Path::new(&manifest));
    let dir = std::path::Path::new(&manifest).join("vendor/libdeflate");
    println!("cargo:rerun-if-changed={}", dir.display());
    // Expose LIBDEFLATE_VERSION_STRING for extSoftVersion()[["libdeflate"]].
    let header = std::fs::read_to_string(dir.join("libdeflate.h")).expect("robigo-rt: read libdeflate.h");
    let libdeflate_ver = header
        .lines()
        .find_map(|l| {
            let rest = l.strip_prefix("#define LIBDEFLATE_VERSION_STRING")?.trim();
            rest.strip_prefix('"')?.strip_suffix('"')
        })
        .expect("robigo-rt: LIBDEFLATE_VERSION_STRING in libdeflate.h");
    println!("cargo:rustc-env=ROBIGO_LIBDEFLATE_VERSION={libdeflate_ver}");
    let lib = dir.join("lib");
    cc::Build::new()
        .file(lib.join("deflate_decompress.c"))
        .file(lib.join("zlib_decompress.c"))
        .file(lib.join("adler32.c"))
        .file(lib.join("utils.c"))
        // (each compiles to nothing on the other architectures)
        .file(lib.join("x86/cpu_features.c"))
        .file(lib.join("arm/cpu_features.c"))
        .include(&dir)
        .opt_level(2)
        .define("NDEBUG", None)
        .flag_if_supported("-std=gnu99")
        // (upstream's sources, unmodified: their warnings are upstream's)
        .warnings(false)
        .compile("robigo_libdeflate");
}

/// Deterministic 20-byte (160-bit) compatibility fingerprint of `robigo-rt`
/// and its workspace runtime dependencies for `.rtc` translation caches
/// (`ROBIGO_TCACHE_FINGERPRINT`): SHA-256 over crate version, target ABI,
/// feature flags, `Cargo.toml`, every `.rs` source file under `src/`, and the
/// `src/` trees of workspace dependency crates whose semantics/layouts affect
/// compiled translations (`robigo-heap`, `robigo-numerics`, `robigo-rtcore`,
/// `robigo-rtbuiltins`, `robigo-syntax`, `robigo-text`). Identical for
/// `robigo`, `robigo-rt`, and `libR.so` built from the same tree, with no
/// `/proc/self/exe` dependency.
fn emit_tcache_fingerprint(manifest: &std::path::Path) {
    // Known-answer self-check for the inline FIPS 180-4 SHA-256 implementation.
    sha256_self_test();
    let mut sha = Sha256::new();
    for key in [
        "CARGO_PKG_VERSION",
        "TARGET",
        "CARGO_CFG_TARGET_ARCH",
        "CARGO_CFG_TARGET_OS",
        "CARGO_CFG_TARGET_ENV",
        "CARGO_CFG_TARGET_POINTER_WIDTH",
        "CARGO_CFG_TARGET_ENDIAN",
    ] {
        sha.update(key.as_bytes());
        sha.update(b"=");
        sha.update(std::env::var(key).unwrap_or_default().as_bytes());
        sha.update(b"\0");
    }
    for feat in ["CARGO_FEATURE_JIT", "CARGO_FEATURE_POISON_DEAD"] {
        sha.update(feat.as_bytes());
        sha.update(if std::env::var_os(feat).is_some() { b"=1\0" } else { b"=0\0" });
    }
    // Toolchain version and build flags: they can change what the translator
    // emits or what debug checks accept without any source file changing,
    // while remaining identical across `robigo`, `robigo-rt`, and `libR.so`
    // built from the same profile and toolchain.
    for key in ["PROFILE", "OPT_LEVEL", "DEBUG", "CARGO_ENCODED_RUSTFLAGS"] {
        sha.update(key.as_bytes());
        sha.update(b"=");
        sha.update(std::env::var(key).unwrap_or_default().as_bytes());
        sha.update(b"\0");
    }
    if let Ok(rustc) = std::env::var("RUSTC") {
        let ver = std::process::Command::new(&rustc)
            .arg("-vV")
            .output()
            .map(|o| o.stdout)
            .unwrap_or_else(|_| rustc.into_bytes());
        sha.update(b"RUSTC_VV=");
        sha.update(&ver);
        sha.update(b"\0");
    }
    let cargo_toml = manifest.join("Cargo.toml");
    if cargo_toml.is_file() {
        println!("cargo:rerun-if-changed={}", cargo_toml.display());
        let bytes =
            std::fs::read(&cargo_toml).unwrap_or_else(|e| panic!("robigo-rt: read {}: {e}", cargo_toml.display()));
        sha.update(b"Cargo.toml\0");
        sha.update(&(bytes.len() as u64).to_le_bytes());
        sha.update(&bytes);
    }
    let src = manifest.join("src");
    let mut files = Vec::new();
    collect_rs_files(&src, &src, "", &mut files);
    if let Some(crates_dir) = manifest.parent() {
        for dep in
            ["robigo-heap", "robigo-numerics", "robigo-rtbuiltins", "robigo-rtcore", "robigo-syntax", "robigo-text"]
        {
            let dep_src = crates_dir.join(dep).join("src");
            if dep_src.is_dir() {
                collect_rs_files(&dep_src, &dep_src, dep, &mut files);
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    for (rel, path) in files {
        println!("cargo:rerun-if-changed={}", path.display());
        sha.update(rel.as_bytes());
        sha.update(b"\0");
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("robigo-rt: read {}: {e}", path.display()));
        sha.update(&(bytes.len() as u64).to_le_bytes());
        sha.update(&bytes);
    }
    let digest = sha.finalize();
    let mut hex = String::with_capacity(40);
    for &b in &digest[..20] {
        hex.push_str(&format!("{b:02x}"));
    }
    println!("cargo:rustc-env=ROBIGO_TCACHE_FINGERPRINT={hex}");
}

fn sha256_self_test() {
    let hex_of = |msg: &[u8]| {
        let mut s = Sha256::new();
        s.update(msg);
        let d = s.finalize();
        let mut out = String::with_capacity(64);
        for b in d {
            out.push_str(&format!("{b:02x}"));
        }
        out
    };
    assert_eq!(
        hex_of(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "robigo-rt: SHA-256 empty self-test failed"
    );
    assert_eq!(
        hex_of(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "robigo-rt: SHA-256 abc self-test failed"
    );
    // 56 bytes: message + 0x80 overflows the 64-byte block, exercising
    // `Sha256::finalize`'s extra-block padding branch (FIPS 180-4 vector).
    assert_eq!(
        hex_of(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        "robigo-rt: SHA-256 56-byte self-test failed"
    );
}

fn collect_rs_files(
    root: &std::path::Path,
    dir: &std::path::Path,
    prefix: &str,
    out: &mut Vec<(String, std::path::PathBuf)>,
) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let rd = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("robigo-rt: read_dir {}: {e}", dir.display()));
    for entry in rd {
        let entry = entry.expect("robigo-rt: dir entry");
        let path = entry.path();
        // `file_type()` does not traverse symlinks, avoiding symlink loops.
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            collect_rs_files(root, &path, prefix, out);
        } else if entry.file_type().is_ok_and(|t| t.is_file()) && path.extension().is_some_and(|e| e == "rs") {
            let rel = path.strip_prefix(root).expect("under src").to_string_lossy().replace('\\', "/");
            let key = if prefix.is_empty() { rel } else { format!("{prefix}/{rel}") };
            out.push((key, path));
        }
    }
}

/// Minimal FIPS 180-4 SHA-256 (zero build-dependency footprint).
struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            h: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19],
            buf: [0; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len += data.len() as u64;
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().unwrap();
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len * 8;
        self.update(&[0x80]);
        if self.buf_len > 56 {
            let zeros = [0u8; 64];
            let pad = 64 - self.buf_len;
            self.update(&zeros[..pad]);
        }
        let zeros = [0u8; 56];
        let pad = 56 - self.buf_len;
        if pad > 0 {
            self.update(&zeros[..pad]);
        }
        self.update(&bit_len.to_be_bytes());
        let mut out = [0u8; 32];
        for (i, &w) in self.h.iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
            0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
            0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
            0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
            0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
            0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
            0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[4 * i..4 * i + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in self.h.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(delta);
        }
    }
}
