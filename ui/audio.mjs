const SAMPLE_RATE = 8000;
const FRAME_SECONDS = 320 / SAMPLE_RATE;
// Cover the delayed arrival of the first frames (synthesis lookahead, IPC
// and a delayed poll) when the first input burst arrives. Subsequent frames stay on
// the same audio timeline.
const BUFFER_SECONDS = 0.44;
const MAX_GAP_SECONDS = 1;
// Leave room for the initial lead, a half-second TCP burst, polling jitter,
// and gradual clock correction without prematurely dropping valid PCM.
const MAX_BUFFER_SECONDS = 1.5;

// Automatic level control for live playback (mirrors native_audio::leveler in
// src-tauri): raises quiet speakers toward a common loudness and leaves loud
// ones alone. The speaker's level is that of their louder speech over the
// last 1.5 s (the fifth of it that is loudest, so a short click or burst does
// not count), so the gain holds through a sentence instead of rising in every
// gap, and follows a new, quieter speaker within 1.5 s. Only what stays well
// below the speaker for more than 160 ms (noise or voices in the background
// between phrases, not quiet syllables) is turned down, by at most 6 dB.
// Radio transmissions are short and each may be another speaker, so speech
// after a pause is measured afresh. Recordings are not affected.
const BLOCK = 160; // 20 ms
const TARGET = 0.17; // the speaker's level after leveling, about −15 dBFS
const GATE = 0.01; // about −40 dBFS: silence, hiss or murmur between words below
const MAX_GAIN = 2.8; // +9 dB: a distant speaker comes up, codec artefacts stay soft
const MIN_GAIN = 0.5;
const RISE = 0.5; // per block: turn down, and turn up at the start of speech
const UP = 0.25; // per speech block: turn up
const WINDOW_BLOCKS = 75; // the speaker's level: the last 1.5 s…
const LOUDEST = 0.2; // …the loudest fifth of its speech blocks (at least 3)
const SPEECH = 0.316; // within 10 dB of the speaker's level: speech
const EXPAND = 0.1; // 20 dB below the speaker…
const HOLD_BLOCKS = 8; // …for more than 160 ms: background,
const DEPTH = 0.5; // turned down by at most 6 dB,
const CLOSE = 0.15; // over about 130 ms, and back up at once.
const PAUSE_BLOCKS = 30; // 0.6 s without speech: next speech is new
const PAUSE_SECONDS = (PAUSE_BLOCKS * BLOCK) / SAMPLE_RATE;
const FRESH_BLOCKS = 10; // re-measure it quickly for 200 ms
function softLimit(x) {
  const y = x / 32767;
  const limited = y / Math.pow(1 + y ** 4, 0.25);
  return Math.max(-32768, Math.min(32767, Math.round(limited * 32767)));
}
export class Leveler {
  recent = [];
  level = TARGET;
  gain = 1;
  expand = 1;
  below = 0;
  quiet = PAUSE_BLOCKS;
  fresh = 0;
  /**
   * The next speech is another transmission (a channel switch, or no audio
   * for a while: frames that never came are a pause too, though no quiet
   * block was seen), measured afresh from unity gain.
   */
  pause() {
    this.quiet = PAUSE_BLOCKS;
  }
  /** Returns a new Int16-range array; the input is not modified. */
  process(pcm) {
    const out = Array.from(pcm);
    for (let start = 0; start < out.length; start += BLOCK) {
      const end = Math.min(out.length, start + BLOCK);
      let sum = 0;
      for (let i = start; i < end; i++) sum += (out[i] / 32768) ** 2;
      const rms = Math.sqrt(sum / (end - start));
      const voiced = rms > GATE;
      if (voiced) {
        if (this.quiet >= PAUSE_BLOCKS) {
          // New speech after a pause: start from unity gain (the change
          // happens in silence) and measure the speaker afresh.
          this.fresh = FRESH_BLOCKS;
          this.gain = 1;
          this.expand = 1;
          this.below = 0;
          this.recent = [];
        }
        this.quiet = 0;
      } else this.quiet++;
      this.recent.push(voiced ? rms : 0);
      if (this.recent.length > WINDOW_BLOCKS) this.recent.shift();
      const speaking = this.recent.filter((v) => v > 0).sort((a, b) => b - a);
      if (speaking.length > 0) {
        const k = Math.max(3, Math.ceil(speaking.length * LOUDEST));
        this.level = speaking[Math.min(k, speaking.length) - 1];
      }
      const speech = voiced && (this.fresh > 0 || rms > this.level * SPEECH);
      const wanted = Math.min(
        MAX_GAIN,
        Math.max(MIN_GAIN, TARGET / Math.max(this.level, GATE)),
      );
      // Turn down fast, turn up only while the speaker speaks.
      const next =
        wanted < this.gain
          ? this.gain + (wanted - this.gain) * RISE
          : speech
            ? this.gain + (wanted - this.gain) * (this.fresh > 0 ? RISE : UP)
            : this.gain;
      if (voiced && this.fresh > 0) this.fresh--;
      // Background: well below the speaker for a while, within a transmission.
      const low = rms < this.level * EXPAND && this.quiet < PAUSE_BLOCKS;
      this.below = low ? this.below + 1 : 0;
      const open =
        this.below > HOLD_BLOCKS
          ? Math.min(1, Math.max(DEPTH, rms / (this.level * EXPAND)))
          : 1;
      const expand =
        open > this.expand ? open : this.expand + (open - this.expand) * CLOSE;
      const n = end - start;
      const step = (next - this.gain) / n;
      const expandStep = (expand - this.expand) / n;
      for (let i = start; i < end; i++) {
        const k = i - start + 1;
        out[i] = softLimit(
          out[i] * (this.gain + step * k) * (this.expand + expandStep * k),
        );
      }
      this.gain = next;
      this.expand = expand;
    }
    return out;
  }
}

