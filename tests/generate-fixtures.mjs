// Deterministic synthetic media. No external assets or Python.
import {mkdirSync, mkdtempSync, writeFileSync, rmSync, readFileSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {execFileSync} from 'node:child_process';
const root = resolve(process.argv[2] ?? '.');
const out = join(root, 'tests', 'fixtures');
mkdirSync(out, {recursive: true});
const tmp = mkdtempSync(join(tmpdir(), 'astra-fixtures-'));
const ff = (...args) => execFileSync('ffmpeg', ['-v','error','-y',...args], {stdio:'inherit'});
const p = name => join(out,name);
try {
  for (let i=0; i<8; i++) {
    const rgb = Buffer.alloc(64*48*3);
    for (let y=0;y<48;y++) for(let x=0;x<64;x++) {
      const j=(y*64+x)*3;
      rgb[j]=(x*3+i*37)%256;
      rgb[j+1]=(y*5+i*19)%256;
      rgb[j+2]=(x+y+i*53)%256;
    }
    writeFileSync(join(tmp,i+'.ppm'),Buffer.concat([Buffer.from('P6\n64 48\n255\n'),rgb]));
  }
  const input = join(tmp,'%d.ppm');
  ff('-framerate','4','-i',input,'-c:v','png','-pix_fmt','rgb24',p('cfr.mov'));
  ff('-framerate','4','-i',input,'-vf','setsar=3/2','-c:v','png','-pix_fmt','rgb24',p('sar.mov'));
  ff('-display_rotation','90','-i',p('sar.mov'),'-c','copy',p('rot.mov'));
  ff('-i',p('cfr.mov'),'-vf',"select='eq(n,0)+eq(n,1)+eq(n,3)+eq(n,6)+eq(n,7)'",'-fps_mode','passthrough','-c:v','png','-pix_fmt','rgb24',p('vfr.mov'));
  const wav=Buffer.alloc(44+48000);
  wav.write('RIFF',0); wav.writeUInt32LE(wav.length-8,4); wav.write('WAVEfmt ',8);
  wav.writeUInt32LE(16,16); wav.writeUInt16LE(1,20); wav.writeUInt16LE(1,22);
  wav.writeUInt32LE(24000,24); wav.writeUInt32LE(48000,28); wav.writeUInt16LE(2,32); wav.writeUInt16LE(16,34);
  wav.write('data',36); wav.writeUInt32LE(48000,40);
  for(let i=0;i<24000;i++) wav.writeInt16LE((i*37)%20000-10000,44+i*2);
  const signal=join(tmp,'signal.wav'); writeFileSync(signal,wav);
  ff('-i',p('cfr.mov'),'-itsoffset','0.5','-i',signal,'-map','0:v:0','-map','1:a:0','-c:v','copy','-c:a','pcm_s16le',p('delayed.mov'));
  ff('-i',p('cfr.mov'),'-i',signal,'-map','0:v:0','-map','1:a:0','-c:v','ffv1','-af',"asetnsamples=n=240:p=0,aselect='lt(t,0.3)+gte(t,0.5)'",'-c:a','pcm_s16le',p('gap.mkv'));
  // Use the original compressed calibration input, not a new lossy encode.
  const frozen=readFileSync(new URL('./assets/hosted_fixture.mp4',import.meta.url));
  const sha=createHash('sha256').update(frozen).digest('hex');
  if(sha!=='8f83bc33bce52c472492756d3722af04eb4a9e6982cd4bc66b9e9d720d9ddd52')
    throw new Error('Frozen H.264/AAC source SHA-256 mismatch: '+sha);
  writeFileSync(join(root,'hosted_fixture.mp4'),frozen);
} finally {rmSync(tmp,{recursive:true,force:true});}
