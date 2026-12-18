//! Wave 8B (M8 L4 Phase 2) integration tests for the pure-Rust `tools`
//! base-package native implementation replacing `tools.so`.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#[path = "common/db_tree.rs"]
mod db_tree;

use std::path::{Path, PathBuf};

fn run_rt(expr: &str) -> (String, String, Option<i32>) {
    let home = db_tree::home_in(&std::env::temp_dir(), "robigo-tools-test");
    let mut cmd = db_tree::rt_command();
    db_tree::without_modes(&mut cmd);
    let out = cmd
        .args(["--vanilla", "--no-echo", "-e", expr])
        .current_dir(&home)
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .env("ROBIGO_RT_BOOT", "rdb")
        .env("LC_ALL", "C.UTF-8")
        .env_remove("R_DEFAULT_PACKAGES")
        .env_remove("R_HOME")
        .output()
        .expect("spawn robigo-rt");
    let _ = std::fs::remove_dir_all(&home);
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

#[test]
fn tools_dll_registration_and_symbols() {
    let expr = r##"
        library(tools)
        dlls <- getLoadedDLLs()
        stopifnot("tools" %in% names(dlls))
        tdll <- dlls[["tools"]]
        stopifnot(identical(tdll[["name"]], "tools"))
        stopifnot(identical(tdll[["dynamicLookup"]], FALSE))
        stopifnot(identical(tdll[["forceSymbols"]], TRUE))

        regs <- getDLLRegisteredRoutines(tdll)
        stopifnot(length(regs$.C) == 1L)
        stopifnot(identical(names(regs$.C), "Renctest"))
        stopifnot(length(regs$.Call) == 19L)
        stopifnot(length(regs$.Fortran) == 0L)
        stopifnot(length(regs$.External) == 2L)
        stopifnot(identical(sort(names(regs$.External)), c("parseLatex", "parseRd")))

        # forceSymbols = TRUE rejects string PACKAGE lookup, DLLInfo lookup succeeds
        err_sym <- tryCatch(getNativeSymbolInfo("Rmd5", PACKAGE = "tools"), error = conditionMessage)
        stopifnot(grepl("no such symbol Rmd5", err_sym))
        sym <- getNativeSymbolInfo("Rmd5", PACKAGE = tdll)
        stopifnot(identical(sym$name, "Rmd5"))
        stopifnot(identical(sym$numParameters, 1L))

        # .C entry Renctest
        out <- capture.output(invisible(.C(tools:::C_Renctest, "hello")))
        stopifnot(identical(out, "'hello', nbytes = 5"))
        cat("OK\n")
    "##;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");
}