// Band-limited resampling from 8 kHz to the output rate (the same 64-tap
// Blackman-windowed sinc as native_audio::Resampler: flat to about 3.4 kHz,
// images above 4 kHz 60 dB or more down). Linear interpolation took 4.2 dB
// off 3 kHz and 5.9 dB off 3.5 kHz, and left the images at 4.2–5 kHz only
// 9–13 dB down: muffled and gritty. The output runs HALF input samples
// (4 ms) behind; history and the fractional position carry across PCM frames
// so 40 ms boundaries never restart it, and the rate may change between
// frames (clock correction).
const HALF = 32;
const TAPS = HALF * 2;
const PHASES = 1024;
const KERNELS = (() => {
  const cutoff = 0.92;
  const kernels = [];
  for (let p = 0; p <= PHASES; p++) {
    const fraction = p / PHASES;
    const taps = new Float64Array(TAPS);
    let dc = 0;
    for (let k = 0; k < TAPS; k++) {
      // Tap k weighs input sample (position − HALF + 1 + k).
      const x = fraction + HALF - 1 - k;
      if (Math.abs(x) >= HALF) continue;
      const t = Math.PI * cutoff * x;
      const sinc = t === 0 ? 1 : Math.sin(t) / t;
      const angle = (Math.PI * x) / HALF;
      const window = 0.42 + 0.5 * Math.cos(angle) + 0.08 * Math.cos(2 * angle);
      taps[k] = cutoff * sinc * window;
      dc += taps[k];
    }
    kernels.push(Float32Array.from(taps, v => v / dc));
  }
  return kernels;
})();
// Input kept from earlier frames: enough for the delayed output's taps.
const HISTORY = TAPS - 1;

class PcmResampler {
  constructor(outputRate) {
    this.outputRate = outputRate;
    this.input = new Float32Array(HISTORY);
    this.reset();
  }

  /** Forgets earlier input (a discontinuity): the next starts from silence. */
  reset() {
    this.position = 0;
    this.history = new Float32Array(HISTORY);
  }

  length(inputLength, rate) {
    const step = (SAMPLE_RATE * rate) / this.outputRate;
    return Math.max(0, Math.ceil((inputLength - this.position) / step - 1e-9));
  }

  write(pcm, rate, output) {
    const step = (SAMPLE_RATE * rate) / this.outputRate;
    if (this.input.length !== HISTORY + pcm.length) {
      this.input = new Float32Array(HISTORY + pcm.length);
    }
    const x = this.input;
    x.set(this.history);
    for (let i = 0; i < pcm.length; i++) x[HISTORY + i] = pcm[i] / 32768;
    for (let i = 0; i < output.length; i++) {
      // Input position (in x) of this output, HALF samples behind.
      const position = this.position + i * step + HISTORY - HALF;
      const index = Math.floor(position);
      const taps = KERNELS[Math.round((position - index) * PHASES)];
      const first = index + 1 - HALF;
      let sum = 0;
      for (let k = 0; k < TAPS; k++) sum += x[first + k] * taps[k];
      output[i] = sum;
    }
    this.position += output.length * step - pcm.length;
    if (Math.abs(this.position) < 1e-9) this.position = 0;
    this.history = x.slice(x.length - HISTORY);
  }
}

