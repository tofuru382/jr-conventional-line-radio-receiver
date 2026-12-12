import { test } from "node:test";
import assert from "node:assert/strict";
import { AudioPlayer, BandwidthExtender, Leveler, Softener, TimedRingSink } from "../../ui/audio.mjs";

const pcm = Array(320).fill(8000);
const frame = (index, epoch = 0, channel = "a") => ({ channel, epoch, index, pcm });
const burst = (first, count) =>
  Array.from({ length: count }, (_, i) => frame(first + i));

function setup(sampleRate = 48000) {
  const nodes = [];
  const context = {
    state: "running",
    sampleRate,
    currentTime: 0,
    createBuffer(_channels, length, rate) {
      const data = new Float32Array(length);
      return { length, sampleRate: rate, duration: length / rate, getChannelData: () => data };
    },
    createBufferSource() {
      const node = {
        playbackRate: { value: 1 },
        connect() {},
        disconnect() {
          this.disconnected = true;
        },
        stop() {
          this.stopped = true;
        },
        start(at) {
          this.at = at;
          this.end = at + this.buffer.duration / this.playbackRate.value;
        },
      };
      nodes.push(node);
      return node;
    },
  };
  const player = new AudioPlayer(context, {});
  const advance = (time) => {
    context.currentTime = time;
    for (const node of player.sources) {
      if (node.end <= time) node.onended();
    }
  };
  return { player, nodes, context, advance };
}

test("late arrivals append to the playing tail without cancelling or inserting silence", () => {
  const { player, nodes, advance } = setup();
  player.enqueue(burst(0, 4), "a");
  const end = nodes.at(-1).end;
  advance(end - 0.01);
  player.enqueue(burst(4, 4), "a");
  assert.ok(nodes.every((n) => !n.stopped));
  for (let i = 1; i < nodes.length; i++)
    assert.ok(Math.abs(nodes[i].at - nodes[i - 1].end) < 1e-9);
  assert.equal(nodes[4].buffer.getChannelData(0)[0], 8000 / 32768);
});

test("duplicates and empty polls keep queued audio; only new epochs replace it", () => {
  const { player, nodes } = setup();
  player.enqueue(burst(0, 4), "a");
  player.enqueue([], "a");
  player.enqueue([frame(2), frame(3), frame(4, 0, "b")], "a");
  assert.equal(nodes.length, 4);
  assert.ok(nodes.every((n) => !n.stopped));
  player.enqueue([frame(0, 1)], "a");
  assert.ok(nodes.slice(0, 4).every((n) => n.stopped && n.disconnected));
  player.enqueue([frame(100, 0)], "a");
  assert.equal(nodes.length, 5);
  assert.equal(nodes[4].stopped, undefined);
});

test("mute/stop and channel switches discard the old channel and clean up nodes", () => {
  const { player, nodes, advance } = setup();
  player.enqueue(burst(0, 4), "a");
  player.enqueue([frame(0, 0, "b")], "b");
  assert.ok(nodes.slice(0, 4).every((n) => n.stopped && n.disconnected));
  player.reset();
  assert.equal(player.active, false);
  assert.ok(nodes.every((n) => n.stopped && n.disconnected));
  player.enqueue([frame(0)], "a");
  assert.equal(player.active, true);
  advance(nodes.at(-1).end);
  assert.equal(player.active, false);
  assert.equal(nodes.at(-1).disconnected, true);
});

test("real frame loss preserves its silence and a long idle interval starts a new buffer", () => {
  const { player, nodes, advance } = setup();
  player.enqueue([frame(0), frame(2)], "a");
  assert.ok(Math.abs(nodes[1].at - nodes[0].end - 0.04) < 1e-9);
  advance(8);
  player.enqueue([frame(200)], "a");
  assert.ok(nodes[2].at > 8 && nodes[2].at < 8.5);
  assert.ok(nodes.every((n) => !n.stopped));
  // After an actual underrun, buffer again without re-enqueuing old frames.
  advance(9);
  player.enqueue([frame(200), frame(201), frame(202)], "a");
  assert.equal(nodes.length, 5);
  assert.ok(nodes[3].at > 9);
  assert.equal(Math.round(nodes[4].at * 48000), Math.round(nodes[3].end * 48000));
});