#[test]
fn tools_md5_and_sha256() {
    let expr = r##"
        library(tools)
        # Raw bytes (RFC 1321 / FIPS 180-4 test vectors)
        stopifnot(identical(md5sum(bytes = raw(0)), "d41d8cd98f00b204e9800998ecf8427e"))
        stopifnot(identical(md5sum(bytes = charToRaw("abc")), "900150983cd24fb0d6963f7d28e17f72"))
        stopifnot(identical(
            md5sum(bytes = charToRaw("The quick brown fox jumps over the lazy dog")),
            "9e107d9d372bb6826bd81d3542a419d6"
        ))
        stopifnot(identical(
            sha256sum(bytes = raw(0)),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        ))
        stopifnot(identical(
            sha256sum(bytes = charToRaw("abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        ))
        # SHA-256 block-padding & multi-chunk boundaries (55, 56, 63, 64, 5000 bytes)
        stopifnot(identical(
            sha256sum(bytes = charToRaw(strrep("a", 55L))),
            "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"
        ))
        stopifnot(identical(
            sha256sum(bytes = charToRaw(strrep("a", 56L))),
            "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"
        ))
        stopifnot(identical(
            sha256sum(bytes = charToRaw(strrep("a", 63L))),
            "7d3e74a05d7db15bce4ad9ec0658ea98e3f06eeecf16b4c6fff2da457ddc2f34"
        ))
        stopifnot(identical(
            sha256sum(bytes = charToRaw(strrep("a", 64L))),
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
        ))
        stopifnot(identical(
            sha256sum(bytes = charToRaw(strrep("a", 5000L))),
            "c526c6222044dab5674de9c4ac7f4566ebb5e4d8bf9d8ea34c9cc8a7cc3c869c"
        ))

        # Files + missing file -> NA
        f1 <- tempfile()
        f2 <- tempfile()
        writeBin(charToRaw("abc"), f1)
        m <- md5sum(c(f1, f2))
        stopifnot(identical(unname(m), c("900150983cd24fb0d6963f7d28e17f72", NA_character_)))
        s <- sha256sum(c(f1, f2))
        stopifnot(identical(unname(s), c("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", NA_character_)))
        unlink(f1)
        cat("OK\n")
    "##;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");
}

#[test]
fn tools_text_and_misc_helpers() {
    let expr = r##"
        library(tools)
        # delimMatch
        dm <- delimMatch(c("a{b{c}d}e", "a\\{b}c", "a% {comment}\n{x}", "no match", "a\"b\"c"))
        stopifnot(identical(as.integer(dm), c(2L, -1L, 14L, -1L, -1L)))
        stopifnot(identical(attr(dm, "match.length"), c(7L, -1L, 3L, -1L, -1L)))
        dm_eq <- delimMatch("a\"bc\"d", c("\"", "\""))
        stopifnot(identical(as.integer(dm_eq), 2L), identical(attr(dm_eq, "match.length"), 4L))

        # showNonASCII / check_nonASCII / check_nonASCII2 / nonASCII
        stopifnot(identical(.Call(tools:::C_check_nonASCII, c("abc", "# caf\u00e9", "\"caf\u00e9\""), TRUE), FALSE))
        stopifnot(identical(.Call(tools:::C_check_nonASCII, c("abc", "\"caf\u00e9\""), FALSE), TRUE))
        stopifnot(identical(.Call(tools:::C_check_nonASCII2, c("abc", "caf\u00e9", "xyz", "\u00e9")), c(2L, 4L)))
        stopifnot(is.null(.Call(tools:::C_check_nonASCII2, c("abc", "xyz"))))
        stopifnot(identical(.Call(tools:::C_nonASCII, c("\u00e9", "a\u00e9", "abc", NA_character_)), c(TRUE, TRUE, FALSE, FALSE)))
        out_na <- capture.output(showNonASCII(c("ok", "caf\u00e9")), type = "message")
        stopifnot(length(out_na) == 1L, grepl("2: caf", out_na))

        # doTabExpand
        stopifnot(identical(.Call(tools:::C_doTabExpand, c("a\tb", "ab\tc"), c(0L, 0L)), c("a       b", "ab      c")))
        stopifnot(identical(.Call(tools:::C_doTabExpand, character(0), 1.0), character(0)))
        e_tab1 <- tryCatch(.Call(tools:::C_doTabExpand, c(1, 2), c(0L, 1L)), error = conditionMessage)
        stopifnot(identical(e_tab1, "STRING_ELT() can only be applied to a 'character vector', not a 'double'"))
        e_tab2 <- tryCatch(.Call(tools:::C_doTabExpand, "a", 1.0), error = conditionMessage)
        stopifnot(identical(e_tab2, "INTEGER() can only be applied to a 'integer', not a 'double'"))

        # splitString
        stopifnot(identical(.Call(tools:::C_splitString, "a,b;c", ",;"), c("a", ",", "b", ";", "c")))
        stopifnot(identical(.Call(tools:::C_splitString, NA_character_, ","), NA_character_))

        # remove_dot_segments_wrapper
        stopifnot(identical(
            .Call(tools:::C_remove_dot_segments_wrapper, c("/a/b/c/./../../g", "mid/content=5/../6", NA_character_)),
            c("/a/g", "mid/6", NA_character_)
        ))

        # getfmts
        stopifnot(identical(.Call(tools:::C_getfmts, "x=%d y=%.2f %% z=%s"), c("%d", "%.2f", "%s")))
        stopifnot(identical(.Call(tools:::C_getfmts, "%2$s %1$d"), c("%d", "%s")))
        stopifnot(identical(.Call(tools:::C_getfmts, "%*d"), c("*", "%*d")))

        # package_dependencies_scan
        deps <- .Call(tools:::C_package_dependencies_scan, c("R (>= 4.0.0), stats, utils (>= 1.0)", NA_character_, "Matrix, R"))
        stopifnot(identical(deps, c("stats", "utils", "Matrix")))

        # signals
        stopifnot(is.integer(.Call(tools:::C_ps_sigs, 15L)), !is.na(.Call(tools:::C_ps_sigs, 15L)))
        stopifnot(is.na(.Call(tools:::C_ps_sigs, 999L)))
        stopifnot(identical(.Call(tools:::C_ps_kill, Sys.getpid(), 0L), TRUE))
        stopifnot(identical(.Call(tools:::C_ps_kill, -1L, 0L), FALSE))
        prio <- .Call(tools:::C_ps_priority, Sys.getpid(), NA_integer_)
        stopifnot(is.integer(prio), length(prio) == 1L, !is.na(prio))

        # codeFilesAppend & dirchmod
        d <- tempfile("toolsdir")
        dir.create(d)
        fa <- file.path(d, "out.R")
        fb <- file.path(d, "a.R")
        fc <- file.path(d, "b.R")
        writeLines("x <- 1", fb)
        writeChar("y <- 2", fc, eos = NULL)
        ok <- .Call(tools:::C_codeFilesAppend, fa, c(fb, fc))
        stopifnot(identical(ok, c(TRUE, TRUE)))
        lines <- readLines(fa)
        stopifnot(length(lines) == 4L, grepl("^#line 1", lines[1]), lines[2] == "x <- 1", lines[4] == "y <- 2")
        stopifnot(is.null(.Call(tools:::C_dirchmod, d, FALSE)))
        unlink(d, recursive = TRUE)

        # startHTTPD / stopHTTPD validation
        e1 <- tryCatch(.Call(tools:::C_startHTTPD, 123L, 8080L), error = conditionMessage)
        stopifnot(grepl("invalid bind address specification", e1))
        e2 <- tryCatch(.Call(tools:::C_startHTTPD, NULL, 99999L), error = conditionMessage)
        stopifnot(grepl("Invalid port number", e2))

        cat("OK\n")
    "##;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");
}

#[test]
fn tools_parse_rd_deparse_rd_and_parse_latex() {
    let expr = r##"
        library(tools)
        # Complex synthetic Rd including macros, Sexpr, ifdef, eqn, link, raw strings
        rd_text <- paste(
            "\\name{foo}",
            "\\alias{foo}",
            "\\title{A \\emph{Test} Function}",
            "\\newcommand{\\myop}{#1 + #2}",
            "\\description{Compute \\eqn{x^2}{x*x} and \\myop{a}{b}. See \\link[base]{sum}.}",
            "\\arguments{",
            "  \\item{x}{a numeric vector.}",
            "}",
            "\\details{",
            "  \\itemize{\\item first \\item second}",
            "  \\href{https://example.org}{Example}",
            "  \\ifelse{html}{<b>hi</b>}{hi}",
            "  \\Sexpr[stage=build]{1 + 1}",
            "#ifdef unix",
            "  Unix only.",
            "#endif",
            "}",
            "\\examples{",
            "  x <- r\"(hello {world})\"",
            "  # comment with {brace}",
            "  foo(1:3) % Rd comment",
            "}",
            sep = "\n"
        )
        f <- tempfile(fileext = ".Rd")
        writeLines(rd_text, f)
        rd <- parse_Rd(f, macros = FALSE)
        stopifnot(inherits(rd, "Rd"))
        tags <- vapply(rd, function(x) attr(x, "Rd_tag"), "")
        stopifnot("\\name" %in% tags, "\\title" %in% tags, "\\description" %in% tags, "\\examples" %in% tags)
        stopifnot(!is.null(attr(rd, "srcref")))
        # Round-trip via as.character (calls C_deparseRd)
        dep <- paste(as.character(rd), collapse = "")
        stopifnot(grepl("\\\\name\\{foo\\}", dep), grepl("\\\\examples\\{", dep))
        # Direct C_deparseRd test
        dr <- .Call(tools:::C_deparseRd, "a{b}%c\\d", c(0L, 0L, 2L, 0L, 0L))
        stopifnot(identical(dr[[1]], "a\\{b\\}\\%c\\\\d"))
        unlink(f)

        # parseLatex
        lx <- parseLatex("Hello \\emph{world} $x+1$ $$y=2$$ \\begin{itemize}\\item a\\end{itemize} \\verb|a+b| % cmt\n")
        stopifnot(inherits(lx, "LaTeX"))
        ltags <- vapply(lx, function(x) attr(x, "latex_tag"), "")
        stopifnot("TEXT" %in% ltags, "MACRO" %in% ltags, "MATH" %in% ltags, "DISPLAYMATH" %in% ltags, "ENVIRONMENT" %in% ltags, "VERB" %in% ltags, "COMMENT" %in% ltags)
        # Empty LaTeX
        lx_empty <- parseLatex("")
        stopifnot(inherits(lx_empty, "LaTeX"), length(lx_empty) == 1L, identical(attr(lx_empty[[1]], "latex_tag"), "TEXT"))
        # Mismatched env error
        err_msg <- tryCatch(parseLatex("\\begin{foo}hi\\end{bar}"), error = conditionMessage)
        stopifnot(grepl("ended by", err_msg))
        # Verbatim environment (including overlapping prefix and unterminated EOF error)
        lx_verb <- parseLatex("\\begin{verbatim}x \\en y\\end{verbatim}")
        stopifnot(inherits(lx_verb, "LaTeX"), identical(attr(lx_verb[[1]], "latex_tag"), "ENVIRONMENT"))
        err_eof <- tryCatch(parseLatex("\\begin{verbatim}unterminated"), error = conditionMessage)
        stopifnot(grepl("still open", err_eof))
        # Deeply nested braces fail with an R parse error rather than overflowing the stack
        err_depth <- tryCatch(parseLatex(strrep("{", 1200L)), error = conditionMessage)
        stopifnot(grepl("nesting exceeds", err_depth))

        cat("OK\n")
    "##;
    let (out, err, status) = run_rt(expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");
}

#[test]
fn tools_parse_real_base_rd_files() {
    let rsrc = PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".cache/robigo-research/rsrc/R-4.6.2/src/library/base/man");
    if !rsrc.is_dir() {
        return;
    }
    let expr = format!(
        r##"
        library(tools)
        man_dir <- "{}"
        files <- c("sum.Rd", "paste.Rd", "Extract.Rd", "Syntax.Rd", "Quotes.Rd", "regex.Rd")
        for (fn in files) {{
            p <- file.path(man_dir, fn)
            rd <- parse_Rd(p)
            stopifnot(inherits(rd, "Rd"), length(rd) > 0L)
            txt <- paste(as.character(rd), collapse = "")
            stopifnot(nzchar(txt))
        }}
        cat("OK\n")
        "##,
        rsrc.display()
    );
    let (out, err, status) = run_rt(&expr);
    assert_eq!(status, Some(0), "stderr:\n{err}\nstdout:\n{out}");
    assert!(out.ends_with("OK\n"), "stderr:\n{err}\nstdout:\n{out}");
}

fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &dst_path)?;
        } else if ty.is_symlink() {
            let target = std::fs::read_link(entry.path())?;
            std::os::unix::fs::symlink(target, dst_path)?;
        } else {
            std::fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}

