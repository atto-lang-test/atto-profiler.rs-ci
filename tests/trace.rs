//! Integration tests for the bounded trace parser and critical-path report
//! (`atto_profiler::trace`). These exercise the public surface shared by the
//! CLI, MCP server, and web UI: JSON byte budget, nesting depth, value
//! budget, escapes, integral-float coercion, trace admission, and the
//! `analyze` report shape. Unit tests inside `src/trace.rs` and
//! `src/critical_path.rs` cover the parser internals and DAG arithmetic;
//! this file covers the module as its consumers use it.

use atto_profiler::trace::{
    analyze, parse_json, parse_trace, read_bounded, Json, Trace, MAX_TRACE_BYTES, MAX_VALUES,
};

fn temp_path(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "atto-trace-{}-{}.json",
        name,
        std::process::id()
    ))
}

// ---------------------------------------------------------------------------
// parse_json: the bounded JSON parser
// ---------------------------------------------------------------------------

#[test]
fn parse_json_accepts_scalars_and_containers() {
    assert_eq!(parse_json(b"null").unwrap(), Json::Null);
    assert_eq!(parse_json(b"true").unwrap(), Json::Bool(true));
    assert_eq!(parse_json(b"false").unwrap(), Json::Bool(false));
    assert_eq!(parse_json(b"0").unwrap(), Json::Num(0));
    assert_eq!(parse_json(b"18446744073709551615").unwrap(), Json::Num(u64::MAX));
    assert_eq!(parse_json(b"\"hi\"").unwrap(), Json::Str("hi".into()));
    assert_eq!(parse_json(b"[]").unwrap(), Json::Arr(vec![]));
    assert_eq!(parse_json(b"{}").unwrap(), Json::Obj(vec![]));
    assert_eq!(
        parse_json(b"{\"a\": [1, {\"b\": null}]}").unwrap(),
        Json::Obj(vec![(
            "a".into(),
            Json::Arr(vec![
                Json::Num(1),
                Json::Obj(vec![("b".into(), Json::Null)]),
            ])
        )])
    );
}

#[test]
fn parse_json_rejects_trailing_bytes_and_truncated_values() {
    assert!(parse_json(b"1 2").is_err());
    assert!(parse_json(b"{\"a\":1} garbage").is_err());
    assert!(parse_json(b"").is_err());
    assert!(parse_json(b"[1,").is_err());
    assert!(parse_json(b"{\"a\" 1}").is_err());
    assert!(parse_json(b"tru").is_err());
}

#[test]
fn parse_json_string_escapes_are_exact() {
    let v = parse_json(b"\"a\\\"b\\\\c\\nd\\te\\rf\\u00e9g\"").unwrap();
    assert_eq!(v.as_str(), Some("a\"b\\c\nd\te\rf\u{e9}g"));
    // A raw control byte inside a string is rejected.
    let mut raw = b"\"a".to_vec();
    raw.push(0x01);
    raw.extend_from_slice(b"b\"");
    assert!(parse_json(&raw).is_err());
    // Unsupported escape and bad \u escape.
    assert!(parse_json(b"\"\\x\"").is_err());
    assert!(parse_json(b"\"\\u00zz\"").is_err());
    // Lone surrogate is not a unicode scalar.
    assert!(parse_json(b"\"\\ud800\"").is_err());
}

#[test]
fn parse_json_numbers_distinguish_integers_from_floats() {
    // The parser consumes '-' then digits, then parses the whole text as u64,
    // so a negative integer is rejected (there are no signed Json numbers).
    assert!(parse_json(b"-4").is_err());
    assert_eq!(parse_json(b"1e3").unwrap(), Json::Float(1e3));
    assert_eq!(parse_json(b"2.5e-1").unwrap(), Json::Float(0.25));
    assert!(parse_json(b"18446744073709551616").is_err()); // u64 overflow
}

