#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
use robigo_syntax::parse_data::record_parse_data;

fn unhex(s: &str) -> String {
    String::from_utf8((0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()).unwrap()
}

#[test]
fn raw_records_match_gnu_r_4_5_0() {
    let oracle = include_str!("../../../tests/parse/data.tsv");
    let mut source = String::new();
    let mut expected = String::new();
    let check = |source: &str, expected: &str| {
        if source.is_empty() {
            return;
        }
        let records = record_parse_data(source).unwrap_or_else(|e| panic!("{source:?}: {e}"));
        assert_eq!(
            records,
            record_parse_data(source.trim_end_matches('\n')).unwrap(),
            "virtual final newline for {source:?}"
        );
        let mut got = String::new();
        for r in records {
            use std::fmt::Write;
            let text: String = r.text.iter().map(|b| format!("{b:02x}")).collect();
            writeln!(
                got,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t",
                r.line1,
                r.col1,
                r.line2,
                r.col2,
                i32::from(r.terminal()),
                r.token,
                r.id,
                r.parent,
                r.token_name(),
                text
            )
            .unwrap();
        }
        assert_eq!(got, expected, "source {source:?}");
    };
    for line in oracle.lines() {
        if let Some(hex) = line.strip_prefix("S\t") {
            check(&source, &expected);
            source = unhex(hex.trim());
            expected.clear();
        } else {
            expected.push_str(line);
            expected.push('\n');
        }
    }
    check(&source, &expected);
}

#[test]
fn comment_parents_across_lookahead_and_saved_tokens() {
    // GNU R 4.6.2: yylex reads the next statement's g while deciding
    // whether the if continues. Its replay must get a new ID and row.
    let src = "{\nif (TRUE)\nf( # inner\n1) # following\n# before g\ng(x=1)\n}\n# end";
    let rows = record_parse_data(src).unwrap();
    let comments: Vec<_> = rows.iter().filter(|r| r.token_name() == "COMMENT").map(|r| (r.id, r.parent)).collect();
    assert_eq!(comments, [(14, 22), (23, 49), (25, 49), (53, 0)]);
    let calls: Vec<_> = rows.iter().filter(|r| r.token_name() == "SYMBOL_FUNCTION_CALL").map(|r| &r.text[..]).collect();
    assert_eq!(calls, [b"f", b"g"]);
}

#[test]
fn empty_reductions_and_trailing_tabs() {
    let rows = record_parse_data("\t{;\tf(,a=,b=1,,);\t}\t# hi\t").unwrap();
    let coords = |name| {
        let r = rows.iter().find(|r| r.token_name() == name).unwrap();
        (r.line1, r.col1, r.line2, r.col2)
    };
    assert_eq!(coords("exprlist"), (1, 9, 1, 29));
    assert_eq!(coords("COMMENT"), (1, 41, 1, 48));
}

#[test]
fn utf8_and_byte_columns_follow_the_parse_encoding() {
    use robigo_syntax::parse_data::record_parse_data_bytes;
    for (known, width, start, end) in [(true, 3, 5, 8), (false, 4, 6, 16)] {
        for locale in [true, false] {
            let rows = record_parse_data_bytes("\"é\" # é\t".as_bytes(), known, locale).unwrap();
            let expr = rows.iter().find(|r| r.token_name() == "expr").unwrap();
            assert_eq!((expr.col1, expr.col2), (1, width));
            let comment = rows.iter().find(|r| r.token_name() == "COMMENT").unwrap();
            assert_eq!((comment.col1, comment.col2, comment.parent), (start, end, -(expr.id as i32)));
        }
    }
}

#[test]
fn long_argument_lists_resolve_unrecorded_parents_and_token_kinds() {
    let args = (0..2000).map(|i| format!("a{i}=1")).collect::<Vec<_>>().join(",");
    for (src, kind) in [(format!("pkg::f({args})"), "SYMBOL_SUB"), (format!("function({args}) 1"), "SYMBOL_FORMALS")] {
        let rows = record_parse_data(&src).unwrap();
        let root = rows.iter().find(|r| r.parent == 0).unwrap();
        assert_eq!((root.col1, root.col2), (1, src.len()));
        let mut names = rows.iter().filter(|r| r.token_name() == kind);
        assert_eq!(names.clone().count(), 2000);
        assert!(names.all(|r| r.parent == root.id as i32));
    }
}
