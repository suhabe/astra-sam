use anyhow::{bail, ensure, Context, Result};
use reqwest::blocking::{multipart, Client};
use serde_json::{json, Value};
use std::{collections::HashMap, env, process::{Command, Output}, time::{Duration,Instant}, fs::OpenOptions, io::Write};

fn text(v: &Value) -> Result<&str> { v.as_str().context("expected string") }
fn arr(v: &Value) -> Result<&Vec<Value>> { v.as_array().context("expected array") }
fn run(cmd: &mut Command) -> Result<Output> {
    let o = cmd.output().context("starting subprocess")?;
    ensure!(o.status.success(), "subprocess failed: {}", String::from_utf8_lossy(&o.stderr));
    Ok(o)
}
use astra_sam::{media::Video, parity};
fn checked(r: reqwest::blocking::Response) -> Result<Value> {
    let status = r.status(); let body = r.text()?;
    ensure!(status.is_success(), "HTTP {status}: {body}");
    Ok(serde_json::from_str(&body)?)
}
struct Sam<'a> { client: &'a Client, video: &'a Video, file_id: Option<String>, cache: HashMap<(String,String), Vec<Value>> }
impl Sam<'_> {
    fn track(&mut self, args: &Value) -> Result<Value> {
        let prompt = text(&args["prompt"])?.to_owned();
        let direction = text(&args["direction"])?.to_owned();
        ensure!(["both", "forward", "backward"].contains(&direction.as_str()), "invalid tracking direction");
        let from = args["start_frame"].as_u64().context("invalid start_frame")? as usize;
        let to = args["end_frame"].as_u64().map(|x| x as usize).unwrap_or(self.video.timestamps.len());
        ensure!(from < to && to <= self.video.timestamps.len(), "invalid frame range (end is exclusive)");
        let with_masks = args["include_masks"].as_bool().context("invalid include_masks")?;
        ensure!(self.video.timestamps.len() <= 15000, "Meta SAM 3.1 accepts at most 15000 frames per request; split the video and reconcile tracks across chunks");
        let key = (prompt, direction);
        if !self.cache.contains_key(&key) {
            if self.file_id.is_none() {
                let form = multipart::Form::new().text("purpose", "user_data").file("file", &self.video.path)?;
                let r = checked(self.client.post("https://api.meta.ai/v1/files")
                    .bearer_auth(env::var("MODEL_API_KEY")?).multipart(form).send()?)?;
                self.file_id = Some(text(&r["id"])?.to_owned());
                eprintln!("Meta upload: {}", self.file_id.as_ref().unwrap());
            }
            let helper = concat!(env!("CARGO_MANIFEST_DIR"), "/sam.mjs");
            let o = run(Command::new("node").arg(helper).arg(self.file_id.as_ref().unwrap()).arg(&key.0).arg(&key.1))?;
            let mut records: Vec<Value> = serde_json::from_slice(&o.stdout)?;
            for r in &mut records {
                let i = r["frame"].as_u64().context("missing SAM frame index")? as usize;
                r["timestamp_seconds"] = json!(*self.video.timestamps.get(i).context("SAM frame index outside source")?);
            }
            self.cache.insert(key.clone(), records);
        }
        let records = &self.cache[&key];
        let mut selected = Vec::new();
        for r in records {
            let i = r["frame"].as_u64().unwrap() as usize;
            if from <= i && i < to {
                let mut row = r.clone();
                if !with_masks { row.as_object_mut().unwrap().remove("mask_rle"); }
                selected.push(row);
            }
        }
        let result = json!({"prompt": key.0, "direction": key.1, "start_frame": from, "end_frame": to,
            "source_frame_count": self.video.timestamps.len(), "total_detection_records": records.len(),
            "records": selected, "note": "Object IDs scoped to this SAM request. RLE describes the decoded mask raster; use its dimensions and source-pixel box for alignment. Missing detections do not prove absence."});
        ensure!(result.to_string().len() < 9_000_000, "result too large for a tool output; request a smaller frame range (cached, no new SAM run)");
        Ok(result)
    }
}
// Opt-in telemetry for synthetic benchmark runs. No API keys, media payloads,
// or model reasoning are logged. Tool outcomes and usage are kept separate.
fn audit(event:Value)->Result<()>{
    if let Some(path)=env::var_os("ASTRA_VALIDATION_TRACE"){
        let mut file=OpenOptions::new().create(true).append(true).open(path)?;
        serde_json::to_writer(&mut file,&event)?;
        writeln!(file)?;
    }
    Ok(())
}
fn main() -> Result<()> {
    let mut a = env::args().skip(1);
    let first = a.next().context("usage: astra-sam VIDEO QUESTION | --media-read VIDEO CALL_JSON | --media-read-reference VIDEO CALL_JSON | --metadata VIDEO | --hosted VIDEO TRACE [QUESTION] | --reference-trace VIDEO TRACE")?;
    if first == "--sam-track" {
        let video=Video::open(a.next().context("missing video path")?)?;
        let prompt=a.collect::<Vec<_>>().join(" ");
        ensure!(!prompt.is_empty(),"missing SAM prompt");
        let client=Client::builder().timeout(Duration::from_secs(180)).build()?;
        let mut sam=Sam{client:&client,video:&video,file_id:None,cache:HashMap::new()};
        let started=Instant::now();
        let result=sam.track(&json!({"prompt":prompt,"direction":"both","start_frame":0,"end_frame":null,"include_masks":true}));
        // Delete the synthetic upload even when inference or parsing fails.
        if let Some(id)=&sam.file_id{
            if let Ok(key)=env::var("MODEL_API_KEY"){
                if client.delete(format!("https://api.meta.ai/v1/files/{id}")).bearer_auth(key).timeout(Duration::from_secs(30)).send().and_then(|r|r.error_for_status()).is_err(){
                    eprintln!("Warning: Meta upload {id} could not be deleted");
                }
            }
        }
        println!("{}",json!({"elapsed_ms":started.elapsed().as_millis() as u64,"result":result?}));
        return Ok(());
    }
    if first == "--hosted" {
        let video = Video::open(a.next().context("missing video path")?)?;
        let trace = a.next().context("missing trace file")?;
        let question = a.collect::<Vec<_>>().join(" ");
        let report = parity::hosted(&video, &trace, if question.is_empty() { None } else { Some(&question) })?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        std::process::exit(parity::exit_code(&report));
    }
    if first == "--reference-trace" {
        let video = Video::open_reference(a.next().context("missing video path")?)?;
        let path = a.next().context("missing trace file")?;
        let trace: Value = serde_json::from_slice(&std::fs::read(path)?)?;
        let report = parity::trace_report(&video, &trace, f64::INFINITY, 0.0)?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        std::process::exit(parity::exit_code(&report));
    }
    if first == "--metadata" {
        let video = Video::open(a.next().context("missing video path")?)?;
        println!("{}", json!({"metadata":video.metadata,"timestamps":video.timestamps}));
        return Ok(());
    }
    if first == "--media-read" || first == "--media-read-reference" {
        let path=a.next().context("missing video path")?;
        let video = if first=="--media-read-reference" {Video::open_reference(path)?} else {Video::open(path)?};
        let call: Value = serde_json::from_str(&a.next().context("missing read call JSON")?)?;
        let budget = a.next().map(|x| x.parse::<usize>()).transpose()?.unwrap_or(astra_sam::media::MAX_INLINE);
        println!("{}", video.read_with_budget(&call, budget));
        return Ok(());
    }
    let video = Video::open(first)?;
    let question = a.collect::<Vec<_>>().join(" ");
    ensure!(!question.is_empty(), "missing question");
    let client = Client::builder().timeout(Duration::from_secs(1800)).build()?;
    let key = env::var("OPENAI_API_KEY")?;
    let mut sam = Sam {client: &client, video: &video, file_id: None, cache: HashMap::new()};
    let mut tools = json!([
        {"type":"video_read", "execution":"client"},
        {"type":"function", "name":"segment_video", "description":"Run SAM 3.1 on the original video and return per-frame boxes, track IDs, confidence, binary mask foreground-pixel count, and optional exact binary mask RLE. Use a short noun phrase for one concept or Meta object-prompt grammar. Results are cached per prompt and direction; select any source-frame interval; end_frame exclusive or null for end. IDs are only stable within a run, not guaranteed through occlusions.", "strict":true,
         "parameters":{"type":"object","properties":{
            "prompt":{"type":"string"},"direction":{"type":"string","enum":["both","forward","backward"]},
            "start_frame":{"type":"integer","minimum":0}, "end_frame":{"type":["integer","null"]},
            "include_masks":{"type":"boolean"}},"required":["prompt","direction","start_frame","end_frame","include_masks"],"additionalProperties":false}}
    ]);
    let sam_enabled = !matches!(env::var("SAM_ENABLED").as_deref(), Ok("0"));
    if !sam_enabled { tools.as_array_mut().unwrap().truncate(1); }
    let mut input = json!([{"role":"user","content":[
        {"type":"input_video_reference","execution":"client","video_id":"source"},
        {"type":"input_text","text":question}]}]);
    let mut previous: Option<String> = None;
    let max_rounds=env::var("ASTRA_MAX_TOOL_ROUNDS").ok().map(|v|v.parse::<usize>()).transpose()?.unwrap_or(usize::MAX);
    let mut round=0usize;
    loop {
        ensure!(round<max_rounds,"tool round budget exhausted");
        round+=1;
        let mut body = json!({"model":env::var("ASTRA_MODEL").unwrap_or_else(|_|"gpt-6.3-astra".to_owned()),"store":true,"parallel_tool_calls":false,"tools":tools,"input":input,
            "instructions":(if sam_enabled { "Use native video_read to inspect the original video and audio. Use segment_video when precise segmentation or tracking helps. For noun phrases set direction to both. Query narrow frame ranges when outputs would be large. Treat detections as evidence, not certainty." } else { "Use native video_read to inspect the original video and audio." })});
        if let Some(id) = &previous { body["previous_response_id"] = json!(id); }
        let api_started=Instant::now();
        let r = checked(client.post("https://api.openai.com/v1/responses").bearer_auth(&key).json(&body).send()?)?;
        audit(json!({"kind":"response","round":round,"response_id":r["id"],"usage":r["usage"],"elapsed_ms":api_started.elapsed().as_millis() as u64,"status":r["status"]}))?;
        ensure!(r["status"] == "completed", "response did not complete: {}", r["status"]);
        let mut outputs = Vec::new();
        for c in arr(&r["output"])? {
            let kind = text(&c["type"])?;
            let tool_started=Instant::now();
            let result = match kind {
                "video_metadata_call" => {
                    ensure!(c["execution"] == "client" && c["video_id"] == "source" && c["file_id"].is_null() && c["call_id"].is_string(), "unexpected metadata reference");
                    json!({"type":"video_metadata_call_output","execution":"client","call_id":c["call_id"],"output":video.metadata})
                },
                "video_read_call" => {
                    ensure!((c["execution"].is_null() || c["execution"] == "client") && c["video_id"] == "source" && c["file_id"].is_null() && c["call_id"].is_string() && c["status"] == "completed", "unexpected video reference or incomplete read");
                    let media = video.read(c).unwrap_or_else(|_| json!("The decoder could not read this interval."));
                    json!({"type":"video_read_call_output","execution":"client","call_id":c["call_id"],"status":"completed","output":media})
                },
                "function_call" => {
                    let result = (|| -> Result<Value> {
                        ensure!(c["name"] == "segment_video", "unknown function");
                        sam.track(&serde_json::from_str(text(&c["arguments"])?)?)
                    })().unwrap_or_else(|e| json!({"error":format!("{e:#}")}));
                    audit(json!({"kind":"sam","round":round,"name":c["name"],"arguments":c["arguments"],"ok":result["error"].is_null() && result["records"].is_array(),"record_count":result["records"].as_array().map(|v|v.len()),"elapsed_ms":tool_started.elapsed().as_millis() as u64,"error":result["error"]}))?;
                    json!({"type":"function_call_output","call_id":c["call_id"],"output":result.to_string()})
                },
                _ => continue,
            };
            if kind=="video_read_call"{
                audit(json!({"kind":"video_read","round":round,"start":c["start_seconds"],"end":c["end_seconds"],"options":c["frames"],"frame_count":result["output"]["frames"].as_array().map(|v|v.len()),"has_audio":result["output"]["audio"].is_object(),"ok":result["output"].is_object(),"elapsed_ms":tool_started.elapsed().as_millis() as u64}))?;
            }
            eprintln!("fulfilled {kind}"); outputs.push(result);
        }
        if outputs.is_empty() {
            ensure!(r["status"] == "completed", "response did not complete: {}", r["status"]);
            for item in arr(&r["output"])? {
                if item["type"] == "message" {
                    for c in arr(&item["content"])? {
                        if c["type"] == "output_text" { println!("{}", text(&c["text"])?); }
                        else if c["type"] == "refusal" { bail!("{}", c["refusal"]); }
                    }
                }
            }
            break;
        }
        previous = Some(text(&r["id"])?.to_owned());
        input = json!(outputs);
    }
    if let Some(id) = &sam.file_id {
        if let Ok(key)=env::var("MODEL_API_KEY"){
            if client.delete(format!("https://api.meta.ai/v1/files/{id}")).bearer_auth(key).timeout(Duration::from_secs(30)).send().and_then(|r|r.error_for_status()).is_err(){
                eprintln!("Warning: Meta upload {id} could not be deleted");
            }
        }
    }
    Ok(())
}
