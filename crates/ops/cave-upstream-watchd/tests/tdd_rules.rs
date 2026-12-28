// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What counts as a stub, and which files are tests.

use cave_upstream_watchd::tdd::{FileKind, StubFinding, StubKind, classify_file, scan_path};
use std::path::Path;

fn scan(body: &str) -> Vec<StubFinding> {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("x.rs");
    std::fs::write(&file, body).unwrap();
    scan_path(&file).unwrap()
}

fn lines(body: &str) -> Vec<usize> {
    scan(body).iter().map(|stub| stub.line).collect()
}

/// README.md, rule 4, names `todo!()` and `unimplemented!()`.
#[test]
fn a_branch_that_cannot_be_reached_is_no_stub() {
    let body = "fn a() { unimplemented!() }\nfn b() { unreachable!(\"checked above\") }\n";
    let found = scan(body);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].kind, StubKind::Unimplemented);
}

#[test]
fn a_raw_string_ends_with_its_own_mark() {
    let body = r###"
let a = r#"fn fake() { "x"; todo!() }"#;
let b = r"\"; let c = br##"todo!() "# todo!()"##;
fn real() { todo!() }
let r = 1; let s = for"todo!()";
"###;
    assert_eq!(lines(body), [4]);
}

#[test]
fn a_quote_as_a_character_begins_no_string() {
    let body = "let q = ['\"', '\\''];\nfn a<'x>() { todo!() }\nlet s = \"todo!()\";\n";
    assert_eq!(lines(body), [2]);
}

#[test]
fn a_quote_in_a_comment_hides_nothing() {
    let body = "// 5\" wide\nfn a() { todo!() }\n//! it's \"\nfn b() { todo!() } // todo!()\n";
    assert_eq!(lines(body), [2, 4]);
}

#[test]
fn a_comment_between_marks_ends_where_it_ends() {
    let real = "fn a() { todo!() }";
    for comment in [
        "/* 5\" */",
        "/* https://example.com */",
        "/* a /* \" */ b */",
    ] {
        assert_eq!(lines(&format!("{comment} {real}\n")), [1], "{comment}");
    }
    assert_eq!(lines(&format!("/*\n/// \"\n*/ {real}\n")), [3]);
    assert_eq!(lines("/* todo!() */ fn a() {}\n"), [0; 0]);
    assert_eq!(lines(&format!("let s = \"/*\"; {real}\n")), [1]);
}

#[test]
fn the_search_finds_no_stub_in_itself() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tdd/stub_scan.rs");
    let found = scan_path(file).unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_folder_of_tests_is_a_test() {
    let kind = |path| classify_file(Path::new(path));
    assert_eq!(
        kind("crates/ops/cave-foo/src/cluster_tests/joins.rs"),
        FileKind::Test
    );
    assert_eq!(
        kind("crates/ops/cave-foo/src/contests/list.rs"),
        FileKind::Impl
    );
    assert_eq!(
        kind("crates/ops/cave-foo/src/load_tests.d/list.rs"),
        FileKind::Impl
    );
}
