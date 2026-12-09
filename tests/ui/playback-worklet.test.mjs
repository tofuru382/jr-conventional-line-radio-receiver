import { test } from "node:test";
import assert from "node:assert/strict";

// A stand-in for AudioWorkletGlobalScope, enough to run the processor.
let Processor;
globalThis.sampleRate = 48000;
globalThis.currentFrame = 0;
globalThis.AudioWorkletProcessor = class {
  constructor() {
    this.port = { onmessage: null };
  }
};
globalThis.registerProcessor = (_name, processor) => {
  Processor = processor;
};
await import("../../ui/playback-worklet.js");

function render(ring, from, count = 128) {
  globalThis.currentFrame = from;
  const out = new Float32Array(count);
  ring.process([], [[out]]);
  return out;
}

test("scheduled samples play at their output sample and leave silence around them", () => {
  const ring = new Processor();
  ring.port.onmessage({ data: { type: "write", at: 200, samples: Float32Array.of(0.1, 0.2, 0.3) } });
  const first = render(ring, 128);
  assert.deepEqual(Array.from(first.slice(70, 76)), [0, 0, 0.1, 0.2, 0.3, 0].map(Math.fround));
  // Played once: the same slots are silent when the ring comes round.
  assert.ok(render(ring, 128 + ring.size).every((v) => v === 0));
});

test("a reset drops what was queued; late and far samples are not kept", () => {
  const ring = new Processor();
  ring.port.onmessage({ data: { type: "write", at: 1000, samples: new Float32Array(64).fill(0.5) } });
  ring.port.onmessage({ data: { type: "reset" } });
  assert.ok(render(ring, 1000).every((v) => v === 0));
  globalThis.currentFrame = 5000;
  // Half already in the past: only the rest plays.
  ring.port.onmessage({ data: { type: "write", at: 4990, samples: new Float32Array(20).fill(0.25) } });
  const out = render(ring, 5000);
  assert.deepEqual(Array.from(out.slice(0, 11)), [...Array(10).fill(0.25), 0]);
  // Beyond the ring: dropped rather than wrapped onto earlier time.
  ring.port.onmessage({ data: { type: "write", at: 5000 + ring.size, samples: Float32Array.of(1) } });
  assert.ok(render(ring, 5128).every((v) => v === 0));
});
