//! Fail-closed differential comparator and hosted trace capture. No Python.
use anyhow::{ensure,Context,Result};
use base64::{engine::general_purpose::STANDARD,Engine};
use num_traits::ToPrimitive;
use reqwest::blocking::{multipart,Client};
use serde_json::{json,Value};
use std::{env,fs,time::Duration};
use crate::{media::Video,pixels};

#[derive(Default)]pub struct Report{checks:Vec<Value>}
impl Report{
    fn add(&mut self,name:&str,status:&str,detail:impl Into<String>){let detail:String=detail.into();self.checks.push(json!({"check":name,"status":status,"detail":detail}));}
    fn check(&mut self,name:&str,ok:bool,detail:impl Into<String>){self.add(name,if ok{"pass"}else{"fail"},detail);}
    fn unknown(&mut self,name:&str,detail:impl Into<String>){self.add(name,"inconclusive",detail);}
    pub fn result(&self)->Value{
        let count=|s:&str|self.checks.iter().filter(|c|c["status"]==s).count();
        let (pass,fail,unknown)=(count("pass"),count("fail"),count("inconclusive"));
        let status=if fail>0{"fail"}else if unknown>0||pass==0{"inconclusive"}else{"pass"};
        json!({"status":status,"counts":{"pass":pass,"fail":fail,"inconclusive":unknown},"checks":self.checks})
    }
}
pub fn exit_code(report:&Value)->i32{match report["status"].as_str(){Some("pass")=>0,Some("fail")=>1,_=>2}}
fn inline(v:&Value)->Result<(&str,Vec<u8>)>{
    let s=v.as_str().context("inline media unavailable")?;
    let (mime,b64)=s.strip_prefix("data:").and_then(|s|s.split_once(";base64,")).context("inline media unavailable")?;
    ensure!(b64.len()<=72*1024*1024,"media payload too large");
    Ok((mime,STANDARD.decode(b64)?))
}
fn finite(v:&Value)->Option<f64>{v.as_f64().filter(|n|n.is_finite())}
fn timestamp(r:&mut Report,name:&str,a:&Value,b:&Value,tol:f64){
    match (finite(a),finite(b)) {
        (Some(a),Some(b))=>r.check(name,(a-b).abs()<=tol,format!("delta={:.12}s",(a-b).abs())),
        (None,_)=>r.unknown(name,"Reference timestamp unavailable."),
        (_,None)=>r.add(name,"fail","Candidate timestamp unavailable."),
    }
}
#[derive(Debug,PartialEq,Eq)]struct Pcm{rate:u32,channels:u16,samples:Vec<i16>}
fn u16le(s:&[u8])->u16{u16::from_le_bytes(s.try_into().unwrap())}
fn u32le(s:&[u8])->u32{u32::from_le_bytes(s.try_into().unwrap())}
fn pcm(v:&Value)->Result<Pcm>{
    let (mime,bytes)=inline(v)?;
    let (rate,channels,payload)=match mime.to_ascii_lowercase().as_str(){
        "audio/pcm"=>(24000,1,bytes.as_slice()),
        "audio/wav"|"audio/wave"|"audio/x-wav"=>{
            ensure!(bytes.len()>=12&&&bytes[..4]==b"RIFF"&&&bytes[8..12]==b"WAVE","invalid WAV header");
            let limit=8usize+u32le(&bytes[4..8]) as usize;ensure!(limit<=bytes.len(),"truncated RIFF");
            let (mut fmt,mut data)=(None,None);let mut i=12;
            while i+8<=limit{
                let n=u32le(&bytes[i+4..i+8]) as usize;let start=i+8;let end=start.checked_add(n).context("WAV overflow")?;
                ensure!(end<=limit,"truncated WAV chunk");
                match &bytes[i..i+4]{b"fmt "=>{ensure!(n>=16,"short WAV format");let p=&bytes[start..end];ensure!(u16le(&p[..2])==1&&u16le(&p[14..16])==16,"not PCM16 WAV");fmt=Some((u32le(&p[4..8]),u16le(&p[2..4])));},b"data"=>data=Some(&bytes[start..end]),_=>{}}
                i=end+(n%2);
            }
            let (rate,channels)=fmt.context("missing WAV format")?;(rate,channels,data.context("missing WAV data")?)
        },
        _=>anyhow::bail!("unsupported audio encoding"),
    };
    ensure!(rate>0&&channels>0&&!payload.is_empty()&&payload.len()%(channels as usize*2)==0,"empty or truncated PCM16");
    Ok(Pcm{rate,channels,samples:payload.chunks_exact(2).map(u16le).map(|x|x as i16).collect()})
}
#[derive(Clone,Copy)]pub struct Thresholds{pub time:f64,pub psnr:f64,pub audio_rms:f64}
pub fn compare(r:&mut Report,name:&str,reference:&Value,candidate:&Value,call:&Value,t:Thresholds){
    if !reference.is_object(){r.unknown(name,"Reference result/payload unavailable or diagnostic.");return;}
    if !candidate.is_object(){r.add(name,"fail","Candidate returned diagnostic instead of media.");return;}
    let Some(modes)=call["modalities"].as_array().filter(|m|!m.is_empty()) else{r.unknown(name,"Missing requested modalities.");return;};
    for modality in modes{
        let mode=modality.as_str().unwrap_or("");let tag=format!("{name}.{mode}");
        let a=&reference[mode];let b=&candidate[mode];
        if a.is_null(){r.unknown(&tag,"Reference omitted requested modality.");continue;}
        if b.is_null(){r.add(&tag,"fail","Candidate omitted reference modality.");continue;}
        match mode{
            "frames"=>{
                let Some(a)=a.as_array().filter(|x|!x.is_empty()) else{r.unknown(&tag,"No reference frames.");continue;};
                let Some(b)=b.as_array()else{r.add(&tag,"fail","Invalid candidate frame list.");continue;};
                r.check(&format!("{name}.frame_count"),a.len()==b.len(),format!("{} reference, {} candidate",a.len(),b.len()));
                for (i,(x,y)) in a.iter().zip(b).enumerate(){
                    let tag=format!("{name}.frame[{i}]");
                    timestamp(r,&format!("{tag}.timestamp"),&x["timestamp_seconds"],&y["timestamp_seconds"],t.time);
                    let p=inline(&x["image_url"]).and_then(|(_,bytes)|pixels::decode(&bytes));
                    let q=inline(&y["image_url"]).and_then(|(_,bytes)|pixels::decode(&bytes));
                    match (p,q){
                        (Ok(p),Ok(q))=>{
                            let same=(p.w,p.h)==(q.w,q.h);
                            r.check(&format!("{tag}.shape"),same,format!("{}x{} vs {}x{}",p.w,p.h,q.w,q.h));
                            if !same{continue;}
                            let mse=p.data.iter().zip(&q.data).map(|(&a,&b)|((a as f64)-(b as f64)).powi(2)).sum::<f64>()/p.data.len() as f64;
                            let psnr=if mse==0.0{f64::INFINITY}else{10.0*(65025.0/mse).log10()};
                            r.check(&format!("{tag}.pixels"),psnr>=t.psnr,format!("PSNR={psnr:.6} dB; exact={}",mse==0.0));
                        },
                        (Err(_),_)=>r.unknown(&format!("{tag}.pixels"),"Reference image unavailable or unreadable."),
                        (_,Err(_))=>r.add(&format!("{tag}.pixels"),"fail","Candidate image unavailable or unreadable."),
                    }
                }
            },
            "audio"=>{
                timestamp(r,&format!("{tag}.start"),&a["start_seconds"],&b["start_seconds"],t.time);
                match (pcm(&a["audio_url"]),pcm(&b["audio_url"])) {
                    (Ok(x),Ok(y))=>{
                        let same=(x.rate,x.channels)==(y.rate,y.channels);
                        r.check(&format!("{tag}.format"),same,format!("{} Hz/{} ch vs {} Hz/{} ch",x.rate,x.channels,y.rate,y.channels));
                        r.check(&format!("{tag}.sample_count"),x.samples.len()==y.samples.len(),format!("{} vs {}",x.samples.len(),y.samples.len()));
                        if same&&x.samples.len()==y.samples.len(){
                            let rms=(x.samples.iter().zip(&y.samples).map(|(&a,&b)|((a as f64)-(b as f64)).powi(2)).sum::<f64>()/x.samples.len() as f64).sqrt();
                            r.check(&format!("{tag}.samples"),rms<=t.audio_rms,format!("RMS error={rms:.6}; exact={}",rms==0.0));
                        }
                    },
                    (Err(_),_)=>r.unknown(&format!("{tag}.samples"),"Reference audio unavailable or unreadable."),
                    (_,Err(_))=>r.add(&format!("{tag}.samples"),"fail","Candidate audio unavailable or unreadable."),
                }
            },
            _=>r.unknown(&tag,"Unsupported modality."),
        }
    }
}
pub fn compare_metadata(r:&mut Report,expected:&Value,actual:&Value,tol:f64){
    for key in ["duration_seconds","width","height","source_fps","has_audio"]{
        let name=format!("metadata.{key}");let (e,a)=(&expected[key],&actual[key]);
        if e.is_null(){r.unknown(&name,"Reference property absent.");continue;}
        if ["duration_seconds","source_fps"].contains(&key){timestamp(r,&name,e,a,tol);}else{r.check(&name,e==a,format!("{e} vs {a}"));}
    }
}
pub fn trace_report(video:&Video,trace:&Value,psnr:f64,audio_rms:f64)->Result<Value>{
    let mut r=Report::default();let items=trace["output"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let calls:Vec<_>=items.iter().filter(|x|x["type"]=="video_read_call"||x["type"]=="video_metadata_call").collect();
    if !calls.iter().any(|x|x["type"]=="video_read_call"){r.unknown("trace","No video read calls to compare.");}
    let tol=video.tick.to_f64().context("invalid time base")?+1e-12;
    for call in calls{
        let Some(id)=call["call_id"].as_str()else{r.unknown("trace","Missing call ID.");continue;};
        let matching:Vec<_>=items.iter().filter(|x|x["call_id"]==id&&(x["type"]=="video_read_call_output"||x["type"]=="video_metadata_call_output")).collect();
        if matching.is_empty(){r.unknown(id,"Hosted result absent.");continue;}
        if matching.len()!=1{r.add(id,"fail","Duplicate tool results.");continue;}
        let response=matching[0];
        if response["type"].as_str()!=Some(format!("{}_output",call["type"].as_str().unwrap()).as_str()){r.add(id,"fail","Mismatched tool result type.");continue;}
        if call["type"]=="video_metadata_call"{compare_metadata(&mut r,&response["output"],&video.metadata,tol);continue;}
        compare(&mut r,id,&response["output"],&video.read(call)?,call,Thresholds{time:tol,psnr,audio_rms});
    }
    Ok(r.result())
}
fn checked(response:reqwest::blocking::Response)->Result<Value>{Ok(response.error_for_status()?.json()?)}
fn capture(video:&Video,question:&str,trace:&str,key:&str)->Result<Value>{
    let client=Client::builder().timeout(Duration::from_secs(1800)).build()?;
    let upload=checked(client.post("https://api.openai.com/v1/files").bearer_auth(key).multipart(multipart::Form::new().text("purpose","user_data").file("file",&video.path)?).send()?)?;
    let file_id=upload["id"].as_str().context("no uploaded file ID")?;
    let result=(||->Result<Value>{
        let data=checked(client.post("https://api.openai.com/v1/responses").bearer_auth(key).json(&json!({"model":env::var("ASTRA_MODEL").unwrap_or_else(|_|"gpt-6.3-astra".into()),"tools":[{"type":"video_read","execution":"server"}],"input":[{"role":"user","content":[{"type":"input_video_reference","execution":"server","file_id":file_id},{"type":"input_text","text":question}]}]})).send()?)?;
        fs::write(trace,serde_json::to_vec_pretty(&data)?)?;Ok(data)
    })();
    if client.delete(format!("https://api.openai.com/v1/files/{file_id}")).bearer_auth(key).timeout(Duration::from_secs(60)).send().and_then(|r|r.error_for_status()).is_err(){eprintln!("Warning: delete uploaded file {file_id} manually.");}
    result
}
pub fn hosted(video:&Video,trace:&str,question:Option<&str>)->Result<Value>{
    let data=if let Some(q)=question{
        match env::var("OPENAI_API_KEY").ok().filter(|x|!x.is_empty()){
            Some(key)=>capture(video,q,trace,&key)?,
            None=>{let mut r=Report::default();r.unknown("hosted.capture","OPENAI_API_KEY not configured; no hosted request sent.");return Ok(r.result());}
        }
    }else{serde_json::from_slice(&fs::read(trace)?)?};
    trace_report(video,&data,40.0,0.0)
}

#[cfg(test)]mod tests{
    use super::*;
    fn status(a:Value,b:Value,mode:&str)->Value{let mut r=Report::default();compare(&mut r,"test",&a,&b,&json!({"modalities":[mode]}),Thresholds{time:1e-6,psnr:40.0,audio_rms:0.0});r.result()["status"].clone()}
    fn frame(rgb:[u8;3],t:f64)->Value{let data=rgb.repeat(64);let im=pixels::Rgb::new(8,8,data).unwrap();json!({"timestamp_seconds":t,"image_url":format!("data:image/jpeg;base64,{}",STANDARD.encode(pixels::jpeg(&im).unwrap()))})}
    fn audio(data:&[i16],start:f64)->Value{let raw:Vec<u8>=data.iter().flat_map(|x|x.to_le_bytes()).collect();json!({"audio":{"start_seconds":start,"audio_url":format!("data:audio/pcm;base64,{}",STANDARD.encode(raw))}})}
    #[test]fn frame_comparator(){
        let a=json!({"frames":[frame([255,0,0],0.0)]});
        assert_eq!(status(a.clone(),a.clone(),"frames"),"pass");
        assert_eq!(status(a.clone(),json!({"frames":[frame([0,0,255],0.0)]}),"frames"),"fail");
        assert_eq!(status(a.clone(),json!({"frames":[frame([255,0,0],1.0)]}),"frames"),"fail");
        assert_eq!(status(a.clone(),json!({"frames":[]}),"frames"),"fail");
        assert_eq!(status(a.clone(),json!({"frames":[{"timestamp_seconds":0}]}),"frames"),"fail");
        assert_eq!(status(json!({"frames":[{"timestamp_seconds":0}]}),a.clone(),"frames"),"inconclusive");
        assert_eq!(status(Value::Null,a,"frames"),"inconclusive");
    }
    #[test]fn raw_pcm_comparator(){
        let a=audio(&[-32768,32767,0,42].repeat(100),0.0);
        assert_eq!(status(a.clone(),a.clone(),"audio"),"pass");
        assert_eq!(status(a.clone(),audio(&[1;400],0.0),"audio"),"fail");
        assert_eq!(status(a.clone(),audio(&[0;401],0.0),"audio"),"fail");
        assert_eq!(status(a.clone(),audio(&[-32768,32767,0,42].repeat(100),0.5),"audio"),"fail");
        assert_eq!(status(audio(&[],0.0),a,"audio"),"inconclusive");
    }
    #[test]fn hosted_raw_pcm_matches_frozen_wav(){
        // Independent deterministic PCM16/WAV fixture; full frozen WAV bytes
        // are checked by SHA-256 in the integration tests.
        let samples:Vec<i16>=(0..12000).map(|i|(((i+3000)*37)%20000-10000) as i16).collect();
        let raw:Vec<u8>=samples.iter().flat_map(|x|x.to_le_bytes()).collect();
        let n=raw.len() as u32;
        let mut wav=Vec::new();
        wav.extend(b"RIFF");wav.extend((36+n).to_le_bytes());wav.extend(b"WAVEfmt ");
        wav.extend(16_u32.to_le_bytes());wav.extend(1_u16.to_le_bytes());wav.extend(1_u16.to_le_bytes());
        wav.extend(24000_u32.to_le_bytes());wav.extend(48000_u32.to_le_bytes());
        wav.extend(2_u16.to_le_bytes());wav.extend(16_u16.to_le_bytes());
        wav.extend(b"data");wav.extend(n.to_le_bytes());wav.extend(raw);
        let a=json!({"audio":{"start_seconds":0.625,"audio_url":format!("data:audio/wav;base64,{}",STANDARD.encode(wav))}});
        let hosted=audio(&samples,0.625);
        assert_eq!(status(hosted,a,"audio"),"pass");
    }
}
