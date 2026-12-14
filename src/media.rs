//! Local implementation of the native video_read media contract.
//! FFmpeg handles demux/decode/resampling; Rust handles all orchestration,
//! timestamps, selection, image transforms, and audio alignment.
use anyhow::{ensure,Context,Result};
use base64::{engine::general_purpose::STANDARD,Engine};
use num_bigint::BigInt;
use num_rational::BigRational as Rat;
use num_traits::{ToPrimitive,Zero};
use serde_json::{json,Value};
use std::{io::{BufRead,BufReader,Read,Seek,SeekFrom},path::Path,process::{Child,Command,Stdio}};
use crate::pixels::{self,Rgb,Filter,MAX_PIXELS};
use image::ImageEncoder;

pub const MAX_INLINE:usize=512*1024*1024-1;
const MAX_MEDIA:usize=50*1024*1024;
const MAX_FRAMES:usize=16_384;
const RATE:i64=24_000;
const TOO_LARGE:&str="This read would exceed the inline media limit. Try a shorter interval or smaller frames.";
const DECODE:&str="The decoder could not read this interval.";

fn integer(i:i64)->Rat {Rat::from_integer(i.into())}
fn ratio(s:&str)->Result<Rat> {
    if let Some((a,b))=s.split_once('/').or_else(||s.split_once(':')) {
        let a:BigInt=a.parse()?;let b:BigInt=b.parse()?;
        ensure!(!b.is_zero(),"zero denominator");return Ok(Rat::new(a,b));
    }
    let (m,exp)=match s.find(|c: char| c=='e'||c=='E') {
        Some(i)=>(&s[..i],s[i+1..].parse::<i32>()?),None=>(s,0),
    };
    let negative=m.starts_with('-');let unsigned=m.trim_start_matches(|c: char| c=='-'||c=='+');
    let (whole,frac)=unsigned.split_once('.').unwrap_or((unsigned,""));
    let mut n:BigInt=format!("{whole}{frac}").parse()?;
    if negative {n=-n;}
    let places=i32::try_from(frac.len())?.checked_sub(exp).context("decimal exponent")?;
    ensure!(places.unsigned_abs()<=400,"decimal exponent out of range");
    let power=BigInt::from(10).pow(places.unsigned_abs());
    Ok(if places>=0 {Rat::new(n,power)} else {Rat::from_integer(n*power)})
}
fn as_float(r:&Rat)->Result<f64>{r.to_f64().filter(|x|x.is_finite()).context("invalid timestamp")}
fn str_value(v:&Value)->Result<&str>{v.as_str().context("expected string")}
fn float_value(v:&Value)->Result<f64>{v.as_f64().filter(|x|x.is_finite()).context("expected finite number")}
fn dim(v:&Value)->Result<usize>{Ok(v.as_u64().context("expected nonnegative integer")?.try_into()?)}
fn probe(path:&str,args:&[&str])->Result<Value>{
    let out=Command::new("ffprobe").args(["-v","error","-protocol_whitelist","file,pipe","-of","json"]).args(args).arg(path).output()?;
    ensure!(out.status.success(),"ffprobe failed: {}",String::from_utf8_lossy(&out.stderr));
    Ok(serde_json::from_slice(&out.stdout)?)
}
fn data_url(mime:&str,bytes:&[u8])->String{format!("data:{mime};base64,{}",STANDARD.encode(bytes))}
fn default_stream<'a>(streams:&[&'a Value])->Option<&'a Value>{streams.iter().copied().find(|s|s["disposition"]["default"].as_i64()==Some(1)).or_else(||streams.first().copied())}
fn round_ratio(r:&Rat)->Result<usize>{
    ensure!(r>=&integer(0),"negative dimension");
    let q=r.numer()/r.denom();let rem=r.numer()%r.denom();let twice=rem*BigInt::from(2);
    let add=twice>*r.denom()||(twice==*r.denom() && (&q%BigInt::from(2))!=BigInt::from(0));
    (q+BigInt::from(if add {1}else{0})).to_usize().context("dimension overflow")
}

