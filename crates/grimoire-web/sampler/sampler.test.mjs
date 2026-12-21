import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import assert from 'node:assert/strict';

const target = process.env.CARGO_TARGET_DIR || 'target';
const binary = await readFile(target + '/wasm32-unknown-unknown/release/grimoire_web_sampler.wasm');
const { instance: { exports: api } } = await WebAssembly.instantiate(binary);

function load(drums) {
  assert.equal(api.init(48000, Number(drums)), 1);
  const pcm = Buffer.alloc(44 + 4096);
  pcm.write('RIFF');
  pcm.writeUInt32LE(pcm.length - 8, 4);
  pcm.write('WAVEfmt ', 8);
  pcm.writeUInt32LE(16, 16);
  pcm.writeUInt16LE(1, 20);
  pcm.writeUInt16LE(1, 22);
  pcm.writeUInt32LE(48000, 24);
  pcm.writeUInt32LE(96000, 28);
  pcm.writeUInt16LE(2, 32);
  pcm.writeUInt16LE(16, 34);
  pcm.write('data', 36);
  pcm.writeUInt32LE(pcm.length-44, 40);
  for (let i = 0; i < 2048; i++) pcm.writeInt16LE(Math.round(Math.sin(i*Math.PI/16)*12000), 44+2*i);
  const address = api.input(pcm.length);
  assert.ok(address);
  new Uint8Array(api.memory.buffer, address, pcm.length).set(pcm);
  assert.equal(api.add_zone(0,60,127),1);
}

function render(key) {
  api.reset();
  assert.equal(api.note_on(7,key,1,0),1);
  const out = [];
  for (let i=0; i<17; i++) {
    const ptr = api.render();
    assert.ok(ptr);
    const block = new Float32Array(api.memory.buffer,ptr,256);
    assert.ok(block.every(Number.isFinite));
    out.push(...block.subarray(0,128));
  }
  return out;
}

test('one-shot WAV produces identical PCM at low and high keys', () => {
  load(true);
  const a = render(36);
  assert.ok(Math.max(...a)>0.1);
  assert.deepEqual(a,render(84));
});

test('pitched WAV doubles fundamental and halves duration at +12', () => {
  load(false);
  const crossings = a => a.slice(1,961).filter((v,i)=>a[i]<=0 && v>0).length;
  const a = render(60);
  const b = render(72);
  assert.ok(Math.abs(crossings(a)-30)<=1);
  assert.ok(Math.abs(crossings(b)-60)<=1);
  assert.ok(Math.max(...a.slice(1300))>0.1);
  assert.ok(b.slice(1300).every(v => v === 0));
});
