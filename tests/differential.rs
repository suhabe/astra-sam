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
        let source=std::fs::read(dir.path().join("hosted_fixture.mp4")).unwrap();
        assert_eq!(format!("{:x}",Sha256::digest(&source)), "8f83bc33bce52c472492756d3722af04eb4a9e6982cd4bc66b9e9d720d9ddd52",
            "compressed fixture changed; do not regenerate calibration expectations");
        dir
    }).path()
}

fn oracle() -> Value {
    serde_json::from_str(include_str!("oracle_hashes.json")).unwrap()
}

fn open(case: &Value) -> Video {
    Video::open_reference(fixture_dir().join(case["video"].as_str().unwrap())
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
        .args(["--media-read-reference", &video.path, &case["call"].to_string()]).output().unwrap();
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


fn png_rgb(frame:&Value)->image::RgbImage {
    let url=frame["image_url"].as_str().expect("missing image");
    let data=STANDARD.decode(url.strip_prefix("data:image/png;base64,").expect("production reader must return PNG")).unwrap();
    image::load_from_memory_with_format(&data,image::ImageFormat::Png).unwrap().to_rgb8()
}

#[test]
fn calibrated_hosted_trace_frozen_rgb() {
    let oracle:Value=serde_json::from_str(include_str!("hosted_calibration.json")).unwrap();
    let video=Video::open(fixture_dir().join("hosted_fixture.mp4").to_str().unwrap().to_owned()).unwrap();
    let (mut count,mut exact)=(0,0);
    for case in oracle["cases"].as_array().unwrap(){
        let actual=video.read(&case["call"]).unwrap();
        let frames=actual["frames"].as_array().expect("expected calibrated frames");
        let expected=case["frames"].as_array().unwrap();
        assert_eq!(frames.len(),expected.len(),"call {}",case["call"]);
        for (a,b) in expected.iter().zip(frames){
            let ts=b["timestamp_seconds"].as_f64().unwrap();
            assert!((a[0].as_f64().unwrap()-ts).abs()<=1e-12,"timestamp {ts}");
            let im=png_rgb(b);
            assert_eq!(im.dimensions(),(case["width"].as_u64().unwrap() as u32,case["height"].as_u64().unwrap() as u32));
            let hash=format!("{:x}",Sha256::digest(im.as_raw()));
            assert_eq!(hash,a[1].as_str().unwrap(),"calibrated RGB at {ts}");
            if a[3].is_null(){
                assert_eq!(hash,a[2].as_str().unwrap(),"actual hosted RGB at {ts}");
                exact+=1;
            } else {
                // The calibrated hash is independently cross-checked against
                // the original hosted PNG. It is NOT a hosted-exact hash.
                assert!(a[3].as_f64().unwrap()>=40.0);
                assert_ne!(a[1],a[2]);
            }
            count+=1;
        }
    }
    assert_eq!((count,exact),(29,24));
    println!("29/29 frozen calibrated RGB matches; 24/29 exact captured hosted RGB matches");
}

#[test]
fn calibrated_profile_preserves_audio_errors_and_grid_timing(){
    let oracle=oracle();
    for case in oracle["cases"].as_array().unwrap(){
        let name=case["name"].as_str().unwrap();
        let video=Video::open(fixture_dir().join(case["video"].as_str().unwrap()).to_str().unwrap().to_owned()).unwrap();
        let budget=case["budget"].as_u64().map(|x|x as usize).unwrap_or(MAX_INLINE);
        let actual=video.read_with_budget(&case["call"],budget);
        let expected=&case["expected"];
        if expected.is_string(){
            assert_eq!(&actual,expected,"{name}");
            continue;
        }
        assert!(actual.is_object(),"{name}: {actual}");
        assert_eq!(actual.as_object().unwrap().len(),expected.as_object().unwrap().len(),"{name}: modalities");
        assert_eq!(actual["audio"].is_null(),expected["audio"].is_null(),"{name}: audio presence");
        assert_eq!(actual["frames"].is_null(),expected["frames"].is_null(),"{name}: frame presence");
        if let Some(a)=expected["audio"].as_array(){
            assert!((a[0].as_f64().unwrap()-actual["audio"]["start_seconds"].as_f64().unwrap()).abs()<=1e-12);
            assert_eq!(digest(&actual["audio"]["audio_url"],"data:audio/wav;base64,"),a[1].as_str().unwrap(),"{name}: audio bytes");
        }
        if let Some(a)=expected["frames"].as_array(){
            let b=actual["frames"].as_array().unwrap();
            // Four cases intentionally differ from the immutable Python
            // reference oracle. These target-grid expectations were computed
            // independently from the source PTS and rational request grid.
            let expected_times:Vec<f64>=match name {
                "cfr_2"=>vec![0.25,0.6,1.1],
                "cfr_3"=>vec![0.25,0.5166666666666667,0.75],
                "compressed_1"=>vec![0.125,0.2159090909090909,0.3068181818181818,0.3977272727272727,0.48863636363636365,0.5795454545454546,0.6704545454545454,0.7613636363636364,0.8522727272727273],
                "compressed_3"=>vec![1./3.,0.425,0.55,0.675],
                _=>a.iter().map(|x|x[0].as_f64().unwrap()).collect(),
            };
            assert_eq!(expected_times.len(),b.len(),"{name}: frame count");
            let opts=&case["call"]["frames"];
            let w=opts["size"]["width"].as_u64().or_else(||opts["crop"]["width"].as_u64()).unwrap_or(video.metadata["width"].as_u64().unwrap()) as u32;
            let h=opts["size"]["height"].as_u64().or_else(||opts["crop"]["height"].as_u64()).unwrap_or(video.metadata["height"].as_u64().unwrap()) as u32;
            for (x,y) in expected_times.iter().zip(b){
                assert!((x-y["timestamp_seconds"].as_f64().unwrap()).abs()<=1e-12,"{name}: timestamp");
                assert_eq!(png_rgb(y).dimensions(),(w,h),"{name}: PNG size");
            }
        }
    }
    println!("24/24 calibrated profile grid timing/audio/diagnostic/shape cases passed");
}

#[test]
fn calibrated_cli_and_odd_display_crop(){
    let video=Video::open(fixture_dir().join("tests/fixtures/cfr.mov").to_str().unwrap().to_owned()).unwrap();
    let call=json!({"start_seconds":0,"end_seconds":0.25,"modalities":["frames"],"frames":{"fps":4}});
    let full=video.read(&call).unwrap();
    let img=png_rgb(&full["frames"][0]);
    // Verify the lossless RGB representation against the synthetic source,
    // independent of any previous reader or hosted hash.
    for (x,y,p) in img.enumerate_pixels(){
        assert_eq!(p.0,[((x*3)%256) as u8,((y*5)%256) as u8,((x+y)%256) as u8]);
    }
    let mut cropped=call.clone();
    cropped["frames"]["crop"]=json!({"x":3,"y":5,"width":17,"height":13});
    let actual=video.read(&cropped).unwrap();
    let pixels=png_rgb(&actual["frames"][0]);
    let expected=image::imageops::crop_imm(&img,3,5,17,13).to_image();
    assert_eq!(pixels,expected);
    let out=Command::new(env!("CARGO_BIN_EXE_astra-sam")).args(["--media-read",&video.path,&cropped.to_string()]).output().unwrap();
    assert!(out.status.success(),"{}",String::from_utf8_lossy(&out.stderr));
    assert_eq!(serde_json::from_slice::<Value>(&out.stdout).unwrap(),actual);
}


#[test]
fn captured_hosted_grid_and_source_frame_identity(){
    use num_traits::ToPrimitive;
    let oracle:Value=serde_json::from_str(include_str!("hosted_temporal.json")).unwrap();
    let video=Video::open(fixture_dir().join("hosted_fixture.mp4").to_str().unwrap().to_owned()).unwrap();
    let tolerance=video.tick.to_f64().unwrap()+1e-12;
    let (mut count,mut exact)=(0,0);
    for case in oracle["cases"].as_array().unwrap(){
        let actual=video.read(&case["call"]).unwrap();
        let frames=actual["frames"].as_array().expect("expected grid frames");
        let expected=case["frames"].as_array().unwrap();
        assert_eq!(frames.len(),expected.len(),"{}",case["call"]);
        for (a,b) in expected.iter().zip(frames){
            let t=b["timestamp_seconds"].as_f64().unwrap();
            assert!((a[0].as_f64().unwrap()-t).abs()<=tolerance,"hosted time at source index {}: {t}",a[1]);
            let im=png_rgb(b);
            assert_eq!(im.dimensions(),(case["width"].as_u64().unwrap() as u32,case["height"].as_u64().unwrap() as u32));
            let hash=format!("{:x}",Sha256::digest(im.as_raw()));
            assert_eq!(hash,a[2].as_str().unwrap(),"source frame {} at grid timestamp {t}",a[1]);
            if a[4].is_null(){
                assert_eq!(hash,a[3].as_str().unwrap(),"hosted-exact source frame {}",a[1]);
                exact+=1;
            }else{
                assert!(a[4].as_f64().unwrap()>=40.);
                assert_ne!(a[2],a[3]);
            }
            count+=1;
        }
    }
    assert_eq!((count,exact),(21,11));
    println!("21/21 captured hosted grid and calibrated RGB comparisons; 11 exact hosted RGB matches");
}


#[test]
fn frozen_source_frame42_independent_decoder(){
    // Isolate source/decoder behavior from the Rust sampler and PNG encoder.
    let path=fixture_dir().join("hosted_fixture.mp4");
    for (w,h,expected) in [
        (240usize,180usize,"f6229d6175747d9397e45f5b82f4a3f29e8d3e6e7755edced911b52ad38c625a"),
        (320,240,"7ac03f52d83e41330a69c05dbd3241a8f2fae9be5a23292faf41599c8488d639"),
    ]{
        let out=Command::new("ffmpeg").args([
            "-v","error","-noautorotate","-i",path.to_str().unwrap(),
            "-map","0:0","-an","-sn","-dn","-vf",&format!("scale={w}:{h}:flags=bicubic,format=rgb24"),
            "-fps_mode","passthrough","-frames:v","43","-threads","1",
            "-c:v","rawvideo","-pix_fmt","rgb24","-f","rawvideo","pipe:1",
        ]).output().unwrap();
        assert!(out.status.success(),"independent decoder: {}",String::from_utf8_lossy(&out.stderr));
        let stride=w*h*3;
        assert_eq!(out.stdout.len(),43*stride,"unexpected decoder frame count");
        assert_eq!(format!("{:x}",Sha256::digest(&out.stdout[42*stride..43*stride])),expected,
            "frame42 {w}x{h}: pinned source/FFmpeg decoder differs independently of Rust sampling");
    }
    println!("Frozen source frame 42: both independent RGB hashes match");
}