/// The production profile is calibrated against real hosted video_read output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaProfile {
    HostedCalibrated,
    PythonReference,
}

pub struct Video{
    pub path:String,pub metadata:Value,pub timestamps:Vec<f64>,
    pub tick:Rat,
    stamps:Vec<Rat>,origin:Rat,duration:f64,
    video_index:usize,audio_index:Option<usize>,
    coded:(usize,usize),unrotated:(usize,usize),rotation:i64,variable_size:bool,
    profile: MediaProfile,
}
impl Video{
    /// Production reader: lossless RGB PNG, FFmpeg bicubic scaling.
    pub fn open(path:String)->Result<Self>{
        Self::open_with_profile(path, MediaProfile::HostedCalibrated)
    }
    /// Preserve the original published-client-style pipeline for ablation and
    /// the immutable JPEG/WAV reference regression suite.
    pub fn open_reference(path:String)->Result<Self>{
        Self::open_with_profile(path, MediaProfile::PythonReference)
    }
    pub fn open_with_profile(path:String,profile:MediaProfile)->Result<Self>{
        let path=Path::new(&path).canonicalize()?;
        ensure!(path.is_file(),"Choose an existing local video file.");
        let path=path.to_str().context("non-UTF8 source path")?.to_owned();
        let p=probe(&path,&["-show_streams","-show_format"])?;
        let streams=p["streams"].as_array().context("no streams")?;
        let videos:Vec<_>=streams.iter().filter(|s|s["codec_type"]=="video"&&s["disposition"]["attached_pic"].as_i64()!=Some(1)).collect();
        let audios:Vec<_>=streams.iter().filter(|s|s["codec_type"]=="audio").collect();
        let v=default_stream(&videos).context("The file has no video stream.")?;
        let a=default_stream(&audios);
        let tick=ratio(str_value(&v["time_base"])?)?;ensure!(tick>integer(0),"invalid time base");
        let origin=ratio(p["format"]["start_time"].as_str().unwrap_or("0"))?;
        let mut duration=p["format"]["duration"].as_str().unwrap_or("0").parse::<f64>().unwrap_or(0.0);
        if duration==0.0 {if let Some(ts)=v["duration_ts"].as_i64(){duration=as_float(&(integer(ts)*&tick))?;}}
        let rate=["avg_frame_rate","r_frame_rate"].iter().filter_map(|k|v[*k].as_str()).filter_map(|s|ratio(s).ok()).find(|x|x>&integer(0)).context("The file needs a measurable frame rate.")?;
        ensure!(duration.is_finite()&&duration>0.0,"The file needs a duration.");
        let video_index=dim(&v["index"])?;
        let audio_index=a.map(|x|dim(&x["index"])).transpose()?;
        let f=probe(&path,&["-select_streams",&video_index.to_string(),"-show_frames","-show_entries","frame=pts,best_effort_timestamp,width,height"])?;
        let frames=f["frames"].as_array().filter(|x|!x.is_empty()).context("The file has no decodable video frames.")?;
        let stamps=frames.iter().map(|f|Ok(integer(f["pts"].as_i64().context("The decoder could not identify the source timestamp.")?)*&tick-&origin)).collect::<Result<Vec<_>>>()?;
        let timestamps=stamps.iter().map(as_float).collect::<Result<Vec<_>>>()?;
        let coded=(dim(&frames[0]["width"])?,dim(&frames[0]["height"])?);
        ensure!(coded.0>0&&coded.1>0&&coded.0<=MAX_PIXELS/coded.1,"invalid source dimensions");
        let variable_size=frames.iter().any(|f|f["width"].as_u64()!=Some(coded.0 as u64)||f["height"].as_u64()!=Some(coded.1 as u64));
        let rotation=v["side_data_list"].as_array().into_iter().flatten().find_map(|s|s["rotation"].as_i64()).unwrap_or(0).rem_euclid(360);
        ensure!([0,90,180,270].contains(&rotation),"Only right-angle display rotations are supported.");
        let sar=match v["sample_aspect_ratio"].as_str().unwrap_or("1:1"){"N/A"|"0:1"|"0:0"=>integer(1),s=>ratio(s)?};
        let unrotated=(round_ratio(&(integer(coded.0 as i64)*sar))?.max(1),coded.1);
        ensure!(unrotated.0<=MAX_PIXELS/unrotated.1,"display dimensions too large");
        let (width,height)=if rotation%180==0{unrotated}else{(unrotated.1,unrotated.0)};
        let metadata=json!({"duration_seconds":duration,"width":width,"height":height,"source_fps":as_float(&rate)?,"has_audio":!audios.is_empty()});
        Ok(Self{path,metadata,timestamps,tick,stamps,origin,duration,video_index,audio_index,coded,unrotated,rotation,variable_size,profile})
    }
    fn ffmpeg()->Command{let mut c=Command::new("ffmpeg");c.args(["-hide_banner","-nostdin","-protocol_whitelist","file,pipe"]);c}
    pub fn read(&self,call:&Value)->Result<Value>{Ok(self.read_with_budget(call,MAX_INLINE))}
    pub fn read_with_budget(&self,call:&Value,remaining:usize)->Value{
        self.read_inner(call,remaining).unwrap_or_else(|e|{
            // Only explicit diagnostic messages may be sent back to the model.
            let msg=e.downcast_ref::<Diagnostic>().map(|x|x.0).unwrap_or(DECODE);
            json!(msg)
        })
    }
    fn read_inner(&self,call:&Value,mut remaining:usize)->Result<Value>{
        let (start,end)=match (float_value(&call["start_seconds"]),float_value(&call["end_seconds"])) {(Ok(a),Ok(b))=>(a,b.min(self.duration)),_=>return diagnostic("Specify a finite start and end time.")};
        if !(start>=0.0&&start<end){return diagnostic("Choose a nonempty interval inside the video.");}
        let modes=call["modalities"].as_array().filter(|x|!x.is_empty()).ok_or(Diagnostic("Invalid modalities or frame options."))?;
        let frames=modes.iter().any(|m|m=="frames");let audio=modes.iter().any(|m|m=="audio");
        if modes.iter().any(|m|m!="frames"&&m!="audio")||frames==call["frames"].is_null(){return diagnostic("Invalid modalities or frame options.");}
        let mut output=json!({});
        if frames {output["frames"]=json!(self.frames(start,end,&call["frames"],&mut remaining)?);}
        if let Some(index)=self.audio_index.filter(|_|audio){output["audio"]=json!({"start_seconds":start,"audio_url":self.audio(start,end,index,remaining)?});}
        if output.as_object().unwrap().is_empty(){return diagnostic("This video has no audio track.");}
        Ok(output)
    }
    fn frames(&self,start:f64,end:f64,options:&Value,remaining:&mut usize)->Result<Vec<Value>>{
        let fps=float_value(&options["fps"]).map_err(|_|Diagnostic("Choose a positive frame rate."))?;
        if fps<=0.0{return diagnostic("Choose a positive frame rate.");}
        let (width,height)=(dim(&self.metadata["width"])?,dim(&self.metadata["height"])?);
        let crop=&options["crop"];
        let (x,y,w,h)=if crop.is_null(){(0,0,width,height)}else{
            let parse=||->Result<_>{Ok((dim(&crop["x"])?,dim(&crop["y"])?,dim(&crop["width"])?,dim(&crop["height"])?))};
            parse().map_err(|_|Diagnostic("Choose a crop inside the display dimensions."))?
        };
        if w==0||h==0||x>width||y>height||w>width-x||h>height-y{return diagnostic("Choose a crop inside the display dimensions.");}
        let size=&options["size"];
        let (ow,oh)=if size.is_null(){(w,h)}else{(dim(&size["width"]).map_err(|_|Diagnostic("Choose positive frame dimensions."))?,dim(&size["height"]).map_err(|_|Diagnostic("Choose positive frame dimensions."))?)};
        if ow==0||oh==0{return diagnostic("Choose positive frame dimensions.");}
        if ow>MAX_PIXELS/oh{return diagnostic("The requested dimensions exceed Pillow's image safety limit.");}
        if ow>65_500||oh>65_500{return diagnostic(DECODE);}
        let selected=match self.profile {
            MediaProfile::HostedCalibrated=>choose_hosted_frames(&self.stamps,start,end,fps,&self.tick)?,
            MediaProfile::PythonReference=>choose_frames(&self.stamps,start,end,fps,&self.tick)?,
        };
        if selected.len()>MAX_FRAMES{return diagnostic("The read exceeds 16,384 frames. Try a shorter interval or lower frame rate.");}
        if selected.is_empty(){return diagnostic("No frame falls inside this interval. Try a wider interval.");}
        if self.variable_size{return diagnostic("This FFmpeg backend does not support a changing coded frame size.");}
        let last=selected.last().unwrap().0;
        let err=tempfile::tempfile()?;
        let mut cmd=Self::ffmpeg();
        cmd.args(["-v","error","-noautorotate","-i",&self.path,"-map",&format!("0:{}",self.video_index),"-an","-sn","-dn"]);
        let calibrated=self.profile==MediaProfile::HostedCalibrated;
        // Frame identities and reported grid timestamps have already been
        // selected. FFmpeg's spatial filters preserve source frame ordering.
        let (fw,fh)=if calibrated {
            let mut filters:Vec<String>=Vec::new();
            // For display-coordinate crops, rotation, or non-square pixels,
            // first convert to RGB so crop boundaries never round to chroma
            // subsampling units. For uncropped square-pixel sources, keep
            // the direct native-format -> scaled RGB path observed in the
            // hosted trace.
            if !crop.is_null() || self.unrotated!=self.coded || self.rotation!=0 {
                filters.push("format=rgb24".into());
                if self.unrotated!=self.coded {
                    filters.push(format!("scale={}:{}:flags=bilinear",self.unrotated.0,self.unrotated.1));
                }
                match self.rotation {
                    0=>{},
                    90=>filters.push("transpose=cclock".into()),
                    180=>{filters.push("hflip".into());filters.push("vflip".into());},
                    270=>filters.push("transpose=clock".into()),
                    _=>return diagnostic(DECODE),
                }
                if !crop.is_null(){
                    filters.push(format!("crop={w}:{h}:{x}:{y}:exact=1"));
                }
            }
            // Retain scale even for identity size: this is the calibrated
            // FFmpeg filter sequence used in the independent trace replay.
            filters.push(format!("scale={ow}:{oh}:flags=bicubic"));
            filters.push("format=rgb24".into());
            cmd.args(["-vf",&filters.join(",")]);
            (ow,oh)
        } else {self.coded};
        cmd.args(["-fps_mode","passthrough","-frames:v",&(last+1).to_string(),"-threads","1","-c:v","rawvideo","-pix_fmt","rgb24","-f","rawvideo","pipe:1"]).stdout(Stdio::piped()).stderr(Stdio::from(err));
        let mut child=KillChild(cmd.spawn()?);
        let mut stdout=child.0.stdout.take().context("missing decoder pipe")?;
        let nbytes=fw*fh*3;
        let mut raw=vec![0;nbytes];let mut result=Vec::with_capacity(selected.len());let mut iter=selected.into_iter().peekable();
        for i in 0..=last{
            stdout.read_exact(&mut raw)?;
            if iter.peek().map(|x|x.0)!=Some(i){continue;}
            let (_,stamp)=iter.next().unwrap();
            let (mime,encoded)=if calibrated {
                // Lossless encoding: the decoded RGB bytes, not the PNG
                // compression level, define visual parity.
                let mut png=Vec::new();
                image::codecs::png::PngEncoder::new(&mut png).write_image(
                    &raw,ow.try_into()?,oh.try_into()?,image::ExtendedColorType::Rgb8)?;
                ("image/png",png)
            } else {
                let im=Rgb::new(self.coded.0,self.coded.1,raw.clone())?.resize(self.unrotated.0,self.unrotated.1,Filter::Bilinear)?.rotate(self.rotation)?.crop(x,y,w,h)?.resize(ow,oh,Filter::Lanczos)?;
                ("image/jpeg",pixels::jpeg(&im)?)
            };
            if encoded.len()>MAX_MEDIA{return diagnostic("An image exceeds 50 MiB. Try smaller frames.");}
            let data=data_url(mime,&encoded);
            *remaining=remaining.checked_sub(data.len()).ok_or(Diagnostic(TOO_LARGE))?;
            result.push(json!({"timestamp_seconds":stamp,"image_url":data}));
        }
        // Drain any trailing output; on early error the guard kills the child.
        std::io::copy(&mut stdout,&mut std::io::sink())?;drop(stdout);
        ensure!(child.0.wait()?.success(),DECODE);
        Ok(result)
    }
    fn audio(&self,start:f64,end:f64,index:usize,remaining:usize)->Result<String>{
        let n=((end-start)*RATE as f64).round_ties_even();
        if n<300.0{return diagnostic("Request at least 12.5 milliseconds of audio.");}
        if !n.is_finite()||n>MAX_MEDIA as f64{return diagnostic(TOO_LARGE);}
        let samples=n as usize;
        let url_len="data:audio/wav;base64,".len()+4*(44+2*samples).div_ceil(3);
        if url_len>remaining.min(MAX_MEDIA){return diagnostic(TOO_LARGE);}
        let mut pcm=tempfile::tempfile()?;let mut log=tempfile::tempfile()?;
        let status=Self::ffmpeg().args(["-loglevel","info","-nostats","-copyts","-i",&self.path,"-map",&format!("0:{index}"),"-vn","-sn","-dn","-af","aresample=24000:osf=s16:ochl=mono,ashowinfo","-c:a","pcm_s16le","-f","s16le","pipe:1"]).stdout(Stdio::from(pcm.try_clone()?)).stderr(Stdio::from(log.try_clone()?)).status()?;
        ensure!(status.success(),DECODE);
        pcm.seek(SeekFrom::Start(0))?;log.seek(SeekFrom::Start(0))?;
        let mut output=vec![0;samples*2];let mut written=0_i64;
        for line in BufReader::new(log).lines(){
            let line=line?;if !line.contains("ashowinfo"){continue;}
            let field=|prefix:&str|line.split_whitespace().find_map(|s|s.strip_prefix(prefix)).and_then(|x|x.parse::<i64>().ok());
            let (Some(pts),Some(count))=(field("pts:"),field("nb_samples:")) else{continue;};
            ensure!((0..=10_000_000).contains(&count),"invalid PCM packet size");
            let mut chunk=vec![0;count as usize*2];pcm.read_exact(&mut chunk)?;
            let stamp=as_float(&(Rat::new(pts.into(),RATE.into())-&self.origin))?;
            let offset=((stamp-start)*RATE as f64).round_ties_even() as i64;
            let lo=written.max(offset).max(0);let hi=(samples as i64).min(offset.saturating_add(count));
            if hi>lo{output[lo as usize*2..hi as usize*2].copy_from_slice(&chunk[(lo-offset) as usize*2..(hi-offset) as usize*2]);written=hi;}
        }
        if pcm.read(&mut [0])?!=0{return diagnostic("Audio timestamp accounting failed.");}
        Ok(data_url("audio/wav",&wav(&output)))
    }
}
#[derive(Debug)]struct Diagnostic(&'static str);
impl std::fmt::Display for Diagnostic{fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{f.write_str(self.0)}}
impl std::error::Error for Diagnostic{}
fn diagnostic<T>(s:&'static str)->Result<T>{Err(Diagnostic(s).into())}
struct KillChild(Child);
impl Drop for KillChild{fn drop(&mut self){let _=self.0.kill();let _=self.0.wait();}}

/// Inferred from actual hosted reads, including 5 FPS and 6 FPS requests
/// against a 24 FPS H.264 source. The requested time grid and source PTS
/// are distinct: hold the most recent eligible source frame on each grid
/// point instead of selecting the next frame. The first grid point is
/// clamped to the first source frame in the interval if necessary.
///
/// Exact rational arithmetic and a half source-tick boundary tolerance
/// avoid accumulated floating-point drift. For oversampling or VFR gaps,
/// retain the existing no-duplicate policy (not yet independently verified
/// against hosted behavior). Jump directly to the next possible grid point
/// to avoid a loop proportional to a potentially enormous requested FPS.
fn choose_hosted_frames(stamps:&[Rat],start:f64,end:f64,fps:f64,tick:&Rat)->Result<Vec<(usize,f64)>>{
    let begin=ratio(&start.to_string())?;
    let stop=ratio(&end.to_string())?;
    let rate=ratio(&fps.to_string())?;
    ensure!(rate>integer(0)&&tick>&integer(0),"invalid fps/time base");
    let half=tick/integer(2);
    let mut eligible:Vec<(usize,&Rat)>=Vec::new();
    for (i,stamp) in stamps.iter().enumerate(){
        if stamp+&half<begin || as_float(stamp)?>=end {continue;}
        if eligible.last().is_some_and(|&(_,last)|stamp<=last){continue;}
        eligible.push((i,stamp));
    }
    if eligible.is_empty(){return Ok(Vec::new());}
    let mut selected=Vec::new();
    let mut pos=0usize;
    let mut index=BigInt::zero();
    loop {
        let target=&begin+Rat::from_integer(index.clone())/&rate;
        if target>=stop {break;}
        // First sample may be earlier than the first available source frame.
        // For subsequent samples, advance up to the last frame at/before
        // the target (within half of the source's timestamp tick).
        while pos+1<eligible.len() && eligible[pos+1].1<=&(&target+&half){
            pos+=1;
        }
        let (source_index,source_pts)=eligible[pos];
        let stamp=if source_pts>&target{source_pts}else{&target};
        let t=as_float(stamp)?;
        if t>=end{break;}
        selected.push((source_index,t));
        if selected.len()>MAX_FRAMES || pos+1==eligible.len(){break;}
        // Earliest grid position at which the next distinct source frame
        // can be selected. Never repeat an already emitted source frame.
        let next_pts=eligible[pos+1].1;
        let next_grid=((next_pts-&half-&begin)*&rate).ceil().to_integer();
        index=(index+BigInt::from(1)).max(next_grid);
        pos+=1;
    }
    Ok(selected)
}

fn choose_frames(stamps:&[Rat],start:f64,end:f64,fps:f64,tick:&Rat)->Result<Vec<(usize,f64)>>{
    let begin=ratio(&start.to_string())?;let stop=ratio(&end.to_string())?;let rate=ratio(&fps.to_string())?;
    ensure!(rate>integer(0),"invalid fps");
    let mut index=BigInt::zero();let mut previous:Option<&Rat>=None;let half=tick/integer(2);let mut selected=Vec::new();
    for (i,stamp) in stamps.iter().enumerate(){
        let target=&begin+Rat::from_integer(index.clone())/&rate;
        let t=as_float(stamp)?;
        if target>=stop||t>=end{break;}
        if t<start||previous.is_some_and(|p|stamp<=p)||stamp+&half<target{continue;}
        selected.push((i,t));if selected.len()>MAX_FRAMES{break;}
        previous=Some(stamp);
        let elapsed=(stamp-&begin)*&rate;
        // floor, including the possible sub-tick negative elapsed value.
        let next=elapsed.floor().to_integer()+BigInt::from(1);
        index=(index+BigInt::from(1)).max(next);
    }
    Ok(selected)
}
fn wav(pcm:&[u8])->Vec<u8>{
    let n=pcm.len() as u32;let mut v:Vec<u8>=Vec::with_capacity(pcm.len()+44);
    v.extend(b"RIFF");v.extend((36+n).to_le_bytes());v.extend(b"WAVEfmt ");v.extend(16_u32.to_le_bytes());v.extend(1_u16.to_le_bytes());v.extend(1_u16.to_le_bytes());v.extend((RATE as u32).to_le_bytes());v.extend((2*RATE as u32).to_le_bytes());v.extend(2_u16.to_le_bytes());v.extend(16_u16.to_le_bytes());v.extend(b"data");v.extend(n.to_le_bytes());v.extend(pcm);v
}
#[cfg(test)]mod tests{
    use super::*;
    #[test]fn half_tick(){let pts=[0,333,667,1000].map(|p|Rat::new(p.into(),1000.into()));let selected=choose_frames(&pts,0.,1.1,3.,&Rat::new(1.into(),1000.into())).unwrap();assert_eq!(selected.iter().map(|x|x.0).collect::<Vec<_>>(),vec![0,1,2,3]);}
    #[test]fn exact_decimals(){assert_eq!(ratio("1e-3").unwrap(),Rat::new(1.into(),1000.into()));assert_eq!(ratio("-0.125").unwrap(),Rat::new((-1).into(),8.into()));assert_eq!(round_ratio(&ratio("2.5").unwrap()).unwrap(),2);assert_eq!(round_ratio(&ratio("3.5").unwrap()).unwrap(),4);}
}