// Second-order section (RBJ cookbook), direct form I: "high"/"low" pass, or
// "highshelf"/"lowshelf" by `gainDb` (shelf slope 1).
class Biquad {
  constructor(kind, frequency, rate, q = Math.SQRT1_2, gainDb = 0) {
    const w = (2 * Math.PI * frequency) / rate;
    const cos = Math.cos(w);
    if (kind === "highshelf" || kind === "lowshelf") {
      const A = 10 ** (gainDb / 40);
      const alpha = (Math.sin(w) / 2) * Math.SQRT2;
      const root = 2 * Math.sqrt(A) * alpha;
      const sign = kind === "highshelf" ? 1 : -1;
      const b = [
        A * (A + 1 + sign * (A - 1) * cos + root),
        -2 * sign * A * (A - 1 + sign * (A + 1) * cos),
        A * (A + 1 + sign * (A - 1) * cos - root),
      ];
      const a0 = A + 1 - sign * (A - 1) * cos + root;
      this.b = b.map((v) => v / a0);
      this.a = [
        (2 * sign * (A - 1 - sign * (A + 1) * cos)) / a0,
        (A + 1 - sign * (A - 1) * cos - root) / a0,
      ];
      this.reset();
      return;
    }
    const alpha = Math.sin(w) / (2 * q);
    const b =
      kind === "high"
        ? [(1 + cos) / 2, -(1 + cos), (1 + cos) / 2]
        : [(1 - cos) / 2, 1 - cos, (1 - cos) / 2];
    const a0 = 1 + alpha;
    this.b = b.map((v) => v / a0);
    this.a = [(-2 * cos) / a0, (1 - alpha) / a0];
    this.reset();
  }
  reset() {
    this.x1 = this.x2 = this.y1 = this.y2 = 0;
  }
  step(x) {
    const y =
      this.b[0] * x + this.b[1] * this.x1 + this.b[2] * this.x2 - this.a[0] * this.y1 - this.a[1] * this.y2;
    this.x2 = this.x1;
    this.x1 = x;
    this.y2 = this.y1;
    this.y1 = y;
    return y;
  }
}

// Training-free bandwidth extension for live playback (opt-in): the radio's
// speech stops at about 3.8 kHz. A full-wave rectifier makes harmonics of
// what is there (of the voice's pitch in vowels, noise in fricatives); the
// 4.2–7 kHz part of them is added back about 20 dB below the top of the
// received band (2.5–3.8 kHz), following its level every 10 ms. It adds air
// rather than words: what it adds was not sent, so it stays faint.
// Works on the output-rate samples after resampling; needs 16 kHz or more.
export class BandwidthExtender {
  constructor(rate) {
    this.rate = rate;
    this.block = Math.round(rate / 100);
    this.ratio = 0.2;
    this.high = [new Biquad("high", 4200, rate), new Biquad("high", 4200, rate)];
    this.top = new Biquad("low", Math.min(7000, rate * 0.45), rate);
    this.edge = [new Biquad("high", 2500, rate), new Biquad("low", 3800, rate)];
    this.reset();
  }
  reset() {
    for (const f of [...this.high, this.top, ...this.edge]) f.reset();
    this.gain = 0;
    this.edgePower = 0;
    this.madePower = 0;
    this.count = 0;
  }
  /** Adds the extension to `samples` (output rate) in place. */
  process(samples) {
    if (this.rate < 16000) return samples;
    for (let i = 0; i < samples.length; i++) {
      const x = samples[i];
      let made = Math.abs(x);
      for (const f of this.high) made = f.step(made);
      made = this.top.step(made);
      const edge = this.edge[1].step(this.edge[0].step(x));
      this.edgePower += edge * edge;
      this.madePower += made * made;
      if (++this.count === this.block) {
        // The level the next 10 ms move towards (about 30 ms to settle).
        const target =
          this.madePower > 1e-12 ? this.ratio * Math.sqrt(this.edgePower / this.madePower) : 0;
        this.next = Math.min(target, 4);
        this.edgePower = this.madePower = this.count = 0;
      }
      this.gain += ((this.next ?? 0) - this.gain) * 0.0007;
      samples[i] = x + this.gain * made;
    }
    return samples;
  }
}

