// SPDX-License-Identifier: GPL-2.0-or-later
//
// The wasm proof for `vgms-synth-worklet`: loads the compiled cdylib, asserts it
// imports *nothing* (the AudioWorkletGlobalScope offers no libc, so the module
// must be self-contained), then drives the real ABI -- init, load, render -- for
// both engine arms and requires audible output. This is the browser-free half of
// the CI TODO the placeholder crate left ("assert its import section is empty").
//
// Usage: node tools/web/worklet_smoke.mjs <path-to.wasm>
//   default path: target/wasm32-unknown-unknown/release/vgms_synth_worklet.wasm

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const wasmPath =
  process.argv[2] ??
  fileURLToPath(
    new URL(
      '../../target/wasm32-unknown-unknown/release/vgms_synth_worklet.wasm',
      import.meta.url,
    ),
  );
const fixturePath = fileURLToPath(
  new URL('../../tests/lsl3_score_up.vgm', import.meta.url),
);

const moduleBytes = readFileSync(wasmPath);
const wasmModule = new WebAssembly.Module(moduleBytes);

// -- 1. the import section must be empty ---------------------------------------
const imports = WebAssembly.Module.imports(wasmModule);
if (imports.length !== 0) {
  console.log('imports:', JSON.stringify(imports));
  console.log(
    `WORKLET SMOKE FAIL: the module imports ${imports.length} symbol(s); ` +
      'an AudioWorklet module must import nothing.',
  );
  process.exit(1);
}
console.log('imports: [] (import-free, as an AudioWorklet module must be)');

const instance = new WebAssembly.Instance(wasmModule, {});
const ex = instance.exports;

// -- helpers over the module's own linear memory -------------------------------
function copyIn(data) {
  const ptr = ex.vgmsw_alloc(data.length);
  new Uint8Array(ex.memory.buffer).set(data, ptr);
  return ptr;
}

function readError() {
  const len = ex.vgmsw_error_len();
  if (len === 0) return '';
  const ptr = ex.vgmsw_alloc(len);
  ex.vgmsw_error_copy(ptr, len);
  const text = new TextDecoder().decode(
    new Uint8Array(ex.memory.buffer, ptr, len).slice(),
  );
  ex.vgmsw_free(ptr, len);
  return text;
}

// Loads a song and returns the loudest |sample| over `quanta` render calls of
// `frames` each. Uses a DataView so it is agnostic to the buffer's alignment.
function loadAndPeak(name, songBytes, { sampleRate = 48000, frames = 128, quanta } = {}) {
  ex.vgmsw_init();
  const nameBytes = new TextEncoder().encode(name);
  const namePtr = copyIn(nameBytes);
  const songPtr = copyIn(songBytes);
  const code = ex.vgmsw_load(namePtr, nameBytes.length, songPtr, songBytes.length, sampleRate, 0);
  ex.vgmsw_free(namePtr, nameBytes.length);
  ex.vgmsw_free(songPtr, songBytes.length);
  if (code !== 0) {
    throw new Error(`load "${name}" failed (${code}): ${readError()}`);
  }

  const bytesPerBuffer = frames * 4;
  const leftPtr = ex.vgmsw_alloc(bytesPerBuffer);
  const rightPtr = ex.vgmsw_alloc(bytesPerBuffer);
  let peak = 0;
  for (let q = 0; q < quanta; q++) {
    ex.vgmsw_render(leftPtr, rightPtr, frames);
    const view = new DataView(ex.memory.buffer);
    for (let i = 0; i < frames; i++) {
      peak = Math.max(
        peak,
        Math.abs(view.getFloat32(leftPtr + i * 4, true)),
        Math.abs(view.getFloat32(rightPtr + i * 4, true)),
      );
    }
  }
  ex.vgmsw_free(leftPtr, bytesPerBuffer);
  ex.vgmsw_free(rightPtr, bytesPerBuffer);
  return peak;
}

// A bare single-chip SN76489 VGM (mirrors the crate's native test): latch a tone,
// open the volume, wait a second, end. Exercises the generic VgmEngine arm.
function sn76489Vgm() {
  const out = new Uint8Array(0x80 + 10);
  const dv = new DataView(out.buffer);
  out.set(new TextEncoder().encode('Vgm '), 0);
  dv.setUint32(0x08, 0x151, true); // version
  dv.setUint32(0x34, 0x80 - 0x34, true); // data offset (relative)
  dv.setUint32(0x0c, 3_579_545, true); // SN76489 clock
  dv.setUint32(0x18, 44_100, true); // total samples
  out.set([0x50, 0x8e, 0x50, 0x02, 0x50, 0x90, 0x61, 0x44, 0xac, 0x66], 0x80);
  dv.setUint32(0x04, out.length - 4, true); // EOF offset
  return out;
}