#[cfg(test)]
mod hosted_sampling_tests{
    use super::*;

    #[test]
    fn captured_five_fps_grid(){
        let pts:Vec<_>=(0..72).map(|i|Rat::new(BigInt::from(i),BigInt::from(24))).collect();
        let tick=Rat::new(1.into(),12288.into());
        let got=choose_hosted_frames(&pts,2.,3.,5.,&tick).unwrap();
        assert_eq!(got.iter().map(|x|x.0).collect::<Vec<_>>(),vec![48,52,57,62,67]);
        for ((_,t),e) in got.iter().zip([2.,2.2,2.4,2.6,2.8]){
            assert!((t-e).abs()<1e-12);
        }
    }
    #[test]
    fn captured_unaligned_six_fps_grid(){
        let pts:Vec<_>=(0..72).map(|i|Rat::new(BigInt::from(i),BigInt::from(24))).collect();
        let tick=Rat::new(1.into(),12288.into());
        let got=choose_hosted_frames(&pts,1.4,1.9,6.,&tick).unwrap();
        assert_eq!(got.iter().map(|x|x.0).collect::<Vec<_>>(),vec![34,37,41]);
        for ((_,t),e) in got.iter().zip([1.4166829427083332,1.5666666666666667,1.7333333333333332]){
            assert!((t-e).abs()<=as_float(&tick).unwrap());
        }
    }
    #[test]
    fn sparse_source_high_rate_does_not_duplicate_or_walk_grid(){
        let pts=[0,1,5,7].map(|i|Rat::new(BigInt::from(i),4.into()));
        let tick=Rat::new(1.into(),10000.into());
        let got=choose_hosted_frames(&pts,0.,2.,1e12,&tick).unwrap();
        assert_eq!(got.iter().map(|x|x.0).collect::<Vec<_>>(),vec![0,1,2,3]);
        assert!(got.windows(2).all(|w|w[0].1<w[1].1));
        assert!(choose_hosted_frames(&pts,0.01,0.02,4.,&tick).unwrap().is_empty());
    }
}
