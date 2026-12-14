// Reproducible recipes for a bounded validation corpus. Only synthetic media,
// no private uploads. Each produced byte stream is hashed and kept with results.
import {mkdirSync, readFileSync, writeFileSync, existsSync} from 'node:fs';
import {resolve,join} from 'node:path';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
export const groups={
  codecs:['h264-aac','hevc10-aac','vp9-opus','av1-aac','mpeg4-mp3'],
  timing:['ntsc-stereo','vfr','high-rate','rotated-sar','silent','offset'],
  audio:['prores-pcm','ffv1-flac','delayed','gapped','multiple-audio']
};
const source=new URL('./assets/hosted_fixture.mp4',import.meta.url).pathname;
const common=['-v','error','-nostdin','-y','-threads','2','-filter_threads','1'];
function ff(args){execFileSync('ffmpeg',[...common,...args],{stdio:['ignore','ignore','pipe'],timeout:120000});}
const enc=['-c:v','libx264','-threads:v','2','-pix_fmt','yuv420p','-preset','fast'];
const aac=['-c:a','aac'];
const map=['-map','0:v:0','-map','0:a:0'];
function recipe(id,out){
  let args,extension;
  const base=['-i',source];
  switch(id){
    case 'h264-aac':return source;
    case 'hevc10-aac':extension='mp4';args=[...base,...map,'-c:v','libx265','-pix_fmt','yuv420p10le','-preset','ultrafast','-x265-params','pools=1:frame-threads=1:log-level=error','-tag:v','hvc1',...aac,'-ar','44100','-ac','2'];break;
    case 'vp9-opus':extension='webm';args=[...base,...map,'-c:v','libvpx-vp9','-threads:v','2','-deadline','realtime','-cpu-used','6','-c:a','libopus','-ar','48000'];break;
    case 'av1-aac':extension='mp4';args=[...base,...map,'-c:v','libaom-av1','-threads:v','2','-cpu-used','8','-crf','35','-b:v','0',...aac];break;
    case 'mpeg4-mp3':extension='avi';args=[...base,...map,'-c:v','mpeg4','-q:v','3','-c:a','libmp3lame','-ar','44100'];break;
    case 'ntsc-stereo':extension='mp4';args=[...base,...map,'-vf','fps=30000/1001','-af','pan=stereo|c0=c0|c1=0.5*c0',...enc,...aac,'-ar','48000'];break;
    case 'vfr':extension='mp4';args=[...base,...map,'-vf',"select='not(mod(n,3))+eq(mod(n,7),1)'",'-fps_mode','vfr',...enc,...aac];break;
    case 'high-rate':extension='mp4';args=[...base,...map,'-vf','fps=60',...enc,...aac];break;
    case 'rotated-sar':extension='mp4';args=['-display_rotation','90',...base,...map,'-vf','setsar=3/2',...enc,...aac];break;
    case 'silent':extension='mp4';args=[...base,'-map','0:v:0','-c:v','copy','-an'];break;
    case 'offset':extension='mp4';args=[...base,...map,'-c','copy','-output_ts_offset','2'];break;
    case 'prores-pcm':extension='mov';args=[...base,...map,'-c:v','prores_ks','-threads:v','2','-profile:v','2','-pix_fmt','yuv422p10le','-c:a','pcm_s16le','-ar','44100','-ac','2'];break;
    case 'ffv1-flac':extension='mkv';args=[...base,...map,'-c:v','ffv1','-c:a','flac','-ar','48000'];break;
    case 'delayed':extension='mp4';args=[...base,'-itsoffset','0.375','-i',source,'-map','0:v:0','-map','1:a:0','-c:v','copy',...aac,'-t','3'];break;
    case 'gapped':extension='mkv';args=[...base,...map,'-c:v','ffv1','-af',"asetnsamples=n=240:p=0,aselect='lt(t,0.7)+gte(t,1.1)'",'-c:a','pcm_s16le'];break;
    case 'multiple-audio':extension='mp4';args=[...base,'-f','lavfi','-i','sine=frequency=880:sample_rate=48000:duration=3','-map','0:v:0','-map','0:a:0','-map','1:a:0','-c:v','copy',...aac,'-disposition:a:0','0','-disposition:a:1','default','-t','3'];break;
    default:throw Error('Unknown fixture '+id);
  }
  const file=join(out,id+'.'+extension);
  ff([...args,file]);
  return file;
}
export function corpus(group,out){
  mkdirSync(out,{recursive:true});
  return groups[group].map(id=>{
    try{
      const path=recipe(id,out);
      const probe=JSON.parse(execFileSync('ffprobe',['-v','error','-show_format','-show_streams','-of','json',path],{encoding:'utf8'}));
      const sha256=createHash('sha256').update(readFileSync(path)).digest('hex');
      const streams=probe.streams.map(s=>({codec:s.codec_name,type:s.codec_type,pixel_format:s.pix_fmt,sample_rate:s.sample_rate,channels:s.channels,time_base:s.time_base,avg_frame_rate:s.avg_frame_rate,disposition:s.disposition,start_time:s.start_time,side_data:s.side_data_list,sar:s.sample_aspect_ratio}));
      return {id,path,sha256,streams,duration:probe.format.duration,origin:probe.format.start_time};
    }catch(e){return {id,error:String(e.message).slice(0,400)};}
  });
}
// Ground truth masks are generated independently of either model, as
// visible red-ball pixels, including partial and full occlusion.
export function trackingFixture(out,id,occlusion){
  mkdirSync(out,{recursive:true});
  const W=240,H=180,N=36,FPS=12,R=18;
  const raw=Buffer.alloc(W*H*3*N), truth=[];
  for(let i=0;i<N;i++){
    const cx=40+4*i,cy=90+Math.round(8*Math.sin(i/7));
    const mask=Buffer.alloc(W*H);
    let l=W,t=H,r=-1,b=-1,area=0;
    for(let y=0;y<H;y++)for(let x=0;x<W;x++){
      const j=(y*W+x),p=(i*W*H+j)*3;
      let c=[37+((x+y)%13),57+((x+y)%13),76+((x+y)%13)];
      const dx=x-cx,dy=y-cy,d=dx*dx+dy*dy;
      if(d<=R*R){const light=Math.max(0,35-Math.floor(Math.sqrt((dx+7)**2+(dy+7)**2)));c=[210+light,29+light,26+light];mask[j]=1;}
      if(occlusion && x>=105&&x<145&&y>=52&&y<130){c=[118,119,113];mask[j]=0;}
      if(mask[j]){l=Math.min(l,x);t=Math.min(t,y);r=Math.max(r,x+1);b=Math.max(b,y+1);area++;}
      raw.set(c,p);
    }
    truth.push({frame:i,bbox:area?[l,t,r,b]:null,area,mask:mask.toString('base64')});
  }
  const input=join(out,id+'.rgb'),path=join(out,id+'.mp4');
  writeFileSync(input,raw);
  ff(['-f','rawvideo','-pix_fmt','rgb24','-s',W+'x'+H,'-r',String(FPS),'-i',input,...enc,'-crf','15','-an',path]);
  const gt={id,path,width:W,height:H,fps:FPS,truth,sha256:createHash('sha256').update(readFileSync(path)).digest('hex')};
  writeFileSync(join(out,id+'-truth.json'),JSON.stringify(gt));
  return gt;
}