// -- 2. both engine arms sound -------------------------------------------------
const oplPeak = loadAndPeak('lsl3_score_up.vgm', readFileSync(fixturePath), { quanta: 375 });
console.log(`OPL engine peak: ${oplPeak.toFixed(4)}`);

const snPeak = loadAndPeak('tone.vgm', sn76489Vgm(), { quanta: 188 });
console.log(`generic engine (SN76489) peak: ${snPeak.toFixed(4)}`);

if (!(oplPeak > 0.01 && snPeak > 0.01)) {
  console.log('WORKLET SMOKE FAIL: an engine arm produced silence');
  process.exit(1);
}

// -- 3. the processor itself: a note keyed by hand ------------------------------
// Everything above drives the module's exports directly. This drives
// `worklet-processor.js` -- the script the browser runs -- with the two globals
// an AudioWorkletGlobalScope gives it stubbed, so its own message handling is
// exercised: the Instruments keyboard's `writeLive` has no other test this side
// of a browser. A silent song is loaded, a note is keyed into it through the
// port, and it must sound, and stop.

// A silent YMF262 VGM, as the keyboard's bed is: OPL3 mode on, then ten seconds
// of nothing.
function bedVgm() {
  const waits = [];
  for (let left = 441_000; left > 0; left -= 65_535) {
    const chunk = Math.min(left, 65_535);
    waits.push(0x61, chunk & 0xff, chunk >> 8);
  }
  const body = [0x5f, 0x05, 0x01, ...waits, 0x66];
  const out = new Uint8Array(0x80 + body.length);
  const dv = new DataView(out.buffer);
  out.set(new TextEncoder().encode('Vgm '), 0);
  dv.setUint32(0x08, 0x151, true); // version
  dv.setUint32(0x34, 0x80 - 0x34, true); // data offset (relative)
  dv.setUint32(0x5c, 14_318_180, true); // YMF262 clock
  dv.setUint32(0x18, 441_000, true); // total samples
  out.set(body, 0x80);
  dv.setUint32(0x04, out.length - 4, true); // EOF offset
  return out;
}

let Processor;
globalThis.AudioWorkletProcessor = class {
  constructor() {
    this.port = { postMessage() {}, onmessage: null };
  }
};
globalThis.registerProcessor = (_name, processorClass) => {
  Processor = processorClass;
};
await import(new URL('../../web/worklet-processor.js', import.meta.url));

const processor = new Processor({
  processorOptions: {
    wasmBytes: moduleBytes,
    songName: 'keyboard.vgm',
    songBytes: bedVgm(),
    sampleRate: 48000,
    resampleMode: 0,
    coreChoices: [],
  },
});
const send = (data) => processor.port.onmessage({ data });
// The loudest sample over `quanta` render quanta, as the browser would pull them.
function processorPeak(quanta) {
  let peak = 0;
  for (let q = 0; q < quanta; q++) {
    const left = new Float32Array(128);
    const right = new Float32Array(128);
    processor.process([], [[left, right]]);
    for (let i = 0; i < 128; i++) {
      peak = Math.max(peak, Math.abs(left[i]), Math.abs(right[i]));
    }
  }
  return peak;
}

// A sustained two-operator voice on the first channel, keyed at concert A: u16
// triples of port, register, value -- what the web audio service posts.
const keyOn = new Uint16Array([
  0, 0x20, 0x21, 0, 0x23, 0x21, // sustain, multiplier 1
  0, 0x40, 0x10, 0, 0x43, 0x00, // levels
  0, 0x60, 0xf0, 0, 0x63, 0xf0, // attack 15
  0, 0x80, 0x77, 0, 0x83, 0x7f, // carrier release 15
  0, 0xc0, 0x38, // both outputs, feedback 4
  0, 0xa0, 0x44, 0, 0xb0, 0x32, // F-number 580, block 4, key on
]);
const keyOff = new Uint16Array([0, 0xb0, 0x12]);
const note = (writes) => send({ cmd: 'writeLive', slug: 'ymf262', instance: 0, writes });

// Keyed while paused, a note is dropped rather than owed: it must not sound
// when playback starts.
note(keyOn);
send({ cmd: 'play' });
const bedPeak = processorPeak(100);
console.log(`processor, bed alone: ${bedPeak.toFixed(4)}`);

note(keyOn);
const heldPeak = processorPeak(100);
console.log(`processor, note keyed live: ${heldPeak.toFixed(4)}`);

note(keyOff);
processorPeak(200);
const releasedPeak = processorPeak(50);
console.log(`processor, note let go: ${releasedPeak.toFixed(4)}`);

if (bedPeak < 0.0001 && heldPeak > 0.01 && releasedPeak < 0.001) {
  console.log('WORKLET SMOKE PASS');
} else {
  console.log(
    'WORKLET SMOKE FAIL: a note keyed through the processor must be silent ' +
      'while paused, sound while held, and stop when let go',
  );
  process.exit(1);
}