test("exceptional bursts cannot build an unbounded playback queue or replay dropped frames", () => {
  const { player, nodes, advance } = setup();
  player.enqueue(burst(0, 100), "a");
  assert.ok(nodes.at(-1).end <= 1.5);
  assert.ok(player.sources.size <= 39);
  const count = nodes.length;
  const end = nodes.at(-1).end;
  advance(end - 0.1);
  player.enqueue(burst(50, 50), "a");
  assert.equal(nodes.length, count);
  player.enqueue([frame(100)], "a");
  assert.equal(nodes.at(-1).at, end);
  assert.ok(nodes.every((n) => !n.stopped));
});

for (const clockRate of [0.999, 1, 1.001]) {
  test(`half-second input bursts and ${clockRate}x input clock play without periodic gaps`, () => {
    for (const intervals of [
      [0.18],
      [0.18, 0.16, 0.24, 0.14, 0.28, 0.1, 0.18, 0.2],
    ]) {
      const { player, nodes, advance } = setup();
      let time = 0,
        index = 0,
        end,
        count = 0;
      for (let poll = 0; poll < 10000; poll++) {
        // The UI polls independently of a source delivering 560 ms at once.
        // Four frames remain in the voice decoder's synthesis lookahead.
        advance(time);
        const available = Math.max(
          0,
          Math.floor((time * clockRate) / 0.56) * 14 - 4,
        );
        player.enqueue(burst(index, available - index), "a");
        for (const node of nodes) {
          assert.ok(!node.stopped);
          assert.ok(node.at >= time, `late frame at ${time}`);
          assert.ok(node.end <= time + 1.5, `unbounded latency at ${time}`);
          if (end !== undefined)
            assert.ok(Math.abs(node.at - end) < 1e-9, `gap or overlap at ${time}`);
          end = node.end;
          count++;
        }
        nodes.length = 0;
        // Include the partly played frame and a resampling rate above 1.
        assert.ok(player.sources.size <= 39);
        index = available;
        time += intervals[poll % intervals.length];
      }
      assert.equal(count, index, "no PCM frames dropped during batched delivery");
      advance(end);
      assert.equal(player.active, false);
    }
  });

  test(`30 minutes of bursty delivery and ${clockRate}x input clock stay continuous and bounded`, () => {
    const { player, nodes, advance } = setup();
    const intervals = [0.18, 0.16, 0.24, 0.14, 0.28, 0.1, 0.18, 0.2];
    let time = 0,
      index = 0,
      end,
      count = 0;
    for (let poll = 0; time < 1800; poll++) {
      advance(time);
      const available = Math.floor(((time + 0.16) * clockRate) / 0.04);
      player.enqueue(burst(index, available - index), "a");
      for (const node of nodes) {
        assert.ok(!node.stopped);
        assert.ok(node.at >= time, `late frame at ${time}`);
        if (end !== undefined)
          assert.ok(Math.abs(node.at - end) < 1e-9, `gap or overlap at ${time}`);
        assert.equal(node.playbackRate.value, 1);
        assert.ok(Math.abs(player.rate - 1) <= 0.005);
        end = node.end;
        count++;
      }
      nodes.length = 0; // Retain only live nodes, as the browser does.
      assert.ok(
        end - time > 0.1 && end - time < 1,
        `unbounded latency at ${time}: ${end - time}`,
      );
      assert.ok(player.sources.size < 25);
      index = available;
      time += intervals[poll % intervals.length];
    }
    assert.equal(count, index);
    advance(end);
    assert.equal(player.active, false);
  });
}

const toneAt = (amplitude, n) =>
  Array.from({ length: n }, (_, i) => Math.trunc(Math.sin(i * 0.3) * amplitude * 32767));
const rms = (pcm) => Math.sqrt(pcm.reduce((s, x) => s + (x / 32768) ** 2, 0) / pcm.length);

test("leveler raises quiet speech, keeps loud speech unclipped and never boosts hiss", () => {
  const quiet = new Leveler().process(toneAt(0.03, 16000));
  assert.ok(rms(quiet.slice(12000)) > 0.03 * 0.707 * 2.5);
  const l = new Leveler();
  const loud = l.process(toneAt(0.95, 16000));
  assert.ok(l.gain <= 1);
  assert.ok(loud.every((s) => s > -32768 && s < 32767));
  const hiss = toneAt(0.012, 16000);
  const quietLeveler = new Leveler();
  assert.ok(rms(quietLeveler.process(hiss)) <= rms(hiss));
  assert.equal(quietLeveler.gain, 1);
});

