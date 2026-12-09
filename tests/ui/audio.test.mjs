import { test } from "node:test";
import assert from "node:assert/strict";
import { AudioPlayer, Leveler } from "../../ui/audio.mjs";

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

test("a chime is turned down once and keeps its own levels", () => {
  const per = (len) => Math.ceil(len / 80);
  const block = (x, b) => rms(x.slice(b * 160, b * 160 + 160));
  // A loud note (about −9 dBFS), then a quieter one (−29 dBFS), then a
  // bell fading from −9 dBFS by half every 0.2 s.
  const loud = toneAt(0.5, 3200);
  const quiet = toneAt(0.05, 3200);
  const bell = toneAt(0.5, 8000).map((v, i) => Math.round(v * 0.5 ** (i / 1600)));
  const input = [...loud, ...quiet, ...bell];
  const out = new Leveler().process(input, Array(per(input.length)).fill(0.9), Array(per(input.length)).fill(true));
  for (let b = 1; b < input.length / 160; b++)
    assert.ok(block(out, b) <= 0.1 * 1.02, `block ${b}: ${block(out, b)}`);
  // The loud note set it (0.1 over its RMS): the quieter note and the bell
  // keep their decoded levels against it, no swell.
  const held = 0.1 / rms(loud);
  assert.ok(Math.abs(rms(out.slice(4000, 6400)) / (rms(quiet.slice(800)) * held) - 1) < 0.03);
  for (let at = 6400; at < input.length - 800; at += 800) {
    const ratio = rms(out.slice(at, at + 800)) / (rms(input.slice(at, at + 800)) * held);
    assert.ok(Math.abs(ratio - 1) < 0.03, `at ${at}: ${ratio}`);
  }
  // Quiet speech after the chime: leveled as speech.
  const l = new Leveler();
  l.process(bell, Array(per(8000)).fill(0.9), Array(per(8000)).fill(true));
  const speech = toneAt(0.03, 8000);
  const after = l.process(speech, Array(per(8000)).fill(0.9), Array(per(8000)).fill(false));
  assert.ok(rms(after.slice(4000)) > rms(speech.slice(4000)) * 2.5);
});

test("a quiet first instant does not blast what follows", () => {
  // A transmission opening with 20 ms at −40 dBFS, then loud.
  const input = [...toneAt(0.014, 160), ...toneAt(0.3, 1600)];
  const out = new Leveler().process(input);
  for (let at = 160; at < 1600; at += 160)
    assert.ok(rms(out.slice(at, at + 160)) <= rms(input.slice(at, at + 160)) * 1.05, `at ${at}`);
});

test("a very quiet speaker heard as speech comes up to 18 dB", () => {
  const faint = toneAt(0.025, 16000); // about −35 dBFS
  // +9 dB at most from loudness alone…
  const alone = new Leveler().process(faint);
  assert.ok(rms(alone.slice(8000)) < rms(faint.slice(8000)) * 2.9);
  // …up to +18 dB when the network hears it as speech.
  const out = new Leveler().process(faint, Array(Math.ceil(faint.length / 80)).fill(0.9));
  assert.ok(rms(out.slice(8000)) > rms(faint.slice(8000)) * 6);
});

test("with speech probabilities only speech sets the level and noise is turned down", () => {
  const heard = (len, p) => Array(Math.ceil(len / 80)).fill(p);
  // Loud noise the network hears as no speech: it neither sets the
  // speaker's level nor is raised, and after 160 ms it is turned down.
  const l = new Leveler();
  const noise = toneAt(0.3, 8000);
  const out = l.process(noise, heard(noise.length, 0.05));
  assert.ok(l.gain <= 1);
  assert.ok(rms(out.slice(4000)) < rms(noise.slice(4000)) * 0.5);
  // A quiet speaker it hears as speech straight after: raised.
  const quiet = toneAt(0.03, 16000);
  const raised = l.process(quiet, heard(quiet.length, 0.9));
  assert.ok(rms(raised.slice(8000)) > rms(quiet.slice(8000)) * 2.5);
  // Speech is never turned down for being far below the speaker.
  const m = new Leveler();
  m.process(toneAt(0.3, 8000), heard(8000, 0.9));
  const held = m.gain;
  const faint = toneAt(0.015, 4000);
  assert.ok(rms(m.process(faint, heard(faint.length, 0.9))) >= rms(faint) * held * 0.95);
  // Probabilities that do not match the frame are ignored.
  const n = new Leveler();
  assert.deepEqual(n.process(toneAt(0.3, 320), [0.1]), new Leveler().process(toneAt(0.3, 320)));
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
          // Reference a single continuous input timeline, independently of
          // PCM frame boundaries and the number of output samples per frame.
          const at = Math.max(0, position);
          const lower = Math.floor(at);
          const expected = (input[lower] +
            (input[lower + 1] - input[lower]) * (at - lower)) / 32768;
          assert.ok(Number.isFinite(actual));
          maxError = Math.max(maxError, Math.abs(actual - expected));
          position += (8000 * player.rate) / sampleRate;
        }
      }
      nodes.length = 0;
    }
    assert.ok(maxError < 1e-6, `streaming interpolation error: ${maxError}`);
    assert.ok(Math.abs(position - (input.length - 1)) < 8000 * 1.005 / sampleRate);
  });
}

test("gaps and epoch changes reset interpolation without mixing another call's samples", () => {
  const { player, nodes } = setup(44100);
  const positive = frame(0);
  const negative = { ...frame(2), pcm: pcm.map(v => -v) };
  player.enqueue([positive, negative], "a");
  assert.ok(nodes[1].buffer.getChannelData(0).every(v => v === -8000 / 32768));
  player.enqueue([frame(0, 1)], "a");
  assert.ok(nodes[2].buffer.getChannelData(0).every(v => v === 8000 / 32768));
});