#[test]
fn tools_loads_when_tools_so_is_absent_on_disk() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_robigo-rt"));
    let checkout = db_tree::ensure_db_tree(&bin);
    let orig_rhome = checkout.join(".robigo/rt-home-db");

    let tmp_root = db_tree::home_in(&std::env::temp_dir(), "robigo-tools-no-so");
    let fake_checkout = tmp_root.join("checkout");
    let fake_rhome = fake_checkout.join(".robigo/rt-home-db");
    copy_dir_all(&orig_rhome, &fake_rhome).expect("copy rhome tree");

    let tools_so = fake_rhome.join("library/tools/libs/tools.so");
    if tools_so.exists() {
        std::fs::remove_file(&tools_so).expect("remove tools.so");
    }
    assert!(!tools_so.exists(), "tools.so must be absent on disk for this test");

    let expr = format!(
        r##"
        expected_home <- normalizePath("{}", "/", TRUE)
        actual_home <- normalizePath(R.home(), "/", TRUE)
        stopifnot(identical(actual_home, expected_home))

        # Unrelated or traversal paths with /tools.so suffix must NOT be claimed
        for (bogus in c(
            "/does-not-exist/library/tools/libs/tools.so",
            file.path(expected_home, "library/tools/libs/../tools.so")
        )) {{
            stopifnot(identical(file.exists(bogus), FALSE))
            err_bogus <- tryCatch(dyn.load(bogus), error = conditionMessage)
            stopifnot(grepl("unable to load shared object", err_bogus))
        }}

        library(tools)
        tdll <- getLoadedDLLs()[["tools"]]
        stopifnot(!is.null(tdll), startsWith(tdll[["path"]], expected_home))
        stopifnot(identical(md5sum(bytes = charToRaw("abc")), "900150983cd24fb0d6963f7d28e17f72"))
        stopifnot(identical(sha256sum(bytes = charToRaw("abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"))
        lx <- parseLatex("a + $b$")
        stopifnot(inherits(lx, "LaTeX"))
        cat("OK\n")
        "##,
        fake_rhome.display()
    );

    let mut cmd = db_tree::command_in(&bin, &fake_checkout);
    db_tree::without_modes(&mut cmd);
    let out = cmd
        .args(["--vanilla", "--no-echo", "-e", &expr])
        .current_dir(&tmp_root)
        .env("HOME", &tmp_root)
        .env("TMPDIR", &tmp_root)
        .env("ROBIGO_RT_BOOT", "rdb")
        .env("LC_ALL", "C.UTF-8")
        .env_remove("R_DEFAULT_PACKAGES")
        .env_remove("R_HOME")
        .output()
        .expect("spawn robigo-rt");

    let _ = std::fs::remove_dir_all(&tmp_root);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert!(stdout.ends_with("OK\n"), "stderr:\n{stderr}\nstdout:\n{stdout}");
}