test("leveler never buries a quieter speaker who follows a loud one without a pause", () => {
  const l = new Leveler();
  l.process(toneAt(0.4, 16000));
  const held = l.gain;
  // 18 dB quieter, straight after: it keeps the loud speaker's gain (not
  // turned down further), and within 1.5 s is raised.
  const quiet = toneAt(0.05, 24000);
  const out = l.process(quiet);
  for (let at = 0; at + 1600 <= out.length; at += 1600)
    assert.ok(rms(out.slice(at, at + 1600)) >= rms(quiet.slice(at, at + 1600)) * held * 0.95, `at ${at}`);
  assert.ok(rms(out.slice(16000)) > rms(quiet.slice(16000)) * 2.5);
});

test("leveler is not thrown by a short loud burst", () => {
  const l = new Leveler();
  l.process(toneAt(0.05, 8000));
  const raised = l.gain;
  l.process(toneAt(0.9, 320)); // 40 ms
  const after = l.process(toneAt(0.05, 4000));
  assert.ok(rms(after.slice(800)) > rms(toneAt(0.05, 3200)) * raised * 0.9);
});

test("leveler turns the background between words down instead of raising it", () => {
  // A speaker, then noise 22 dB below them (above the gate).
  const l = new Leveler();
  l.process(toneAt(0.2, 8000));
  const held = l.gain;
  const background = toneAt(0.015, 6400);
  const out = l.process(background);
  assert.ok(Math.abs(l.gain - held) < held * 0.05);
  assert.ok(rms(out.slice(3200)) < rms(background.slice(3200)) * held * 0.8);
  // Speech again plays at the speaker's gain at once.
  const again = l.process(toneAt(0.2, 800));
  assert.ok(rms(again.slice(160)) > rms(toneAt(0.2, 640)) * held * 0.9);
});

test("leveler brings a quiet transmission up within a quarter second", () => {
  // 0.25 s in, the quiet speaker plays at least 8 dB louder.
  const out = new Leveler().process(toneAt(0.02, 8000));
  assert.ok(rms(out.slice(2000, 4000)) > rms(toneAt(0.02, 2000)) * 2.5);
});

test("leveler measures each transmission afresh after a pause", () => {
  const l = new Leveler();
  l.process(toneAt(0.02, 16000)); // quiet speaker: high gain
  assert.ok(l.gain > 2.5);
  l.process(Array(8000).fill(0)); // 1 s pause keeps it
  assert.ok(l.gain > 2.5);
  // A loud speaker next must not start with the quiet one's boost.
  const loud = toneAt(0.5, 800);
  const out = l.process(loud);
  assert.ok(rms(out.slice(0, 160)) <= rms(loud.slice(0, 160)) * 1.05);
  assert.ok(l.gain <= 1);
});

for (const sampleRate of [44100, 48000, 96000]) {
  test(`${sampleRate} Hz output retains waveform and fractional phase across PCM boundaries`, () => {
    const { player, nodes, advance } = setup(sampleRate);
    const input = Array.from({ length: 320 * 200 }, (_, i) =>
      Math.round(8000 * Math.cos((2 * Math.PI * 997 * i) / 8000)),
    );
    let position = -1;
    let previousEnd;
    let maxError = 0;
    for (let batch = 0; batch < 40; batch++) {
      // Exercise continuous resampling while the drift correction changes.
      advance(batch * 0.199);
      player.enqueue(Array.from({ length: 5 }, (_, i) => {
        const index = batch * 5 + i;
        return { ...frame(index), pcm: input.slice(index * 320, (index + 1) * 320) };
      }), "a");
      for (const node of nodes) {
        const start = Math.round(node.at * sampleRate);
        assert.ok(Math.abs(node.at * sampleRate - start) < 1e-7);
        if (previousEnd !== undefined) assert.equal(start, previousEnd);
        assert.equal(node.buffer.sampleRate, sampleRate);
        assert.equal(node.playbackRate.value, 1);
        previousEnd = start + node.buffer.length;
        for (const actual of node.buffer.getChannelData(0)) {
          // Reference the continuous input tone, 32 samples (4 ms) behind,
          // independently of PCM frame boundaries and the number of output
          // samples per frame (after the first 8 ms, which fade in).
          const at = position + 1 - 32;
          const expected = (8000 * Math.cos((2 * Math.PI * 997 * at) / 8000)) / 32768;
          assert.ok(Number.isFinite(actual));
          if (at > 32) maxError = Math.max(maxError, Math.abs(actual - expected));
          position += (8000 * player.rate) / sampleRate;
        }
      }
      nodes.length = 0;
    }
    // Within 0.1 % of the tone's amplitude (phase and level).
    assert.ok(maxError < 0.001 * (8000 / 32768), `streaming interpolation error: ${maxError}`);
    assert.ok(Math.abs(position - (input.length - 1)) < 8000 * 1.005 / sampleRate);
  });
}