// A softer tone for live playback (opt-in): the decoded speech is brightest
// at 2–3.8 kHz, where the codec's buzz and hiss also sit. A high shelf takes
// 6 dB off above about 1.8 kHz and a low shelf adds 2 dB below about 300 Hz,
// so voices sound warmer and less sharp; the words stay (nothing is cut
// off). Works on the output-rate samples, after the bandwidth extension.
export class Softener {
  constructor(rate) {
    this.filters = [
      new Biquad("highshelf", 1800, rate, Math.SQRT1_2, -6),
      new Biquad("lowshelf", 300, rate, Math.SQRT1_2, 2),
    ];
  }
  reset() {
    for (const f of this.filters) f.reset();
  }
  /** Softens `samples` (output rate) in place. */
  process(samples) {
    const [high, low] = this.filters;
    for (let i = 0; i < samples.length; i++) samples[i] = low.step(high.step(samples[i]));
    return samples;
  }
}

// Where AudioPlayer's frames go once placed on the audio clock: one
// AudioBufferSourceNode per frame (any Web Audio engine), or TimedRingSink.
class NodeSink {
  constructor(context, destination) {
    this.context = context;
    this.destination = destination;
    this.sources = new Set();
  }
  get active() {
    return this.sources.size !== 0;
  }
  /** Room for `length` output samples, to be filled and then committed. */
  allocate(length) {
    const buffer = this.context.createBuffer(1, length, this.context.sampleRate);
    return { data: buffer.getChannelData(0), buffer };
  }
  commit(startSample, chunk) {
    const node = this.context.createBufferSource();
    node.buffer = chunk.buffer;
    // Native-rate buffers with integral sample boundaries use the engine's
    // direct copy path. Fractional phase belongs to our continuous stream.
    node.connect(this.destination);
    this.sources.add(node);
    node.onended = () => {
      this.sources.delete(node);
      node.disconnect();
    };
    node.start(startSample / this.context.sampleRate);
  }
  reset() {
    for (const node of this.sources) {
      node.onended = null;
      node.stop();
      node.disconnect();
    }
    this.sources.clear();
  }
}

// The same scheduling through an AudioWorklet (ui/playback-worklet.js): each
// frame's samples go to the audio thread with the output sample they start
// at, instead of becoming a node of their own. Nothing is created or
// collected per frame, and what is queued plays even while the page's
// thread is busy.
export class TimedRingSink {
  /** Loads the worklet; fails where AudioWorklet is unavailable. */
  static async create(context, destination) {
    await context.audioWorklet.addModule("playback-worklet.js");
    const node = new AudioWorkletNode(context, "jr-timed-ring", {
      numberOfInputs: 0,
      outputChannelCount: [1],
    });
    node.connect(destination);
    return new TimedRingSink(context, node);
  }
  constructor(context, node) {
    this.context = context;
    this.node = node;
    this.end = 0;
  }
  get active() {
    return this.end > this.context.currentTime;
  }
  allocate(length) {
    return { data: new Float32Array(length) };
  }
  commit(startSample, chunk) {
    const samples = chunk.data;
    this.node.port.postMessage({ type: "write", at: startSample, samples }, [samples.buffer]);
    this.end = Math.max(this.end, (startSample + samples.length) / this.context.sampleRate);
  }
  reset() {
    this.node.port.postMessage({ type: "reset" });
    this.end = 0;
  }
}

// Schedule on the audio clock. IPC arrival times may jitter; they must never
// cancel a frame that is still playing. Reset only on an explicit stop/switch
// or a new decoder epoch.
export class AudioPlayer {
  constructor(context, destination, sink = new NodeSink(context, destination)) {
    this.context = context;
    this.destination = destination;
    this.sink = sink;
    this.resampler = new PcmResampler(context.sampleRate);
    /** Set to a BandwidthExtender to add the band above 4 kHz. */
    this.extender = null;
    this.softener = null;
    /** Set to a Leveler to even out the loudness of live audio. */
    this.leveler = null;
    this.clearStats();
    this.reset();
  }

