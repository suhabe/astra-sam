// Validation runner. The production media path and hosted comparator are Rust;
// Node only generates synthetic test inputs, schedules CLI cases and scores
// independently generated ground truth. No credentials in artifacts.
import {mkdirSync, readFileSync, writeFileSync, existsSync, appendFileSync} from 'node:fs';
import {resolve,join} from 'node:path';
import {spawnSync} from 'node:child_process';
import {corpus,groups,trackingFixture} from './broad-fixtures.mjs';
const [group='codecs',binary='target/debug/astra-sam',root='validation-results']=process.argv.slice(2);
const bin=resolve(binary),out=resolve(root,group);
mkdirSync(out,{recursive:true});
function invoke(args,env={},timeout=240000){
  const start=performance.now();
  const p=spawnSync(bin,args,{encoding:'utf8',env:{...process.env,...env},timeout,maxBuffer:256*1024*1024});
  const elapsed_ms=Math.round(performance.now()-start);
  let data=null;try{data=JSON.parse(p.stdout||'');}catch{}
  // Error strings are used only to diagnose the test, never to claim parity.
  const error=p.error?.code||((p.status!==0&&!data)?String(p.stderr||'').slice(-1000):null);
  return {status:p.status,elapsed_ms,data,error,stdout:p.stdout||'',stderr:p.stderr||''};
}
function save(name,x){writeFileSync(join(out,name),JSON.stringify(x,null,2));}
function test(ok,message){if(!ok)throw Error(message);}
function png(url){
  test(typeof url==='string'&&url.startsWith('data:image/png;base64,'),'not an inline PNG');
  const b=Buffer.from(url.split(',')[1],'base64');
  test(b.length>=24&&b.subarray(0,8).equals(Buffer.from([137,80,78,71,13,10,26,10])),'invalid PNG');
  return [b.readUInt32BE(16),b.readUInt32BE(20)];
}
function pcm(url){
  test(typeof url==='string'&&url.startsWith('data:audio/wav;base64,'),'not an inline WAV');
  const b=Buffer.from(url.split(',')[1],'base64');
  test(b.length>=44&&b.toString('ascii',0,4)==='RIFF'&&b.toString('ascii',8,16)==='WAVEfmt '&&b.readUInt16LE(20)===1&&b.readUInt16LE(22)===1&&b.readUInt32LE(24)===24000&&b.readUInt16LE(34)===16&&b.toString('ascii',36,40)==='data','invalid WAV format');
  test(b.readUInt32LE(4)+8===b.length&&b.readUInt32LE(40)===b.length-44,'invalid WAV length');
  return b.subarray(44);
}
const video=(s,e,fps,opts={})=>({start_seconds:s,end_seconds:e,modalities:['frames'],frames:{fps,...opts}});
const audio=(s,e)=>({start_seconds:s,end_seconds:e,modalities:['audio']});
function schedule(meta){
  const d=meta.duration_seconds,end=Math.min(2,d);
  test(end>1,'fixture too short');
  const frame=[
    video(0,end,5,{size:{width:160,height:120}}),
    video(.137,Math.min(1.137,end),6.5,{crop:{x:3,y:5,width:Math.min(101,meta.width-3),height:Math.min(79,meta.height-5)},size:{width:144,height:112}}),
    video(.75,Math.min(1.25,end),Math.max(1,Math.min(90,meta.source_fps*1.25)),{size:{width:96,height:72}})
  ];
  // A 1.0 s interval, plus a fractional, overlapping 0.25 s interval.
  if(meta.has_audio)frame.push(audio(0,1),audio(.137,.387));
  return frame;
}
function coverage(trace,planned){
  const items=trace?.output||[];
  const calls=items.filter(x=>x.type==='video_read_call');
  const match=(a,b)=>{
    if(Math.abs(a.start_seconds-b.start_seconds)>1e-6||Math.abs(a.end_seconds-b.end_seconds)>1e-6)return false;
    if(!a.modalities.every(m=>b.modalities?.includes(m)))return false;
    if(a.frames){
      if(Math.abs(a.frames.fps-b.frames?.fps)>1e-6||!Number.isFinite(b.frames?.fps))return false;
      for(const k of ['crop','size'])if(a.frames[k]&&Object.entries(a.frames[k]).some(([key,value])=>b.frames?.[k]?.[key]!==value))return false;
    }
    return true;
  };
  const rows=planned.map(p=>{
    const matches=calls.filter(c=>match(p,c));
    const output=matches.some(c=>items.some(x=>x.type==='video_read_call_output'&&x.call_id===c.call_id&&typeof x.output==='object'&&x.output!==null&&p.modalities.every(m=>m==='frames'?x.output.frames?.length>0:!!x.output.audio?.audio_url)));
    return {planned:p,observed:matches.length,covered:output};
  });
  return {planned:rows.length,covered:rows.filter(x=>x.covered).length,calls:calls.map(c=>({id:c.call_id,start:c.start_seconds,end:c.end_seconds,modalities:c.modalities,frames:c.frames})),rows};
}
function localCase(file){
  const m=invoke(['--metadata',file.path],{},60000);
  test(m.status===0&&m.data?.metadata,'metadata: '+(m.error||m.stderr));
  const meta=m.data.metadata,planned=schedule(meta),checks=[],audioResults=[];
  for(const p of planned){
    const a=invoke(['--media-read',file.path,JSON.stringify(p)],{},60000);
    try{
      test(a.status===0&&typeof a.data==='object'&&a.data!==null,'reader: '+String(a.data??a.error));
      if(p.frames){
        const fs=a.data.frames;
        test(Array.isArray(fs)&&fs.length>0,'missing frames');
        let last=-1;
        for(const f of fs){
          test(f.timestamp_seconds>=p.start_seconds-1e-8&&f.timestamp_seconds<p.end_seconds&&f.timestamp_seconds>last,'invalid timestamp order/range');
          last=f.timestamp_seconds;
          const [w,h]=png(f.image_url);test(w===p.frames.size.width&&h===p.frames.size.height,'wrong output size');
        }
      }else{
        const b=pcm(a.data.audio?.audio_url);
        test(Math.abs(a.data.audio.start_seconds-p.start_seconds)<=1e-12,'wrong audio start');
        test(b.length===2*Math.round((p.end_seconds-p.start_seconds)*24000),'wrong PCM count');
        audioResults.push(b);
      }
      const b=invoke(['--media-read',file.path,JSON.stringify(p)],{},60000);
      test(b.status===0&&JSON.stringify(a.data)===JSON.stringify(b.data),'nondeterministic local read');
      checks.push({status:'pass',request:p,elapsed_ms:a.elapsed_ms,frames:a.data.frames?.length});
    }catch(e){checks.push({status:'fail',request:p,detail:e.message});}
  }
  if(audioResults.length===2){
    const offset=Math.round(.137*24000)*2;
    const ok=audioResults[0].subarray(offset,offset+audioResults[1].length).equals(audioResults[1]);
    checks.push({status:ok?'pass':'fail',detail:'overlapping local PCM timeline equality'});
  }
  return {meta,planned,checks,status:checks.every(x=>x.status==='pass')?'pass':'fail'};
}
function hostedCase(file,planned){
  if(!process.env.OPENAI_API_KEY)return {status:'blocked',reason:'OPENAI_API_KEY absent'};
  const tracePath=join(out,file.id+'-hosted-trace.json');
  // Requests are explicit and coverage is independently verified. A model
  // that chooses a different set of reads must not produce a full pass.
  const question='Perform each of these exact video_read calls separately before answering, preserving start/end, modalities, fps, crop and size. Do not replace the requested calls with a summary read. List the requested media observations briefly. Calls: '+JSON.stringify(planned);
  const r=invoke(['--hosted',file.path,tracePath,question]);
  if(!r.data||!existsSync(tracePath))return {status:'inconclusive',elapsed_ms:r.elapsed_ms,reason:r.error||'no hosted report/trace'};
  const trace=JSON.parse(readFileSync(tracePath,'utf8'));
  const cov=coverage(trace,planned);
  // All original strict thresholds are retained in Rust. Additionally count
  // exact pixels, maximum temporal error and PCM RMS per actual read.
  const checks=r.data.checks||[];
  const failures=checks.filter(x=>x.status!=='pass');
  const status=r.data.status==='fail'?'fail':r.data.status==='pass'&&cov.covered===cov.planned?'pass':'inconclusive';
  save(file.id+'-hosted-report.json',r.data);
  return {status,elapsed_ms:r.elapsed_ms,strict_report:r.data.status,counts:r.data.counts,coverage:cov,usage:trace.usage,exact_rgb:checks.filter(c=>c.check.endsWith('.pixels')&&c.detail.includes('exact=true')).length,pixel_checks:checks.filter(c=>c.check.endsWith('.pixels')).length,failures};
}
function iou(a,b){
  if(!a||!b)return 0;
  const i=Math.max(0,Math.min(a[2],b[2])-Math.max(a[0],b[0]))*Math.max(0,Math.min(a[3],b[3])-Math.max(a[1],b[1]));
  const u=(a[2]-a[0])*(a[3]-a[1])+(b[2]-b[0])*(b[3]-b[1])-i;
  return u>0?i/u:0;
}
// COCO compressed counts, signed 5-bit varints and second-order deltas.
// Compare in column-major order against independently generated row-major GT.
function maskIoU(rle,gt,W,H){
  test(Array.isArray(rle?.size)&&rle.size[0]===H&&rle.size[1]===W,'wrong mask dimensions');
  const s=rle.counts, runs=[];
  if(Array.isArray(s))runs.push(...s);
  else{
    test(typeof s==='string','missing COCO counts');
    let p=0;
    while(p<s.length){
      let x=0,k=0,c;
      do{test(p<s.length&&k<30,'invalid COCO varint');c=s.charCodeAt(p++)-48;test(c>=0&&c<=63,'invalid COCO character');x|=(c&31)<<k;k+=5;}while(c&32);
      if(c&16)x|=(-1)<<k;
      if(runs.length>2)x+=runs[runs.length-2];
      runs.push(x);
    }
  }
  const mask=Buffer.from(gt.mask,'base64');let pos=0,intersection=0,area=0;
  for(let i=0;i<runs.length;i++){
    const n=runs[i];test(Number.isSafeInteger(n)&&n>=0&&pos+n<=W*H,'invalid mask run');
    if(i%2){area+=n;for(let j=pos;j<pos+n;j++)intersection+=mask[(j%H)*W+Math.floor(j/H)];}
    pos+=n;
  }
  test(pos===W*H,'incomplete mask');
  return (gt.area+area-intersection)>0?intersection/(gt.area+area-intersection):1;
}
function trackScore(records,gt){
  test(Array.isArray(records),'missing SAM records');
  for(const r of records)test(Number.isInteger(r.frame)&&r.frame>=0&&r.frame<gt.truth.length&&Array.isArray(r.bbox_ltrb)&&r.bbox_ltrb.length===4&&r.bbox_ltrb.every(Number.isFinite)&&r.bbox_ltrb[0]>=0&&r.bbox_ltrb[1]>=0&&r.bbox_ltrb[2]<=gt.width&&r.bbox_ltrb[3]<=gt.height&&r.bbox_ltrb[2]>=r.bbox_ltrb[0]&&r.bbox_ltrb[3]>=r.bbox_ltrb[1],'invalid SAM record or frame coordinate');
  let visible=0,matched=0,box=0,mask=0,switches=0,extras=0,occluded=0,occluded_fp=0,previous=null;
  const frames=[];
  for(const g of gt.truth){
    const rs=records.filter(r=>r.frame===g.frame);
    if(!g.bbox){occluded++;occluded_fp+=rs.length;continue;}
    visible++;
    rs.sort((a,b)=>iou(b.bbox_ltrb,g.bbox)-iou(a.bbox_ltrb,g.bbox));
    const best=rs[0],v=best?iou(best.bbox_ltrb,g.bbox):0;
    const m=best?maskIoU(best.mask_rle,g,gt.width,gt.height):0;
    if(v>=.5){matched++;if(previous!==null&&previous!==best.object_id)switches++;previous=best.object_id;}
    box+=v;mask+=m;extras+=Math.max(0,rs.length-(v>=.5?1:0));
    frames.push({frame:g.frame,box_iou:v,mask_iou:m,track_id:best?.object_id??null});
  }
  const result={visible_frames:visible,matched_frames:matched,recall:matched/visible,mean_box_iou:box/visible,mean_mask_iou:mask/visible,id_switches:switches,extra_detections:extras,fully_occluded_frames:occluded,occluded_detections:occluded_fp,frames};
  // Predeclared benchmark gate, not a claim of SOTA on natural videos.
  result.status=result.recall>=.9&&result.mean_mask_iou>=.75&&switches===0?'pass':'fail';
  return result;
}
function answerScore(text,gt){
  let x;try{x=JSON.parse(text.trim().replace(/^```(?:json)?\s*/,'').replace(/\s*```$/,''));}catch{return {status:'fail',reason:'answer not valid JSON'};}
  const first=gt.truth[0].bbox,last=gt.truth.at(-1).bbox;
  const center=b=>[(b[0]+b[2]-1)/2,(b[1]+b[3]-1)/2];
  const expected=[center(first),center(last)];
  const actual=[x.first_center,x.last_center];
  if(!actual.every(a=>Array.isArray(a)&&a.length===2&&a.every(Number.isFinite)))return {status:'fail',reason:'invalid coordinates',answer:x};
  const errors=actual.map((p,i)=>Math.hypot(p[0]-expected[i][0],p[1]-expected[i][1]));
  return {status:x.direction==='right'&&errors.every(e=>e<=12)?'pass':'fail',answer:x,expected,endpoint_errors_px:errors};
}
function agent(gt,enabled,question){
  if(!process.env.OPENAI_API_KEY)return {status:'blocked',reason:'OPENAI_API_KEY absent'};
  if(enabled&&!process.env.MODEL_API_KEY)return {status:'blocked',reason:'MODEL_API_KEY absent'};
  const tag=gt.id+(enabled?'-sam':'-client');
  const tracePath=join(out,tag+'-events.jsonl');writeFileSync(tracePath,'');
  const r=invoke([gt.path,question],{SAM_ENABLED:enabled?'1':'0',ASTRA_VALIDATION_TRACE:tracePath,ASTRA_MAX_TOOL_ROUNDS:'20'},360000);
  const events=readFileSync(tracePath,'utf8').split('\n').filter(Boolean).map(x=>JSON.parse(x));
  const sam=events.filter(x=>x.kind==='sam'),reads=events.filter(x=>x.kind==='video_read');
  const answer=answerScore(r.stdout,gt);
  const usage=events.filter(x=>x.kind==='response').reduce((sum,e)=>{for(const k of ['input_tokens','output_tokens','total_tokens'])sum[k]+=(e.usage?.[k]||0);return sum;},{input_tokens:0,output_tokens:0,total_tokens:0});
  const verified=reads.some(x=>x.ok)&&(!enabled||sam.some(x=>x.ok&&x.record_count>0))&&!sam.some(x=>!x.ok);
  return {status:r.status===0&&verified&&answer.status==='pass'?'pass':'fail',elapsed_ms:r.elapsed_ms,answer,successful_video_reads:reads.filter(x=>x.ok).length,successful_sam_calls:sam.filter(x=>x.ok).length,sam_calls:sam.length,usage,reason:r.status===0?(!verified?'required real tool execution not demonstrated':null):r.error||'agent exit '+r.status};
}
function samSuite(){
  // Evaluate two trajectories; same question and thresholds for both arms.
  const results=[];
  for(const id of ['moving-ball','occluded-ball']){
    const gt=trackingFixture(out,id,id==='occluded-ball');
    const question='Track the red ball. Use video_read to inspect the first and final source frames. If segment_video is available, use it on the red ball and obtain tracking boxes. Return only JSON: {"first_center":[x,y],"last_center":[x,y],"direction":"left" or "right"}. Coordinates are in original 240x180 pixels, first frame at 0 and last at 35/12 seconds; no prose.';
    const direct=process.env.MODEL_API_KEY?invoke(['--sam-track',gt.path,'red ball'],{},240000):null;
    let tracking;
    if(!direct)tracking={status:'blocked',reason:'MODEL_API_KEY absent'};
    else if(direct.status!==0||!direct.data)tracking={status:'fail',reason:direct.error||'SAM command failed',elapsed_ms:direct.elapsed_ms};
    else{
      save(id+'-sam-tracks.json',direct.data);
      try{tracking={...trackScore(direct.data.result.records,gt),elapsed_ms:direct.elapsed_ms};}catch(e){tracking={status:'fail',reason:e.message};}
    }
    const baseline=agent(gt,false,question);
    const augmented=agent(gt,true,question);
    const row={id,sha256:gt.sha256,tracking,baseline,augmented};
    results.push(row);save('summary.json',{group,results});
    console.log('SAM_CASE '+JSON.stringify({id,tracking:{...tracking,frames:undefined},baseline,augmented}));
  }
  return results;
}
if(group==='sam'){
  const results=samSuite();
  if(results.some(x=>[x.tracking,x.baseline,x.augmented].some(v=>v.status!=='pass')))process.exitCode=1;
}else{
  test(Object.hasOwn(groups,group),'unknown group');
  const cases=corpus(group,out),results=[];
  save('manifest.json',cases);
  for(const file of cases){
    let row;
    if(file.error)row={id:file.id,local:{status:'fail',reason:file.error},hosted:{status:'inconclusive',reason:'fixture generation failed'}};
    else{
      let local;
      try{local=localCase(file);}catch(e){local={status:'fail',reason:e.message};}
      // Even if local structural checks fail, attempt hosted comparison with
      // a bounded fallback request to diagnose the actual difference.
      let hosted;
      try{hosted=hostedCase(file,local.planned||[video(0,1,5,{size:{width:160,height:120}})]);}catch(e){hosted={status:'inconclusive',reason:e.message};}
      row={id:file.id,sha256:file.sha256,streams:file.streams,local,hosted};
    }
    results.push(row);
    save('summary.json',{group,results});
    console.log('MEDIA_CASE '+JSON.stringify({id:row.id,local:row.local.status,local_checks:row.local.checks?.length,local_failures:row.local.checks?.filter(c=>c.status==='fail'),local_reason:row.local.reason,hosted:row.hosted.status,strict:row.hosted.strict_report,counts:row.hosted.counts,coverage:row.hosted.coverage?{covered:row.hosted.coverage.covered,planned:row.hosted.coverage.planned}:null,exact_rgb:row.hosted.exact_rgb,pixel_checks:row.hosted.pixel_checks,reason:row.hosted.reason,failures:row.hosted.failures?.slice(0,12),elapsed_ms:row.hosted.elapsed_ms}));
  }
  if(results.some(r=>r.local.status!=='pass'||r.hosted.status!=='pass'))process.exitCode=1;
}