test("gaps and epoch changes reset interpolation without mixing another call's samples", () => {
  const { player, nodes } = setup(44100);
  const positive = frame(0);
  const negative = { ...frame(2), pcm: pcm.map(v => -v) };
  player.enqueue([positive, negative], "a");
  // After a gap the filter starts from silence: nothing of the earlier
  // positive frame (it would hold the first 4 ms near +8000), only the
  // band-limited step's ringing around zero, then the negative level.
  const level = 8000 / 32768;
  const after = Array.from(nodes[1].buffer.getChannelData(0));
  const lead = after.slice(0, 150);
  assert.ok(Math.abs(lead.reduce((a, v) => a + v, 0) / lead.length) < 0.01 * level);
  assert.ok(after.every(v => v < 0.15 * level));
  assert.ok(Math.abs(after.at(-1) + level) < 1e-4);
  player.enqueue([frame(0, 1)], "a");
  const next = Array.from(nodes[2].buffer.getChannelData(0));
  assert.ok(next.every(v => v > -0.15 * level));
  assert.ok(Math.abs(next.at(-1) - level) < 1e-4);
});

test("speech-band tones keep their level through the resampler and images are removed", () => {
  for (const hz of [300, 1000, 2000, 3000, 3400]) {
    const { player, nodes } = setup(48000);
    const frames = Array.from({ length: 20 }, (_, index) => ({
      ...frame(index),
      pcm: Array.from({ length: 320 }, (_, i) =>
        Math.round(8000 * Math.sin((2 * Math.PI * hz * (index * 320 + i)) / 8000)),
      ),
    }));
    player.enqueue(frames, "a");
    const out = nodes.flatMap(node => Array.from(node.buffer.getChannelData(0))).slice(4800);
    const level = (f) => {
      let re = 0;
      let im = 0;
      out.forEach((v, n) => {
        re += v * Math.cos((2 * Math.PI * f * n) / 48000);
        im += v * Math.sin((2 * Math.PI * f * n) / 48000);
      });
      return (2 * Math.hypot(re, im)) / out.length / (8000 / 32768);
    };
    // Linear interpolation: 3 kHz −4.2 dB, 3.4 kHz −5.6 dB.
    assert.ok(Math.abs(20 * Math.log10(level(hz))) < 0.3, `${hz} Hz: ${level(hz)}`);
    // The image at 8 kHz − f (linear: 3.4 kHz's at 4.6 kHz only −11 dB).
    assert.ok(level(8000 - hz) < 0.01, `${hz} Hz image: ${level(8000 - hz)}`);
  }
});

test("a channel switch or a stretch without frames measures the next speaker afresh", () => {
  const loud = Array(320).fill(20000);
  const quiet = Array(320).fill(1000);
  const settled = (node) => node.buffer.getChannelData(0).at(-1);
  // What a quiet first frame plays at with nothing before it.
  const fresh = setup();
  fresh.player.leveler = new Leveler();
  fresh.player.enqueue([{ ...frame(0), pcm: quiet }], "a");
  const expected = settled(fresh.nodes.at(-1));
  for (const [name, next] of [
    // Another channel.
    ["switch", { ...frame(0, 0, "b"), pcm: quiet }],
    // Same call, 2 s of frames that never came.
    ["gap", { ...frame(20 + 50), pcm: quiet }],
  ]) {
    const { player, nodes } = setup();
    player.leveler = new Leveler();
    player.enqueue(Array.from({ length: 20 }, (_, i) => ({ ...frame(i), pcm: loud })), "a");
    player.enqueue([next], next.channel);
    const actual = settled(nodes.at(-1));
    // Without this the loud speaker's history held it 11 dB down.
    assert.ok(Math.abs(20 * Math.log10(actual / expected)) < 0.5, `${name}: ${actual} ${expected}`);
  }
});

