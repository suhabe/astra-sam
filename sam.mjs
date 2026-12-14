import OpenAI from 'openai';
import { parseVideoStream, recordsOfKind, decodeMaskToRaster, decodeMaskToRLE } from '@meta-sam/parser';

const [fileId, prompt, direction] = process.argv.slice(2);
const client = new OpenAI({baseURL: 'https://api.meta.ai/v1', apiKey: process.env.MODEL_API_KEY});
const events = await client.responses.create({
  model: 'sam-3.1', stream: true, store: false,
  metadata: {mask_encoding: 'lossless', include_confidence: 'true',
    ...(prompt.startsWith('<') ? {propagation_direction: direction} : {})},
  input: [{type: 'message', role: 'user', content: [
    {type: 'input_text', text: prompt},
    {type: 'input_video', file_id: fileId}
  ]}]
});
const result = await parseVideoStream(events).finalResult;
if (result.outcome.status !== 'completed' || result.diagnostics.length) {
  throw new Error(JSON.stringify({outcome: result.outcome, diagnostics: result.diagnostics}));
}
const key = r => String(r.frame.frameIndex) + ':' + String(r.objectId);
const masks = new Map(recordsOfKind(result.records, 'mask').map(r => [key(r), r.mask]));
const records = recordsOfKind(result.records, 'box').map(b => {
  const mask = masks.get(key(b));
  if (!mask) throw new Error('Missing mask: ' + key(b));
  const raster = decodeMaskToRaster(mask);
  const rle = decodeMaskToRLE(mask);
  return {frame: b.frame.frameIndex, object_id: String(b.objectId),
    bbox_ltrb: [b.left, b.top, b.right, b.bottom], confidence: b.confidence ?? null,
    mask_foreground_pixels: raster.reduce((n, v) => n + v, 0),
    mask_rle: {size: Array.from(rle.size), counts: rle.counts}};
});
records.sort((a, b) => a.frame - b.frame || a.object_id.localeCompare(b.object_id));
process.stdout.write(JSON.stringify(records));