  /**
   * Where live audio was lost on the way to the speaker (since the last
   * clear): frames of a call that never arrived (`missing`, a gap under a
   * second; longer is a pause), frames left out because too much was
   * already queued (`skipped`), and times playback ran dry in a call and
   * waited for more (`rebuffered`).
   */
  clearStats() {
    this.stats = { missing: 0, skipped: 0, rebuffered: 0 };
  }

  get active() {
    return this.sink.active;
  }

  /** The nodes still playing (per-node output only). */
  get sources() {
    return this.sink.sources ?? new Set();
  }

  reset() {
    this.sink.reset();
    this.channel = undefined;
    this.epoch = undefined;
    this.index = -1;
    this.end = undefined;
    this.rate = 1;
    this.resampler.reset();
    this.extender?.reset();
    this.softener?.reset();
    // Another channel, call or start: not the speaker the leveler measured.
    this.leveler?.pause();
  }

  enqueue(frames, channel) {
    if (this.context.state !== "running") return;
    let adjusted = false;
    for (const frame of frames) {
      if (frame.channel !== channel) continue;
      if (this.channel !== channel || frame.epoch !== this.epoch) {
        // An older snapshot must not rewind the decoder's timeline.
        if (this.channel === channel && frame.epoch < this.epoch) continue;
        this.reset();
        this.channel = channel;
        this.epoch = frame.epoch;
        adjusted = false;
      }
      if (frame.index <= this.index) continue;
      const now = this.context.currentTime;
      const gap =
        this.index < 0 ? 0 : (frame.index - this.index - 1) * FRAME_SECONDS;
      if (!adjusted && gap === 0 && this.end > now) {
        // Gently track SDR/audio-device clock drift, rather than periodically
        // dropping/restarting audio. Smooth batch jitter and limit pitch change
        // to 0.5%. Apply it to the continuous resampler, never independently
        // to Web Audio nodes whose boundaries may land between output samples.
        const correction = Math.max(
          -0.005,
          Math.min(0.005, (this.end - now - BUFFER_SECONDS) * 0.02),
        );
        this.rate += (1 + correction - this.rate) * 0.02;
      }
      adjusted = true;
      // As long without audio as a pause between transmissions (frames that
      // never came, or input that ran dry): measure the next speech afresh.
      const silent = Math.max(gap, this.end === undefined ? 0 : now - this.end);
      if (silent >= PAUSE_SECONDS) this.leveler?.pause();
      let at = this.end === undefined ? NaN : this.end + gap / this.rate;
      if (gap > 0 && gap <= MAX_GAP_SECONDS) {
        this.stats.missing += frame.index - this.index - 1;
      }
      if (at < now && gap <= MAX_GAP_SECONDS && now - this.end < MAX_GAP_SECONDS) {
        this.stats.rebuffered++;
      }
      if (!Number.isFinite(at) || at < now || gap > MAX_GAP_SECONDS) {
        // Start/rebuffer only when input really ran out or a call resumed.
        // Keep any queued tail intact even when the next call has a new origin.
        at = Math.max(this.end ?? 0, now + BUFFER_SECONDS);
        this.rate = 1;
        this.resampler.reset();
        this.extender?.reset();
    this.softener?.reset();
      }
      if (gap > 0) {
        this.resampler.reset();
        this.extender?.reset();
    this.softener?.reset();
      }
      const sampleRate = this.context.sampleRate;
      const startSample = Math.round(at * sampleRate);
      const length = this.resampler.length(frame.pcm.length, this.rate);
      const end = (startSample + length) / sampleRate;
      if (end > now + MAX_BUFFER_SECONDS) {
        // Bound exceptional catch-up bursts without stopping scheduled audio.
        // Dropped live-monitor frames must not later reappear as a timed gap.
        this.index = frame.index;
        this.stats.skipped++;
        continue;
      }
      const chunk = this.sink.allocate(length);
      // Level first (8 kHz PCM), then resample continuously to the output.
      const pcm = this.leveler ? this.leveler.process(frame.pcm) : frame.pcm;
      this.resampler.write(pcm, this.rate, chunk.data);
      this.extender?.process(chunk.data);
      this.softener?.process(chunk.data);
      this.sink.commit(startSample, chunk);
      this.index = frame.index;
      this.end = end;
    }
  }
}