test("the worklet output receives each frame at the sample the node output would start it", () => {
  const nodes = setup().nodes;
  const reference = setup();
  reference.player.enqueue(burst(0, 3), "a");
  const posted = [];
  const context = { ...reference.context, currentTime: 0 };
  const port = { postMessage: (message, transfer) => posted.push({ message, transfer }) };
  const sink = new TimedRingSink(context, { port });
  const player = new AudioPlayer(context, {}, sink);
  player.enqueue(burst(0, 3), "a");
  const writes = posted.filter((p) => p.message.type === "write");
  assert.equal(writes.length, 3);
  assert.equal(nodes.length, 0);
  for (const [i, { message, transfer }] of writes.entries()) {
    const node = reference.nodes[i];
    assert.equal(message.at, Math.round(node.at * 48000));
    assert.deepEqual(Array.from(message.samples), Array.from(node.buffer.getChannelData(0)));
    // The samples move to the audio thread instead of being copied.
    assert.equal(transfer[0], message.samples.buffer);
  }
  assert.equal(player.active, true);
  player.enqueue([frame(0, 1)], "a");
  assert.ok(posted.some((p) => p.message.type === "reset"));
});

test("bandwidth extension adds a faint 4–7 kHz band that follows the top of the received band", () => {
  const rate = 48000;
  const n = rate; // 1 s
  // A vowel: 150 Hz harmonics up to 3.6 kHz, as the radio delivers it.
  const voice = Float32Array.from({ length: n }, (_, i) => {
    let v = 0;
    for (let h = 1; h * 150 <= 3600; h++) v += Math.sin((2 * Math.PI * 150 * h * i) / rate) / Math.sqrt(h);
    return v * 0.05;
  });
  const out = new BandwidthExtender(rate).process(Float32Array.from(voice));
  // Power between two frequencies over the last half second (DFT bins).
  const band = (x, low, high) => {
    const m = x.length / 2;
    let sum = 0;
    for (let f = low; f <= high; f += 50) {
      let re = 0,
        im = 0;
      for (let i = 0; i < m; i++) {
        const p = (2 * Math.PI * f * i) / rate;
        re += x[m + i] * Math.cos(p);
        im -= x[m + i] * Math.sin(p);
      }
      sum += re * re + im * im;
    }
    return sum;
  };
  const edge = band(out, 2500, 3800);
  const added = band(out, 4500, 7000);
  const ratioDb = 10 * Math.log10(added / edge);
  assert.ok(ratioDb > -24 && ratioDb < -8, `${ratioDb} dB`);
  // Nothing was there before.
  assert.ok(band(voice, 4500, 7000) < added * 1e-3);
  // The received band itself is left as it was (within 1 dB).
  const kept = 10 * Math.log10(band(out, 300, 3000) / band(voice, 300, 3000));
  assert.ok(Math.abs(kept) < 1, `${kept} dB`);
  // Silence stays silent.
  assert.ok(new BandwidthExtender(rate).process(new Float32Array(4800)).every((v) => v === 0));
});

test("the softer tone takes about 6 dB off the top of the band and warms the bottom", () => {
  const rate = 48000;
  // Steady-state gain of a tone (dB), over the last half of one second.
  const gain = (f) => {
    const x = Float32Array.from({ length: rate }, (_, i) => Math.sin((2 * Math.PI * f * i) / rate));
    const y = new Softener(rate).process(Float32Array.from(x));
    let px = 0,
      py = 0;
    for (let i = rate / 2; i < rate; i++) {
      px += x[i] * x[i];
      py += y[i] * y[i];
    }
    return 10 * Math.log10(py / px);
  };
  const top = gain(3200);
  assert.ok(top < -4.5 && top > -6.5, `3.2 kHz ${top} dB`);
  const middle = gain(800);
  assert.ok(Math.abs(middle) < 1.5, `800 Hz ${middle} dB`);
  const bottom = gain(150);
  assert.ok(bottom > 1 && bottom < 2.5, `150 Hz ${bottom} dB`);
  assert.ok(new Softener(rate).process(new Float32Array(4800)).every((v) => v === 0));
});