#[test]
fn json_accessors_are_typed() {
    assert_eq!(Json::Num(7).as_u64(), Some(7));
    assert_eq!(Json::Float(7.0).as_u64(), Some(7)); // integral float coerces
    assert_eq!(Json::Float(7.5).as_u64(), None);
    assert_eq!(Json::Float(-1.0).as_u64(), None);
    assert_eq!(Json::Bool(true).as_u64(), None);
    assert_eq!(Json::Str("7".into()).as_u64(), None);
    assert_eq!(Json::Bool(false).as_bool(), Some(false));
    assert_eq!(Json::Num(0).as_bool(), None);
    let obj = Json::Obj(vec![("k".into(), Json::Num(1))]);
    assert_eq!(obj.get("k").and_then(Json::as_u64), Some(1));
    assert_eq!(obj.get("missing"), None);
    assert_eq!(Json::Num(1).get("k"), None); // get on non-object
    assert_eq!(Json::Arr(vec![Json::Num(2)]).as_arr().map(<[Json]>::len), Some(1));
}

#[test]
fn parse_json_enforces_byte_depth_and_value_budgets() {
    // Nesting deeper than MAX_DEPTH is rejected.
    let deep = format!("{}{}", "[".repeat(34), "]".repeat(34));
    assert!(parse_json(deep.as_bytes()).is_err());
    let ok = format!("{}{}", "[".repeat(30), "]".repeat(30));
    assert!(parse_json(ok.as_bytes()).is_ok());

    // More than MAX_VALUES values is rejected. The outer array counts too.
    let many = format!("[{}0]", "0,".repeat(MAX_VALUES - 1));
    assert!(parse_json(many.as_bytes()).is_err());
    let within = format!("[{}0]", "0,".repeat(MAX_VALUES - 2));
    assert!(parse_json(within.as_bytes()).is_ok());

    // More than MAX_TRACE_BYTES bytes is rejected before parsing.
    let big = vec![b'0'; MAX_TRACE_BYTES + 1];
    assert!(parse_json(&big).is_err());
}

// ---------------------------------------------------------------------------
// parse_trace: trace admission
// ---------------------------------------------------------------------------

fn trace_fixture() -> Vec<u8> {
    b"{\"complete\":true,\"dropped\":0,\"segments\":[{\"id\":1,\"work_ns\":2,\"predecessors\":[]},{\"id\":2,\"work_ns\":5,\"predecessors\":[1]},{\"id\":3,\"work_ns\":7,\"predecessors\":[1]},{\"id\":4,\"work_ns\":3,\"predecessors\":[2,3]}]}"
        .to_vec()
}

#[test]
fn parse_trace_admits_a_well_formed_trace() {
    let trace = parse_trace(&trace_fixture()).unwrap();
    assert!(trace.complete);
    assert_eq!(trace.dropped, 0);
    assert_eq!(
        trace.segments,
        vec![
            (1, 2, vec![]),
            (2, 5, vec![1]),
            (3, 7, vec![1]),
            (4, 3, vec![2, 3]),
        ]
    );
}

#[test]
fn parse_trace_rejects_missing_and_mistyped_fields() {
    assert!(parse_trace(b"{}").is_err()); // missing everything
    assert!(parse_trace(b"{\"complete\":true}").is_err()); // missing dropped/segments
    assert!(parse_trace(b"{\"complete\":true,\"dropped\":0}").is_err());
    assert!(parse_trace(b"{\"complete\":\"yes\",\"dropped\":0,\"segments\":[]}").is_err());
    assert!(parse_trace(b"{\"complete\":true,\"dropped\":\"0\",\"segments\":[]}").is_err());
    assert!(parse_trace(b"{\"complete\":true,\"dropped\":0,\"segments\":{}}").is_err());
    // Segment-level validation.
    assert!(parse_trace(b"{\"complete\":true,\"dropped\":0,\"segments\":[{\"work_ns\":1,\"predecessors\":[]}]}").is_err());
    assert!(parse_trace(b"{\"complete\":true,\"dropped\":0,\"segments\":[{\"id\":1,\"predecessors\":[]}]}").is_err());
    assert!(parse_trace(b"{\"complete\":true,\"dropped\":0,\"segments\":[{\"id\":1,\"work_ns\":1}]}").is_err());
    assert!(parse_trace(b"{\"complete\":true,\"dropped\":0,\"segments\":[{\"id\":1,\"work_ns\":1,\"predecessors\":[\"x\"]}]}").is_err());
    // Fractional predecessors are rejected at parse time; integral floats coerce.
    assert!(parse_trace(b"{\"complete\":true,\"dropped\":0,\"segments\":[{\"id\":1,\"work_ns\":0,\"predecessors\":[2.5]}]}").is_err());
    assert!(parse_trace(b"{\"complete\":true,\"dropped\":0,\"segments\":[{\"id\":1,\"work_ns\":0,\"predecessors\":[1.0]}]}").is_ok());
}

