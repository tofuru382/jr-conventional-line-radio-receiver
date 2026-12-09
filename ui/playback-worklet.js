// Live-audio output on the audio thread (see TimedRingSink in audio.mjs).
// The page schedules each resampled frame at an absolute output sample, as it
// would start an AudioBufferSourceNode; this processor keeps those samples in
// a ring indexed by that sample time and plays them when the clock reaches
// them. Unscheduled time is silence. The page no longer creates a node per
// 40 ms frame, and playback does not depend on the page's thread at all.
class TimedRing extends AudioWorkletProcessor {
  constructor() {
    super();
    // Four seconds: well over the page's 1.5 s scheduling limit.
    this.size = Math.ceil(sampleRate * 4);
    this.ring = new Float32Array(this.size);
    // Absolute sample just past the last one scheduled.
    this.until = 0;
    this.port.onmessage = ({ data }) => {
      if (data.type === "reset") {
        this.ring.fill(0);
        this.until = 0;
        return;
      }
      if (data.type !== "write") return;
      const { at, samples } = data;
      // Too far ahead for the ring, or already played: nothing to keep.
      const first = Math.max(at, currentFrame);
      const last = Math.min(at + samples.length, currentFrame + this.size);
      for (let frame = first; frame < last; frame++)
        this.ring[frame % this.size] = samples[frame - at];
      this.until = Math.max(this.until, last);
    };
  }

  process(_inputs, outputs) {
    const out = outputs[0][0];
    for (let i = 0; i < out.length; i++) {
      const frame = currentFrame + i;
      if (frame < this.until) {
        const slot = frame % this.size;
        out[i] = this.ring[slot];
        // Played once: the slot comes round again as silence.
        this.ring[slot] = 0;
      } else {
        out[i] = 0;
      }
    }
    return true;
  }
}
registerProcessor("jr-timed-ring", TimedRing);
