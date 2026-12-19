//! The JIT routing's check of a lazy-load fetch (`purity::fetch_runs_code`,
//! serialize/read.rs's `record_runs_code`) on hand-made records: it reads
//! the record's grammar without building anything, and must say "runs
//! code" (the compile goes to cmp.R, which forces the fetch under its own
//! frames) for every record whose real read would run R code, warn or
//! signal an error, and "code-free" for a record whose read does none of
//! these. Each record is in GNU R's ASCII format (`serialize(ascii =
//! TRUE)`), version 3 written by R 4.6.2 unless it says otherwise.
#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]

mod common;
use common::*;
use robigo_rt::Profile;
use robigo_rtcore::types::PROMSXP;

/// A version 3 header, the session's encoding (`UTF-8`).
const H3: &str = "A\n3\n263682\n197888\n5\nUTF-8\n";
/// A character vector `"abc"`.
const ABC: &str = "16\n1\n262153\n3\nabc\n";
/// A namespace reference to a namespace no session registers: its read
/// calls `..getNamespace`, which runs `loadNamespace`.
const UNREGISTERED: &str = "249\n0\n2\n262153\n14\nrobigoNoSuchNs\n262153\n3\n1.0\n";

/// Whether the routing's check says that forcing a lazy-load binding of
/// the record `record` runs code. A record it calls code-free is then
/// forced, and the read must signal no condition: the scan's answer
/// checked against the reader's.
fn runs_code(ses: &mut Session, record: &str) -> bool {
    let lit = record.replace('\\', "\\\\").replace('\n', "\\n");
    let src = format!(
        "local({{ rec <- charToRaw(\"{lit}\"); db <- tempfile()
writeBin(rec, paste0(db, \".rdb\"))
saveRDS(list(variables = list(callee = c(0L, length(rec))), references = list(), compressed = FALSE),
        paste0(db, \".rdx\"))
.scan_env <<- new.env(); lazyLoad(db, envir = .scan_env) }})"
    );
    run_in(ses.cx(), &src).unwrap_or_else(|m| panic!("R error: {m}"));
    let cx = ses.cx();
    let code = cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let name = cx.install_rooted(s, ".scan_env".as_bytes()).unwrap();
        let o = s.out(cx);
        let e = o.root();
        cx.find_var_in_frame3(g, name, true, o).unwrap();
        let callee = cx.install_rooted(s, "callee".as_bytes()).unwrap();
        let o = s.out(cx);
        let p = o.root();
        cx.find_var_in_frame3(e, callee, true, o).unwrap();
        assert_eq!(p.bind(cx).sexptype(), PROMSXP, "lazyLoad binds a promise");
        robigo_rt::purity::fetch_runs_code(cx, p).unwrap()
    });
    if !code {
        let force = "local({ r <- tryCatch(withCallingHandlers({ .scan_env$callee; \"ok\" },
    warning = function(w) stop(\"warning: \", conditionMessage(w)),
    message = function(m) stop(\"message: \", conditionMessage(m))),
  error = function(e) conditionMessage(e))
if (!identical(r, \"ok\")) stop(r) })";
        run_in(ses.cx(), force).unwrap_or_else(|m| panic!("a record the scan calls code-free: its read signalled {m}"));
    }
    code
}

#[test]
fn the_fetch_check_follows_the_readers_grammar() {
    booted(|| {
        let mut ses = Session::new(Profile::Eval);
        let ses = &mut ses;
        // code-free: plain records, version 2 and 3, and a "\nA" header
        assert!(!runs_code(ses, &format!("{H3}{ABC}")), "a character vector");
        assert!(!runs_code(ses, &format!("A\n2\n263682\n131840\n{ABC}")), "version 2");
        assert!(!runs_code(ses, &format!("\n{H3}{ABC}")), "an ASCII header after a newline");
        assert!(!runs_code(ses, &format!("{H3}1\n262153\n3\nabc\n")), "an ASCII symbol");
        assert!(!runs_code(ses, &format!("{H3}19\n1\n7\n2\nif\n")), "a primitive robigo-rt has");
        assert!(!runs_code(ses, &format!("{H3}249\n0\n2\n262153\n4\nbase\n262153\n3\n1.0\n")), "base's namespace");
        assert!(runs_code(ses, &format!("{H3}{UNREGISTERED}")), "a namespace not registered");

        // a version 3 record in another encoding: the read translates its
        // unmarked strings, warning of or erroring for what does not
        // translate. An ASCII-marked string (262153) is not translated; an
        // unmarked ASCII one (9) translates as it is from an encoding the
        // read knows; one not ASCII may not; from an encoding it does not
        // know, none does.
        let enc = |name: &str| format!("A\n3\n263682\n197888\n{}\n{name}\n", name.len());
        assert!(!runs_code(ses, &format!("{}{ABC}", enc("latin1"))), "latin1, an ASCII-marked string");
        assert!(!runs_code(ses, &format!("{}16\n1\n9\n3\nabc\n", enc("latin1"))), "latin1, an unmarked ASCII string");
        assert!(runs_code(ses, &format!("{}16\n1\n9\n2\na\\351\n", enc("latin1"))), "latin1, a string not ASCII");
        assert!(
            !runs_code(ses, &format!("{}16\n1\n32777\n2\na\\351\n", enc("latin1"))),
            "latin1, a string marked UTF-8"
        );
        assert!(runs_code(ses, &format!("{}16\n1\n9\n3\nabc\n", enc("KOI8-R"))), "an encoding the read does not know");
        assert!(!runs_code(ses, &format!("{}{ABC}", enc("KOI8-R"))), "an encoding it does not know, ASCII-marked");
        // (a symbol's name and a namespace's, read through the same check)
        assert!(runs_code(ses, &format!("{}1\n9\n3\nabc\n", enc("KOI8-R"))), "an unknown encoding, a symbol's name");
        assert!(
            runs_code(ses, &format!("{}249\n0\n2\n9\n4\nbase\n262153\n3\n1.0\n", enc("KOI8-R"))),
            "an unknown encoding, a namespace's name"
        );
        assert!(!runs_code(ses, &format!("{}1\n9\n3\nabc\n", enc("latin1"))), "latin1, a symbol's ASCII name");
        // the session's own encoding, and version 2: nothing to translate
        assert!(!runs_code(ses, &format!("{H3}16\n1\n9\n2\n\\303\\251\n")), "UTF-8, an unmarked string not ASCII");
        assert!(
            !runs_code(ses, "A\n2\n263682\n131840\n16\n1\n9\n2\n\\303\\251\n"),
            "version 2, an unmarked string not ASCII"
        );

        // a CHARSXP with attributes (HAS_ATTR_BIT, 512) has its attribute
        // item read after it: an unregistered namespace after it is seen
        assert!(
            runs_code(ses, &format!("{H3}19\n2\n1\n262665\n3\nabc\n254\n{UNREGISTERED}")),
            "a symbol's name with attributes"
        );
        assert!(
            runs_code(ses, &format!("{H3}19\n2\n249\n0\n2\n262665\n4\nbase\n254\n262153\n3\n1.0\n{UNREGISTERED}")),
            "a namespace's name with attributes"
        );
        // (alone, base's namespace with an attributed name is registered:
        // the attribute item read is what finds it)
        assert!(
            !runs_code(ses, &format!("{H3}249\n0\n2\n262665\n4\nbase\n254\n262153\n3\n1.0\n")),
            "base's namespace, its name with attributes"
        );
        assert!(
            runs_code(ses, &format!("{H3}19\n2\n16\n1\n262665\n3\nabc\n254\n{UNREGISTERED}")),
            "a string with attributes"
        );
        // a length the reader refuses ("invalid length")
        assert!(runs_code(ses, &format!("{H3}1\n262153\n-2\n")), "a symbol's name of length -2");
        assert!(runs_code(ses, &format!("{H3}16\n1\n262153\n-2\n")), "a string of length -2");

        // symbols installTrChar errors for (no string, longer than
        // MAXIDSIZE), and names it may translate (NA, not ASCII): the scan
        // says "runs code" for these, a conservative answer
        assert!(runs_code(ses, &format!("{H3}1\n262153\n2\n\\303\\251\n")), "a name not ASCII");
        assert!(runs_code(ses, &format!("{H3}1\n9\n-1\n")), "an NA name");
        assert!(runs_code(ses, &format!("{H3}1\n13\n1\n5\n")), "a name that is no string");
        let long = "a".repeat(10001);
        assert!(runs_code(ses, &format!("{H3}1\n262153\n10001\n{long}\n")), "a name over MAXIDSIZE");
        let longest = "a".repeat(10000);
        assert!(!runs_code(ses, &format!("{H3}1\n262153\n10000\n{longest}\n")), "a name of MAXIDSIZE");

        // a primitive robigo-rt has not ("not implemented yet")
        assert!(runs_code(ses, &format!("{H3}19\n1\n7\n13\nrobigoNoSuchP\n")), "an unknown primitive");

        // an ALTREP class info's reference index NA (i32::MIN): out of
        // range, as get_read_ref has it, not an overflow
        assert!(runs_code(ses, &format!("{H3}238\n2\n255\nNA\n")), "a reference index of NA");

        // a long length's upper part over 65536 ("invalid upper part of
        // serialized vector length")
        assert!(runs_code(ses, &format!("{H3}16\n-1\n65537\n0\n")), "a long length over the limit");
    });
}

/// GNU R 4.6.2's `serialize(compiler::compile(quote(5L)), NULL, ascii =
/// TRUE)`, after the header: one shared cell (none used), the code
/// `LDCONST 0; RETURN`, two constants.
const BC_5L: &str = "21\n1\n13\n4\n12\n16\n0\n1\n2\n13\n13\n1\n5\n13\n781\n4\nNA\n0\n0\n0\n1026\n1\n262153\n5\nclass\n16\n1\n262153\n16\nexpressionsIndex\n254\n";
/// The same of `quote(f(x, x))`: a BCREPDEF, a BCREPREF, and references
/// to symbols read before (`511`, `767`).
const BC_FXX: &str = "21\n2\n13\n10\n12\n23\n1\n29\n2\n29\n2\n38\n0\n1\n4\n244\n0\n6\n254\n0\n1\n262153\n1\nf\n2\n254\n0\n1\n262153\n1\nx\n2\n254\n0\n767\n0\n254\n1\n511\n21\n13\n4\n12\n20\n0\n1\n3\n1\n767\n243\n0\n13\n781\n4\nNA\n1\n1\n1\n1026\n1\n262153\n5\nclass\n16\n1\n262153\n16\nexpressionsIndex\n254\n13\n781\n10\nNA\n0\n0\n0\n0\n0\n0\n0\n0\n0\n1026\n1023\n16\n1\n262153\n16\nexpressionsIndex\n254\n";
/// `1:n` as GNU R writes it: a compact_intseq, its state `c(n, 1, inc)`.
fn compact(n: u64, inc: i32) -> String {
    format!(
        "238\n2\n1\n262153\n14\ncompact_intseq\n2\n1\n262153\n4\nbase\n2\n13\n1\n13\n254\n14\n3\n{n}\n1\n{inc}\n254\n"
    )
}

/// What the reader refuses past the strings and symbols: byte code
/// R_bcEncode does not encode or whose shared cells are out of range,
/// references out of range, environments, string vectors' elements,
/// compact sequences, and nesting deeper than the C stack has room for.
#[test]
fn the_fetch_check_refuses_what_the_reader_refuses() {
    booted(|| {
        let mut ses = Session::new(Profile::Eval);
        let ses = &mut ses;
        // byte code GNU R writes
        assert!(!runs_code(ses, &format!("{H3}{BC_5L}")), "byte code");
        assert!(!runs_code(ses, &format!("{H3}{BC_FXX}")), "byte code with shared cells");
        // an opcode R_bcEncode does not know ("unknown instruction code")
        let bad = BC_5L.replacen("12\n16\n0\n1\n", "12\n9999\n0\n1\n", 1);
        assert!(runs_code(ses, &format!("{H3}{bad}")), "an unknown opcode");
        // byte code bcEval does not run (another version, a mismatch
        // code, empty code) reads as its first constant, which the fetch
        // evaluates if it is a promise: "runs code", at any depth
        let old = BC_5L.replacen("12\n16\n0\n1\n", "8\n9999\n0\n1\n", 1);
        assert!(runs_code(ses, &format!("{H3}{old}")), "a code of another version");
        assert!(runs_code(ses, &format!("{H3}19\n1\n{old}")), "a code of another version, nested");
        const PROMISE: &str = "1\n5\n5\n252\n6\n1\n262153\n4\nstop\n2\n16\n1\n262153\n1\nx\n254\n";
        assert!(runs_code(ses, &format!("{H3}21\n1\n13\n2\n8\n1\n{PROMISE}")), "a promise in old byte code");
        assert!(runs_code(ses, &format!("{H3}21\n1\n13\n2\n12\n0\n{PROMISE}")), "a promise in a mismatch code");
        assert!(runs_code(ses, &format!("{H3}21\n1\n13\n0\n{PROMISE}")), "a promise in empty code");
        assert!(runs_code(ses, &format!("{H3}21\n1\n254\n{PROMISE}")), "a promise in NULL code");
        // byte code that is a constant of byte code is not read as its
        // expression: old code there is code-free
        let old_const = "21\n1\n13\n4\n12\n16\n0\n1\n1\n21\n13\n2\n8\n1\n0\n";
        assert!(!runs_code(ses, &format!("{H3}{old_const}")), "old byte code as a constant");
        // counts: shared cells, constants
        assert!(runs_code(ses, &format!("{H3}21\n-1\n13\n4\n12\n16\n0\n1\n0\n")), "a negative count of shared cells");
        assert!(runs_code(ses, &format!("{H3}21\n1000000\n13\n4\n12\n16\n0\n1\n0\n")), "shared cells no record holds");
        assert!(runs_code(ses, &format!("{H3}21\n1\n13\n4\n12\n16\n0\n1\n-1\n")), "a negative count of constants");
        // a shared cell's index: in range (an unset one is R_NilValue) or not
        assert!(!runs_code(ses, &format!("{H3}21\n1\n13\n4\n12\n16\n0\n1\n1\n243\n0\n")), "a BCREPREF in range");
        assert!(runs_code(ses, &format!("{H3}21\n1\n13\n4\n12\n16\n0\n1\n1\n243\n1\n")), "a BCREPREF out of range");
        assert!(
            runs_code(ses, &format!("{H3}21\n1\n13\n4\n12\n16\n0\n1\n1\n244\n1\n6\n254\n254\n254\n")),
            "a BCREPDEF out of range"
        );
        assert!(
            runs_code(ses, &format!("{H3}21\n1\n13\n4\n12\n16\n0\n1\n1\n244\n0\n13\n1\n5\n")),
            "a BCREPDEF of an integer vector"
        );
        // a code vector not of integers (the reader takes a logical one,
        // which GNU R never writes): "runs code", conservatively
        let lgl = BC_5L.replacen("21\n1\n13\n4\n", "21\n1\n10\n4\n", 1);
        assert!(runs_code(ses, &format!("{H3}{lgl}")), "a logical code vector");
        // an unknown opcode in byte code that is a constant of byte code
        let inner = BC_5L.replacen("12\n16\n0\n1\n", "12\n9999\n0\n1\n", 1);
        let inner = inner.strip_prefix("21\n1\n").unwrap();
        let outer = format!("21\n1\n13\n4\n12\n16\n0\n1\n1\n21\n{inner}");
        assert!(runs_code(ses, &format!("{H3}{outer}")), "an unknown opcode, nested");
        let inner_ok = BC_5L.strip_prefix("21\n1\n").unwrap();
        let outer_ok = format!("21\n1\n13\n4\n12\n16\n0\n1\n1\n21\n{inner_ok}");
        assert!(!runs_code(ses, &format!("{H3}{outer_ok}")), "byte code, nested");

        // references: none read before, an index past the table
        assert!(runs_code(ses, &format!("{H3}255\n1\n")), "a reference to nothing");
        assert!(runs_code(ses, &format!("{H3}19\n2\n1\n262153\n1\na\n767\n")), "a reference past the table");
        assert!(!runs_code(ses, &format!("{H3}19\n2\n1\n262153\n1\na\n511\n")), "a reference in the table");

        // an environment (which makeLazyLoadDB writes as a persistent name)
        assert!(runs_code(ses, &format!("{H3}4\n0\n254\n254\n254\n254\n")), "an environment");

        // a string vector's element that is no CHARSXP; a NUL in a string
        assert!(runs_code(ses, &format!("{H3}16\n1\n1\n262153\n1\na\n")), "a symbol in a string vector");
        assert!(runs_code(ses, &format!("{H3}16\n1\n262153\n3\na\\000b\n")), "a string with a NUL");
        assert!(runs_code(ses, &format!("{H3}1\n262153\n3\na\\000b\n")), "a symbol's name with a NUL");
        assert!(runs_code(ses, &format!("{H3}9\n3\na\\000b\n")), "a CHARSXP with a NUL");

        // compact sequences: an increment other than 1 or -1; one inside
        // a list is materialized
        assert!(!runs_code(ses, &format!("{H3}{}", compact(10, 1))), "1:10");
        assert!(!runs_code(ses, &format!("{H3}{}", compact(10, -1))), "a decreasing sequence");
        assert!(runs_code(ses, &format!("{H3}{}", compact(10, 2))), "an increment of 2");
        assert!(!runs_code(ses, &format!("{H3}19\n1\n{}", compact(10, 1))), "list(1:10)");
        let big = 1u64 << 25;
        assert!(!runs_code(ses, &format!("{H3}{}", compact(big, 1))), "a long sequence, compact");
        assert!(runs_code(ses, &format!("{H3}19\n1\n{}", compact(big, 1))), "a long sequence, materialized");
        // the tail of a pairlist that is the record is read one level down
        assert!(!runs_code(ses, &format!("{H3}2\n254\n{}", compact(10, 1))), "a sequence as a pairlist's tail");
        assert!(runs_code(ses, &format!("{H3}2\n254\n{}", compact(big, 1))), "a long sequence as a pairlist's tail");
        let nan = compact(10, 1).replacen("14\n3\n10\n", "14\n3\nNaN\n", 1);
        assert!(runs_code(ses, &format!("{H3}19\n1\n{nan}")), "a nested sequence of length NaN");
        // the record's materialized sequences together
        let part = compact(1 << 23, 1);
        assert!(runs_code(ses, &format!("{H3}19\n3\n{part}{part}{part}")), "sequences together over the limit");

        // nesting: calls nested 50 deep, and 20000 deep, which the read's
        // frames would need more C stack for than a thread has
        let nest = |d: usize| format!("{H3}{}254\n{}", "6\n".repeat(d), "254\n".repeat(d));
        assert!(!runs_code(ses, &nest(50)), "50 levels");
        assert!(runs_code(ses, &nest(20000)), "20000 levels");
        // a symbol whose name is a symbol, 100000 deep: refused at the
        // first, a name that is no CHARSXP
        assert!(runs_code(ses, &format!("{H3}{}254\n", "1\n".repeat(100000))), "symbols named by symbols");
    });
}