#[test]
fn parse_trace_enforces_the_byte_budget() {
    // MAX_SEGMENTS (100_000) is unreachable through parse_trace because the
    // 1 MiB byte budget trips first for any well-formed segment list; verify
    // that the byte budget is the admission gate at this level.
    let big = vec![b' '; MAX_TRACE_BYTES + 1];
    assert!(parse_trace(&big).is_err());
    let mut padded = trace_fixture();
    padded.extend(std::iter::repeat(b' ').take(MAX_TRACE_BYTES - padded.len()));
    assert!(parse_trace(&padded).is_ok());
}

// ---------------------------------------------------------------------------
// analyze: report shape and admission through critical_path
// ---------------------------------------------------------------------------

#[test]
fn analyze_reports_totals_and_critical_path() {
    let report = analyze(&parse_trace(&trace_fixture()).unwrap()).unwrap();
    assert_eq!(
        report,
        "{\"complete\":true,\"dropped\":0,\"segment_count\":4,\"total_work_ns\":17,\"critical_path_work_ns\":12,\"critical_path\":[1,3,4]}"
    );
}

#[test]
fn analyze_empty_trace_is_null_path_with_zero_total() {
    let report = analyze(&parse_trace(b"{\"complete\":true,\"dropped\":0,\"segments\":[]}").unwrap()).unwrap();
    assert_eq!(
        report,
        "{\"complete\":true,\"dropped\":0,\"segment_count\":0,\"total_work_ns\":0,\"critical_path_work_ns\":null,\"critical_path\":null}"
    );
}

#[test]
fn analyze_propagates_critical_path_admission_failures() {
    // Incomplete capture is not zero-cost work: rejected upstream.
    let trace = Trace {
        complete: false,
        dropped: 0,
        segments: vec![(1, 1, vec![])],
    };
    assert!(analyze(&trace).unwrap_err().contains("Incomplete"));
    let trace = Trace {
        complete: true,
        dropped: 3,
        segments: vec![(1, 1, vec![])],
    };
    assert!(analyze(&trace).unwrap_err().contains("Incomplete"));
    // Unknown predecessor.
    let trace = Trace {
        complete: true,
        dropped: 0,
        segments: vec![(1, 1, vec![9])],
    };
    assert!(analyze(&trace).unwrap_err().contains("Dependency"));
    // Id zero is not a valid identity.
    let trace = Trace {
        complete: true,
        dropped: 0,
        segments: vec![(0, 1, vec![])],
    };
    assert!(analyze(&trace).unwrap_err().contains("Identity"));
}

// ---------------------------------------------------------------------------
// read_bounded: file admission
// ---------------------------------------------------------------------------

#[test]
fn read_bounded_reads_files_and_enforces_its_budget() {
    let path = temp_path("ok");
    std::fs::write(&path, trace_fixture()).unwrap();
    assert_eq!(read_bounded(path.to_str().unwrap()).unwrap(), trace_fixture());

    let missing = temp_path("missing");
    assert!(read_bounded(missing.to_str().unwrap()).is_err());

    let big = temp_path("big");
    std::fs::write(&big, vec![b' '; MAX_TRACE_BYTES + 1]).unwrap();
    assert!(read_bounded(big.to_str().unwrap()).is_err());

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&big);
}