const SAMPLE_RATE = 8000;
const FRAME_SECONDS = 320 / SAMPLE_RATE;
// Cover synthesis lookahead (160 ms) plus a delayed UI poll (up to 280 ms)
// when the first half-second input burst arrives. Subsequent frames stay on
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
// With noise reduction on, each frame also carries the network's speech
// probability per 10 ms (`speech`): then only what it hears as speech sets
// the level and turns up the gain (a quiet speaker counts, loud noise does
// not), and what it hears as no speech for more than 160 ms is turned down
// by 8 dB; speech is never turned down for being quiet.
// Chimes (flagged per 10 ms in `tone` by the voice decoder, which plays them
// as the CELP core decodes them, and from their first instant) do not count
// as the speaker, and are never raised above their decoded level nor turned
// down as background: a chime is turned down once, as it gets loud, so that
// its loudest plays at about −20 dBFS at most, and keeps its decoded levels
// and fade below that.
// Radio transmissions are short and each may be another speaker, so speech
// after a pause is measured afresh: from the loudest of its first 200 ms of
// speech, and not raised above unity during them (a quiet first instant, or
// the rising start of a chime before it is known to be one, would
// otherwise blast what follows). Recordings are not affected.
const BLOCK = 160; // 20 ms
const TARGET = 0.17; // the speaker's level after leveling, about −15 dBFS
const GATE = 0.01; // about −40 dBFS: silence, hiss or murmur between words below
const MAX_GAIN = 2.8; // +9 dB: a distant speaker comes up, codec artefacts stay soft
// With the network's speech probabilities only speech is raised, so a quiet
// speaker (often the driver, relayed from the train) may come up to +18 dB,
// level with the dispatcher.
const MAX_GAIN_HEARD = 7.9;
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
const HEARD = 0.5; // speech probability: speech at or above
const NOT_HEARD = 0.3; // no speech below
const NOT_HEARD_DEPTH = 0.4; // no speech: turned down by 8 dB
// A chime is turned down once, its loudest so far to about −20 dBFS, and
// never back up while it lasts: its notes keep their decoded levels and fade
// as decoded (turned down note by note and back up between them, it swelled
// like a volume slider moved up and down).
const CHIME_LEVEL = 0.1;
const PAUSE_BLOCKS = 30; // 0.6 s without speech: next speech is new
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
  chimePeak = 0;
  quiet = PAUSE_BLOCKS;
  fresh = 0;
  /**
   * Returns a new Int16-range array; the input is not modified. `speech`:
   * the noise reduction's speech probability per 80 samples, if any;
   * `tone`: the receiver's chime flags per 80 samples, if any.
   */
  process(pcm, speech, tone) {
    const out = Array.from(pcm);
    const heard =
      Array.isArray(speech) && speech.length === Math.ceil(out.length / 80) ? speech : null;
    const tones = Array.isArray(tone) && tone.length === Math.ceil(out.length / 80) ? tone : null;
    for (let start = 0; start < out.length; start += BLOCK) {
      const end = Math.min(out.length, start + BLOCK);
      let sum = 0;
      for (let i = start; i < end; i++) sum += (out[i] / 32768) ** 2;
      const rms = Math.sqrt(sum / (end - start));
      const voiced = rms > GATE;
      // The network's view of this block (its 10 ms parts, the likelier).
      const probability = heard
        ? Math.max(...heard.slice(start / 80, Math.ceil(end / 80)))
        : null;
      if (voiced) {
        if (this.quiet >= PAUSE_BLOCKS) {
          // New speech after a pause: start from unity gain (the change
          // happens in silence) and measure the speaker afresh.
          this.fresh = FRESH_BLOCKS;
          this.gain = 1;
          this.expand = 1;
          this.below = 0;
          this.chimePeak = 0;
          this.recent = [];
        }
        this.quiet = 0;
      } else this.quiet++;
      const chime = !!tones && tones.slice(start / 80, Math.ceil(end / 80)).some(Boolean);
      const chimeStarts = chime && this.chimePeak === 0;
      this.chimePeak = chime ? Math.max(this.chimePeak, rms) : 0;
      const said =
        !chime && (probability === null ? voiced : voiced && probability >= HEARD);
      this.recent.push(said ? rms : 0);
      if (this.recent.length > WINDOW_BLOCKS) this.recent.shift();
      const loudest = this.recent.filter((v) => v > 0).sort((a, b) => b - a);
      if (loudest.length > 0) {
        const k = this.fresh > 0 ? 1 : Math.max(3, Math.ceil(loudest.length * LOUDEST));
        this.level = loudest[Math.min(k, loudest.length) - 1];
      }
      const speaking =
        !chime &&
        (probability === null
          ? voiced && (this.fresh > 0 || rms > this.level * SPEECH)
          : said);
      // New speech: not raised before 3 blocks of it.
      const unity = this.fresh > 0;
      const wanted = Math.min(
        unity ? 1 : heard ? MAX_GAIN_HEARD : MAX_GAIN,
        Math.max(MIN_GAIN, TARGET / Math.max(this.level, GATE)),
      );

      // Turn down fast, turn up only while the speaker speaks.
      let next =
        wanted < this.gain
          ? this.gain + (wanted - this.gain) * RISE
          : speaking
            ? this.gain + (wanted - this.gain) * (this.fresh > 0 ? RISE : UP)
            : this.gain;
      // A chime: at most unity, its loudest at most CHIME_LEVEL; set as it
      // starts, down from the start of a block (a note's onset hides the
      // step), never back up until it ends.
      if (chime) {
        const cap = Math.min(1, CHIME_LEVEL / Math.max(this.chimePeak, 1e-9));
        if (chimeStarts || cap < this.gain) this.gain = cap;
        next = this.gain;
      }
      if (voiced && !chime && this.fresh > 0) this.fresh--;
      // Background: well below the speaker for a while (or, with the
      // network, not speech), within a transmission; never what it hears
      // as speech.
      const target = chime
        ? 1
        : probability !== null && probability >= HEARD
          ? 1
          : probability !== null && probability < NOT_HEARD
            ? NOT_HEARD_DEPTH
            : rms < this.level * EXPAND
              ? Math.min(1, Math.max(DEPTH, rms / (this.level * EXPAND)))
              : 1;
      const low = target < 1 && this.quiet < PAUSE_BLOCKS;
      this.below = low ? this.below + 1 : 0;
      const open = this.below > HOLD_BLOCKS ? target : 1;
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

// Keep interpolation history and fractional input position across PCM frames.
// One input sample of delay lets each output interpolate between real adjacent
// samples, including the last sample of one frame and the first of the next.
// Resample here so separate Web Audio sources never restart their resampler or
// round independent playback-rate durations at each 40 ms boundary.
class PcmResampler {
  constructor(outputRate) {
    this.outputRate = outputRate;
    this.reset();
  }

  reset() {
    this.position = 0;
    this.previous = undefined;
  }

  length(inputLength, rate) {
    const step = (SAMPLE_RATE * rate) / this.outputRate;
    return Math.max(0, Math.ceil((inputLength - this.position) / step - 1e-9));
  }

  write(pcm, rate, output) {
    const step = (SAMPLE_RATE * rate) / this.outputRate;
    for (let i = 0; i < output.length; i++) {
      const position = this.position + i * step;
      const index = Math.floor(position);
      const fraction = position - index;
      const left = index === 0 ? (this.previous ?? pcm[0]) : pcm[index - 1];
      output[i] = (left + (pcm[index] - left) * fraction) / 32768;
    }
    this.position += output.length * step - pcm.length;
    if (Math.abs(this.position) < 1e-9) this.position = 0;
    this.previous = pcm.at(-1);
  }
}

// Schedule on the audio clock. IPC arrival times may jitter; they must never
// cancel a frame that is still playing. Reset only on an explicit stop/switch
// or a new decoder epoch.
export class AudioPlayer {
  constructor(context, destination) {
    this.context = context;
    this.destination = destination;
    this.resampler = new PcmResampler(context.sampleRate);
    this.sources = new Set();
    /** Set to a Leveler to even out the loudness of live audio. */
    this.leveler = null;
    this.reset();
  }

  get active() {
    return this.sources.size !== 0;
  }

  reset() {
    for (const node of this.sources) {
      node.onended = null;
      node.stop();
      node.disconnect();
    }
    this.sources.clear();
    this.channel = undefined;
    this.epoch = undefined;
    this.index = -1;
    this.end = undefined;
    this.rate = 1;
    this.resampler.reset();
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
      let at = this.end === undefined ? NaN : this.end + gap / this.rate;
      if (!Number.isFinite(at) || at < now || gap > MAX_GAP_SECONDS) {
        // Start/rebuffer only when input really ran out or a call resumed.
        // Keep any queued tail intact even when the next call has a new origin.
        at = Math.max(this.end ?? 0, now + BUFFER_SECONDS);
        this.rate = 1;
        this.resampler.reset();
      }
      if (gap > 0) this.resampler.reset();
      const sampleRate = this.context.sampleRate;
      const startSample = Math.round(at * sampleRate);
      const length = this.resampler.length(frame.pcm.length, this.rate);
      const end = (startSample + length) / sampleRate;
      if (end > now + MAX_BUFFER_SECONDS) {
        // Bound exceptional catch-up bursts without stopping scheduled audio.
        // Dropped live-monitor frames must not later reappear as a timed gap.
        this.index = frame.index;
        continue;
      }
      const buffer = this.context.createBuffer(1, length, sampleRate);
      const data = buffer.getChannelData(0);
      // Level first (8 kHz PCM), then resample continuously to the output.
      const pcm = this.leveler
        ? this.leveler.process(frame.pcm, frame.speech, frame.tone)
        : frame.pcm;
      this.resampler.write(pcm, this.rate, data);
      const node = this.context.createBufferSource();
      node.buffer = buffer;
      // Native-rate buffers with integral sample boundaries use the engine's
      // direct copy path. Fractional phase belongs to our continuous stream.
      node.connect(this.destination);
      this.sources.add(node);
      node.onended = () => {
        this.sources.delete(node);
        node.disconnect();
      };
      node.start(startSample / sampleRate);
      this.index = frame.index;
      this.end = end;
    }
  }
}
