//! Проверка исполняемого файла на временном кэше с эталонным HTML.
use std::process::Command;

use serde_json::Value;
use sudact_mcp::app::DB_FILE;
use sudact_mcp::domain::{DocId, DocRef, PARSER_VERSION, Section};
use sudact_mcp::parse::parse_decision;
use sudact_mcp::store::{Store, StoreConfig};

fn cli() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sudact-mcp-rs"));
    cmd.env_remove("SUDACT_DATA_DIR")
        .env_remove("SUDACT_NO_DOC_CACHE")
        .env_remove("SUDACT_DICTS_FILE")
        .env("SUDACT_UPSTREAM_PROXY", "http://127.0.0.1:1");
    cmd
}

#[tokio::test]
async fn get_from_cache_reads_unicode_window_and_matches_whole_words() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DB_FILE);
    let doc = DocRef::new(Section::Regular, DocId::parse("T13cdsfA411P").unwrap());
    let html = include_str!("fixtures/sudact/2026-12-01/regular_doc_T13cdsfA411P.html");
    let act = parse_decision(doc.section, &doc.doc_id, html).unwrap();
    let store = Store::open(Some(&path), StoreConfig::default()).unwrap();
    store
        .put_document(&doc, html, PARSER_VERSION)
        .await
        .unwrap();
    drop(store);

    let get = |args: &[&str]| -> Value {
        let output = cli()
            .arg("--data-dir")
            .arg(dir.path())
            .args(["get", &doc.url(), "--json"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["from_cache"], true);
        value
    };
    let window = get(&["--offset", "110", "--max-chars", "37"]);
    assert_eq!(
        window["text"],
        act.text.chars().skip(110).take(37).collect::<String>()
    );
    assert_eq!(window["next_offset"], 147);

    let found = get(&["--find", "РЕШИЛ", "--whole-word", "--offset", "1"]);
    assert_eq!(found["offset"], 1);
    let start = found["fragments"][0]["match_offset"].as_u64().unwrap() as usize;
    assert_eq!(
        act.text
            .chars()
            .skip(start)
            .take(5)
            .collect::<String>()
            .to_uppercase(),
        "РЕШИЛ"
    );
    assert!(
        get(&["--find", "РЕШИ", "--whole-word"])
            .get("fragments")
            .is_none()
    );
    assert!(get(&["--find", "РЕШИ"]).get("fragments").is_some());
}

#[test]
fn search_checks_cursor_before_requesting_a_page() {
    let output = cli()
        .args([
            "search",
            "--query",
            "иск",
            "--cursor",
            "bad-cursor",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let err: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(err["code"], "invalid_argument");
    assert!(err["message"].as_str().unwrap().contains("cursor"));
}
