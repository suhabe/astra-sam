use astra_sam::{
    media::{Video, MAX_INLINE},
    parity::{compare_metadata, Report, trace_report},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{path::Path, process::Command, sync::OnceLock};

fn fixture_dir() -> &'static Path {
    static FIXTURES: OnceLock<tempfile::TempDir> = OnceLock::new();
    FIXTURES.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let generator = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/generate-fixtures.mjs");
        let output = Command::new("node").arg(generator).arg(dir.path()).output().unwrap();
        assert!(output.status.success(), "fixture generation: {}", String::from_utf8_lossy(&output.stderr));
        dir
    }).path()
}

fn oracle() -> Value {
    serde_json::from_str(include_str!("oracle_hashes.json")).unwrap()
}

fn open(case: &Value) -> Video {
    Video::open(fixture_dir().join(case["video"].as_str().unwrap())
        .to_str().unwrap().to_owned()).unwrap()
}

fn digest(v: &Value, mime: &str) -> String {
    let raw = v.as_str().expect("missing media payload")
        .strip_prefix(mime).expect("wrong media format");
    let bytes = STANDARD.decode(raw).expect("invalid base64");
    format!("{:x}", Sha256::digest(bytes))
}

fn check_payload(case: &Value, actual: &Value) {
    let name = case["name"].as_str().unwrap();
    let expected = &case["expected"];
    if expected.is_string() {
        assert_eq!(actual, expected, "{name}: diagnostic");
        return;
    }
    assert!(actual.is_object(), "{name}: unexpected diagnostic: {actual}");
    assert_eq!(actual.as_object().unwrap().len(), expected.as_object().unwrap().len(), "{name}: modalities");
    assert_eq!(expected["frames"].is_null(), actual["frames"].is_null(), "{name}: frame modality presence");
    assert_eq!(expected["audio"].is_null(), actual["audio"].is_null(), "{name}: audio modality presence");
    if let Some(ref_frames) = expected["frames"].as_array() {
        let frames = actual["frames"].as_array().expect("no frames");
        assert_eq!(ref_frames.len(), frames.len(), "{name}: frame count");
        for (i, (a, b)) in ref_frames.iter().zip(frames).enumerate() {
            let delta = (a[0].as_f64().unwrap() - b["timestamp_seconds"].as_f64().unwrap()).abs();
            assert!(delta <= 1e-12, "{name} frame {i}: timestamp drift {delta}");
            assert_eq!(digest(&b["image_url"], "data:image/jpeg;base64,"),
                a[1].as_str().unwrap(), "{name} frame {i}: encoded JPEG digest");
        }
    }
    if !expected["audio"].is_null() {
        let a = &expected["audio"];
        let b = &actual["audio"];
        assert!((a[0].as_f64().unwrap() - b["start_seconds"].as_f64().unwrap()).abs() <= 1e-12,
            "{name}: audio start");
        assert_eq!(digest(&b["audio_url"], "data:audio/wav;base64,"),
            a[1].as_str().unwrap(), "{name}: encoded WAV digest");
    }
}

#[test]
fn differential_python_oracle_24_cases() {
    let oracle = oracle();
    let cases = oracle["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 24);
    // Accumulate failures so CI reports every discrepancy, not just the first.
    let mut failed = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let result = std::panic::catch_unwind(|| {
            let video = open(case);
            let v = &oracle["videos"][case["video"].as_str().unwrap()];
            let mut report = Report::default();
            compare_metadata(&mut report, &v["metadata"], &video.metadata, 1e-12);
            let r = report.result();
            assert_eq!(r["status"], "pass", "{name}: {r}");
            let ts = v["timestamps"].as_array().unwrap();
            assert_eq!(ts.len(), video.timestamps.len(), "{name}: source frame count");
            assert!(ts.iter().zip(&video.timestamps).all(|(a,b)| (a.as_f64().unwrap()-b).abs() <= 1e-12),
                "{name}: source timestamps");
            let budget = case["budget"].as_u64().map(|x| x as usize).unwrap_or(MAX_INLINE);
            check_payload(case, &video.read_with_budget(&case["call"], budget));
        });
        if result.is_err() { failed.push(name); } else { println!("PASS {name}"); }
    }
    assert!(failed.is_empty(), "{} of 24 cases failed: {}", failed.len(), failed.join(", "));
    println!("24/24 frozen Python-reference differential cases passed");
}

#[test]
fn compiled_cli_matches_library() {
    let o = oracle();
    let case = &o["cases"][0];
    let video = open(case);
    let out = Command::new(env!("CARGO_BIN_EXE_astra-sam"))
        .args(["--media-read", &video.path, &case["call"].to_string()]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let actual: Value = serde_json::from_slice(&out.stdout).unwrap();
    check_payload(case, &actual);
    assert_eq!(actual, video.read(&case["call"]).unwrap());
}

#[test]
fn hosted_trace_replay_and_missing_payload() {
    let o = oracle();
    let case = &o["cases"][0];
    let video = open(case);
    let mut call = case["call"].clone();
    let expected = video.read(&call).unwrap();
    // Only use this synthetic trace after independently checking frozen hashes.
    check_payload(case, &expected);
    call["type"] = json!("video_read_call");
    call["call_id"] = json!("fixture");
    let mut trace = json!({"output":[call,{"type":"video_read_call_output","call_id":"fixture","output":expected}]});
    assert_eq!(trace_report(&video,&trace,f64::INFINITY,0.0).unwrap()["status"], "pass");
    trace["output"][1]["output"]["frames"][0].as_object_mut().unwrap().remove("image_url");
    assert_eq!(trace_report(&video,&trace,40.0,0.0).unwrap()["status"], "inconclusive");
    trace["output"].as_array_mut().unwrap().pop();
    assert_eq!(trace_report(&video,&trace,40.0,0.0).unwrap()["status"], "inconclusive");
}
