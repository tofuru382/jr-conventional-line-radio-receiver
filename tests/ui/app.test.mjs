// DOM behavior tests only. jsdom does not render layout, focus rings or audio.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { JSDOM } from "jsdom";
import { makeInput, makeTuning } from "../../ui/config.mjs";
import { buildCatalog } from "../../ui/presets.mjs";
import { AudioPlayer, Leveler } from "../../ui/audio.mjs";
import { OperationMonitorView } from "../../ui/operation-monitor.mjs";
import { RoutePicker } from "../../ui/route-picker.mjs";
import { friendlyError } from "../../ui/errors.mjs";
const html = await readFile(
  new URL("../../ui/index.html", import.meta.url),
  "utf8",
);
const source = (
  await readFile(new URL("../../ui/app.js", import.meta.url), "utf8")
).replace(/^import .*;\n/gm, "");
const catalog = buildCatalog(
  JSON.parse(
    await readFile(new URL("../../ui/radio-presets.json", import.meta.url)),
  ),
);
const presets = catalog.find((p) => p.id === "east").channels;
const defaultRecordingDirectory =
  "/home/listener/Music/JR Conventional-line Radio Receiver/Recordings";
const tick = () => new Promise((resolve) => setImmediate(resolve));
function status(messages = []) {
  return {
    running: true,
    state: "receiving",
    error: null,
    center_hz: 352603125,
    sample_rate: 240000,
    source_overflows: 0,
    progress: 0,
    channels: presets.map((config, i) => ({
      config,
      error: null,
      dropped_blocks: 0,
      audio_drops: 0,
      status: {
        frame_locked: i < 3,
        iq_samples: 240000,
        frames: 20,
        voice_frames: 0,
        discontinuities: 0,
        input_dbfs: -10,
        evm_percent: 12,
        frequency_error_hz: 2,
        constellation: [],
        messages: i === 0 ? messages : [],
        data: { valid_frames: 19, corrected_frames: 0, rejected_messages: 0 },
      },
    })),
  };
}
function message(value) {
  return {
    receptions: 1,
    message: {
      kind: "Notice",
      identity: value,
      raw_hex: "0102",
      last_bit: 9600,
      fields: [{ field: "NoticeText", value }],
    },
  };
}
async function setup(
  t,
  {
    native = true,
    configureConnection = true,
    catalogError = null,
    recordingError = null,
    defaultDirectoryError = null,
    folder = "/tmp/recordings",
    preferences = { value: null },
    devices = [],
    presetFiles = { path: null, catalogs: {} },
    platformInfo = null,
    driverError = null,
    recordings = [],
    iqFiles = [],
    startError = null,
    connectionLog = [],
    bridge = null,
    channelClass = null,
    storage = null,
  } = {},
) {
  const dom = new JSDOM(html, {
    url: "http://localhost",
    runScripts: "outside-only",
  });
  t.after(() => dom.window.close());
  const w = dom.window,
    calls = [],
    timers = [],
    modalCalls = [];
  const playback = [];
  const audioSources = [];
  const pollDelays = [];
  let audioContext;
  w.AudioContext = class {
    constructor() {
      audioContext = this;
    }
    state = "running";
    sampleRate = 48000;
    currentTime = 0;
    destination = {};
    async resume() {}
    createGain() {
      return { gain: { value: 1 }, connect() {} };
    }
    createBuffer(_channels, length, sampleRate) {
      const samples = new Float32Array(length);
      return { duration: length / sampleRate, getChannelData: () => samples };
    }
    createBufferSource() {
      const source = {
        playbackRate: { value: 1 },
        connect() {},
        disconnect() {},
        stop() {
          this.stopped = true;
        },
        start(at) {
          this.at = at;
          // The frame's settled level (the resampler fades in over its
          // first 4 ms after a start).
          playback.push(this.buffer.getChannelData(0).at(-1));
        },
      };
      audioSources.push(source);
      return source;
    }
  };
  let snapshot = { status: status(), audio: [] };
  let recording = { state: "idle", files: 0, pcm_samples: 0, error: null };
  let closeHandler;
  w.testDependencies = { makeInput, makeTuning, buildCatalog, AudioPlayer, Leveler, OperationMonitorView, RoutePicker, friendlyError };
  w.structuredClone = structuredClone;
  // jsdom has no native modal behavior. Exercise our handlers, not a focus trap
  // or Escape key implementation; those belong to the browser's dialog element.
  w.HTMLDialogElement.prototype.showModal = function () {
    modalCalls.push("showModal");
    this.open = true;
    this.querySelector("[autofocus]")?.focus();
  };
  w.HTMLDialogElement.prototype.close = function () {
    modalCalls.push("close");
    this.open = false;
    this.dispatchEvent(new w.Event("close"));
  };
  w.HTMLCanvasElement.prototype.getContext = () =>
    new Proxy(
      {},
      {
        get: (_, key) => (typeof key === "string" ? () => {} : undefined),
        set: () => true,
      },
    );
  w.setTimeout = (callback, delay) => {
    timers.push(callback);
    pollDelays.push(delay);
    return timers.length;
  };
  if (bridge) w.JrAndroid = bridge;
  for (const [key, value] of Object.entries(storage ?? {})) w.localStorage.setItem(key, value);
  w.__TAURI__ = native
    ? {
        core: {
          ...(channelClass ? { Channel: channelClass } : {}),
          invoke: async (command, args) => {
            calls.push({ command, args });
            if (command === "load_preferences") {
              if (preferences.loadError) throw new Error(preferences.loadError);
              return structuredClone(preferences.value);
            }
            if (command === "save_preferences") {
              if (preferences.beforeSave)
                await preferences.beforeSave(args.settings);
              if (preferences.saveError) throw new Error(preferences.saveError);
              preferences.value = structuredClone(args.settings);
              return null;
            }
            if (command === "default_recording_directory") {
              if (defaultDirectoryError) throw new Error(defaultDirectoryError);
              return defaultRecordingDirectory;
            }
            if (command === "preset_catalog") {
              if (args?.path) {
                const external = presetFiles.catalogs[args.path];
                if (!external || external instanceof Error)
                  throw (
                    external ?? new Error(`ファイルがありません：${args.path}`)
                  );
                return structuredClone(
                  typeof external === "function" ? await external() : external,
                );
              }
              if (catalogError) throw new Error(catalogError);
              return structuredClone(catalog);
            }
            if (command === "snapshot") {
              const result =
                typeof snapshot === "function" ? await snapshot() : snapshot;
              return {
                ...result,
                status: {
                  ...result.status,
                  recording: result.status.recording ?? recording,
                },
              };
            }
            if (command === "plugin:dialog|open")
              return args.options.filters?.[0]?.extensions.includes("json")
                ? presetFiles.path
                : folder;
            if (command === "start") {
              if (startError) throw new Error(startError);
              recording = { state: "idle", files: 0, pcm_samples: 0, error: null };
              return null;
            }
            if (command === "start_recording") {
              if (recordingError) throw new Error(recordingError);
              recording = {
                state: "recording",
                options: args.options,
                raw_frames: 0,
                data_messages: 0,
                files: 0,
                pcm_samples: 0,
                error: null,
                directory: `${args.directory}/recording-test`,
              };
              return structuredClone(recording);
            }
            if (command === "stop_recording" || command === "stop") {
              if (recording.state === "recording")
                recording = { ...recording, state: "completed" };
              return structuredClone(recording);
            }
            if (command === "devices") return structuredClone(devices);
            if (command === "platform") return structuredClone(platformInfo);
            if (command === "list_recordings") return structuredClone(recordings);
            if (command === "read_recording") return new ArrayBuffer(8);
            if (command === "delete_recording") {
              if (w.__failDelete) throw new Error(w.__failDelete);
              return null;
            }
            if (command === "capture_iq") return "/sdcard/Download/JR-CLRR/Recordings/IQ/iq-20261123T061112Z-352603125Hz-240000.wav";
            if (command === "list_iq_captures") return structuredClone(iqFiles);
            if (command === "delete_iq_capture") {
              iqFiles = iqFiles.filter((f) => f.path !== args.path);
              return null;
            }
            if (command === "native_audio_status")
              return { underruns: 2, buffer_ms: 1000, rate: 48000 };
            if (command === "connection_log") return structuredClone(connectionLog);
            if (command === "start_rtl_driver") {
              if (driverError) throw new Error(driverError);
              return null;
            }
            return null;
          },
        },
        window: {
          getCurrentWindow: () => ({
            onCloseRequested: async (handler) => {
              closeHandler = handler;
            },
          }),
        },
      }
    : undefined;
  w.fetch = async (url) => {
    assert.equal(url, "radio-presets.json");
    return {
      ok: true,
      json: async () =>
        JSON.parse(
          await readFile(
            new URL("../../ui/radio-presets.json", import.meta.url),
          ),
        ),
    };
  };
  await w.eval(
    `(async () => {const { makeInput, makeTuning, buildCatalog, AudioPlayer, Leveler, OperationMonitorView, RoutePicker, friendlyError } = window.testDependencies;\n${source}\n})()`,
  );
  const $ = (id) => w.document.getElementById(id);
  if (!catalogError)
    assert.equal($("error").hidden, true, $("error").textContent);
  $("listen").checked = false;
  // Reception tests provide their own loopback endpoint; the app starts blank.
  if (configureConnection) {
    for (const [id, value] of [
      ["host", "127.0.0.1"],
      ["port", "1234"],
    ]) {
      $(id).value = value;
      $(id).dispatchEvent(new w.Event("input", { bubbles: true }));
    }
  }
  await tick(); // finish preference writes caused by this test's initial input
  return {
    w,
    $,
    calls,
    modalCalls,
    playback,
    audioSources,
    pollDelays,
    setAudioTime: (time) => (audioContext.currentTime = time),
    preferences,
    closeWindow: async () => {
      assert.ok(closeHandler);
      let prevented = false;
      await closeHandler({
        preventDefault() {
          prevented = true;
        },
      });
      return { prevented };
    },
    setSnapshot: (value) => (snapshot = value),
    setRecording: (value) => (recording = value),
    click: async (id) => {
      $(id).click();
      await tick();
    },
    input: (id, value) => {
      $(id).value = value;
      $(id).dispatchEvent(new w.Event("input", { bubbles: true }));
    },
    change: async (id, value) => {
      $(id).value = value;
      $(id).dispatchEvent(new w.Event("change", { bubbles: true }));
      await tick();
    },
    poll: async () => {
      const timer = timers.shift();
      assert.ok(timer);
      await timer();
      await tick();
    },
  };
}
test("Android hides SoapySDR and pickers, defaults to the built-in USB driver, and still starts the driver app for RTL-TCP", async (t) => {
  const preferences = {
    value: {
      version: 1,
      preset_file: null,
      input: {
        kind: "sdr",
        profile: "east",
        center: "352.603125",
        rate: "240000",
        gain: "",
        host: "",
        port: "",
        ppm: "0",
        args: "driver=rtlsdr",
        rx_channel: "0",
        antenna: "",
        path: "",
      },
      output: {
        enabled: false,
        directory: null,
        audio: true,
        raw_frames: false,
        data_messages: false,
      },
    },
  };
  const app = await setup(t, {
    preferences,
    configureConnection: false,
    platformInfo: { android: true, soapy: false },
  });
  const { $ } = app;
  assert.deepEqual(
    [...$("input-kind").options].map((o) => o.value),
    ["usb", "rtl_tcp"],
  );
  assert.equal($("input-kind").value, "usb");
  assert.equal($("driver-group").hidden, true);
  assert.equal($("tcp-group").hidden, true);
  assert.equal($("ppm-group").hidden, false);
  assert.equal($("source-summary").textContent, "USB 直結（内蔵ドライバー）");
  for (const id of ["browse", "record-browse", "preset-browse"])
    assert.equal($(id).hidden, true, id);
  await tick();
  assert.equal(preferences.value.input.kind, "usb");
  await app.change("input-kind", "rtl_tcp");
  assert.equal($("driver-group").hidden, false);
  await app.click("driver-start");
  assert.equal($("host").value, "127.0.0.1");
  assert.deepEqual(
    app.calls
      .filter((c) => c.command === "start_rtl_driver")
      .map((c) => c.args.port),
    [1234],
  );
  assert.equal($("error").hidden, true);
  await app.change("input-kind", "usb");
  assert.equal($("driver-group").hidden, true);
});
test("Android plays live audio through Web Audio and holds the background service while receiving", async (t) => {
  const app = await setup(t, {
    platformInfo: { android: true, soapy: false },
  });
  const service = [];
  app.w.JrAndroid = { setReceiving: (on) => service.push(on) };
  app.$("listen").checked = true;
  await app.click("start");
  await app.poll();
  assert.deepEqual(service, [true]);
  const snapshots = app.calls.filter((c) => c.command === "snapshot");
  assert.ok(snapshots.length > 0);
  // The app's own player stays off unless chosen: audio frames come with
  // each snapshot.
  assert.ok(snapshots.every((c) => !("audio" in c.args)));
  assert.equal(app.calls.some((c) => c.command === "set_native_monitor"), false);
  assert.equal(app.$("native-output").checked, false);
  await app.click("start");
  assert.deepEqual(service, [true, false]);
});
test("AI noise reduction is off until turned on, and the choice is kept", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const sent = () => app.calls.filter((c) => c.command === "set_noise_reduction").map((c) => c.args.enabled);
  assert.equal(app.$("auto-denoise").checked, false);
  assert.deepEqual(sent(), [false]);
  app.$("auto-denoise").checked = true;
  app.$("auto-denoise").dispatchEvent(new app.w.Event("change"));
  assert.deepEqual(sent(), [false, true]);
  assert.equal(app.w.localStorage.getItem("jr-clrr.denoise"), "on");
});
test("Android can play live audio with the app's own player, kept per device", async (t) => {
  const app = await setup(t, {
    platformInfo: { android: true, soapy: false },
  });
  app.$("listen").checked = true;
  app.$("native-output").checked = true;
  app.$("native-output").dispatchEvent(new app.w.Event("change"));
  assert.equal(app.w.localStorage.getItem("jr-clrr.native-output"), "on");
  await app.click("start");
  await app.poll();
  const native = app.calls.filter((c) => c.command === "set_native_monitor");
  assert.ok(native.length > 0);
  assert.equal(native.at(-1).args.settings.enabled, true);
  // The page no longer takes the audio: the native player drains it.
  const snapshots = app.calls.filter((c) => c.command === "snapshot");
  assert.ok(snapshots.length > 0 && snapshots.every((c) => c.args.audio === false));
  assert.match(app.$("audio-loss").textContent, /再生の途切れ：2 回・再生の遅れ 1\.0 秒・出力 48,000 Hz/);
  // Back to Web Audio: the native player is told to let go.
  app.$("native-output").checked = false;
  app.$("native-output").dispatchEvent(new app.w.Event("change"));
  assert.equal(app.w.localStorage.getItem("jr-clrr.native-output"), "off");
  assert.equal(
    app.calls.filter((c) => c.command === "set_native_monitor").at(-1).args.settings.inactive,
    true,
  );
});
test("Android sends the band layout to the notification once per change", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const layouts = [];
  app.w.JrAndroid = { setReceiving() {}, setBandLayout: (json) => layouts.push(JSON.parse(json)) };
  await app.click("start");
  await app.poll();
  await app.poll();
  assert.equal(layouts.length, 1);
  assert.equal(layouts[0].channels.length, 22);
  assert.deepEqual(Object.keys(layouts[0].channels[0]), ["id", "hz", "label"]);
  assert.equal(layouts[0].channels[0].hz, 352537500);
  assert.ok(layouts[0].channels.every((c, i, all) => i === 0 || all[i - 1].hz < c.hz));
  assert.equal(layouts[0].enabled.length, 22);
});
test("Android layout has the route picker but no search, only the detailed list, a top mute toggle and its own name", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  assert.ok(app.w.document.documentElement.classList.contains("android"));
  assert.equal($("route-open").hidden, false);
  assert.equal($("route-feedback"), null);
  assert.equal($("channel-search").closest("label").hidden, true);
  assert.equal($("view-detailed").closest(".view-switch").hidden, true);
  assert.equal($("channels-table").hidden, false);
  assert.equal($("channels-simple").hidden, true);
  assert.equal(app.w.document.title, "JR-CLRR For Android");
  assert.equal(app.w.document.querySelector(".topbar h1").textContent, "JR-CLRR For Android");
  const mute = $("mute-toggle");
  // In the toolbar, between start/stop and saving.
  assert.equal(mute.previousElementSibling, $("start"));
  assert.equal(mute.nextElementSibling, $("save-toggle"));
  assert.equal($("listen").closest(".listening-control").hidden, true);
  $("listen").checked = true; // the harness starts muted without a change event
  await app.click("start");
  await app.poll();
  assert.equal(mute.getAttribute("aria-pressed"), "false");
  assert.equal(mute.textContent, "音声オン");
  mute.click();
  assert.equal($("listen").checked, false);
  assert.equal(mute.getAttribute("aria-pressed"), "true");
  assert.equal(mute.textContent, "ミュート中");
  mute.click();
  assert.equal($("listen").checked, true);
});
test("Android shows reconnection and restarts a driver that does not answer", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  await app.change("input-kind", "rtl_tcp");
  await app.click("driver-start");
  await app.click("start");
  const launches = () => app.calls.filter((c) => c.command === "start_rtl_driver").slice(1);
  app.setSnapshot({ status: { ...status(), reconnecting: true, reconnect_failures: 0, reconnects: 0 }, audio: [] });
  await app.poll();
  assert.equal($("state").textContent, "再接続中");
  assert.equal($("error").hidden, true);
  assert.equal(launches().length, 0);
  app.setSnapshot({ status: { ...status(), reconnecting: true, reconnect_failures: 1, reconnects: 0 }, audio: [] });
  await app.poll();
  await app.poll();
  assert.equal(launches().length, 1);
  assert.equal(launches()[0].args.port, Number($("port").value));
  app.setSnapshot({ status: { ...status(), reconnecting: false, reconnect_failures: 0, reconnects: 1 }, audio: [] });
  await app.poll();
  assert.equal($("state").textContent, "受信中");
  assert.match($("capture-info").textContent, /自動再接続 1 回/);
});
test("a saving session without any call reports that nothing was saved", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  await app.click("start");
  await app.poll();
  await app.click("record-start");
  await app.poll();
  assert.equal($("recording-state").textContent, "保存中");
  assert.equal($("recording-summary").textContent, "");
  app.setRecording({
    state: "completed", options: { audio: true, raw_frames: false, data_messages: false },
    files: 0, pcm_samples: 0, raw_frames: 0, data_messages: 0, error: null,
    directory: "/storage/emulated/0/Download/JR-CLRR/Recordings/recording-test", discarded: true,
  });
  await app.poll();
  assert.equal($("recording-state").textContent, "通話なし");
  assert.equal($("recording-summary").textContent, "");
  assert.equal($("recording-output").hidden, true);
});
test("the app is based on v1.8 and has no voice decoder choice", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  assert.equal($("voice-decoder"), null);
  assert.match($("about-description").textContent, /v1\.8 をもとにした Android 版$/);
  assert.equal(app.w.document.querySelector(".about-metadata dd").textContent, "v1.8.0");
  await app.click("start");
  const start = app.calls.find((c) => c.command === "start");
  assert.equal("voice_decoder" in start.args.config, false);
});
test("Android built-in driver asks for the dongle before starting", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  const asked = [];
  let answer = "busy";
  app.w.JrAndroid = { setReceiving() {}, requestUsb: () => (asked.push(1), answer) };
  // The dongle is there but cannot be opened (another app has it).
  await app.click("start");
  assert.equal(asked.length, 1);
  assert.equal(app.calls.some((c) => c.command === "start"), false);
  assert.match($("error").textContent, /ドングルを開けません/);
  answer = "asking";
  await app.click("start");
  const start = app.calls.find((c) => c.command === "start");
  assert.equal(start.args.config.input.kind, "usb");
  assert.equal(start.args.config.input.radio.sample_rate, 240000);
  assert.ok(!("host" in start.args.config.input.radio));
});
test("Android lets go of the dongle when reception fails to start after it was opened", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false }, startError: "受信を開始できません" });
  const released = [];
  app.w.JrAndroid = { setReceiving() {}, requestUsb: () => "ok", releaseUsb: () => released.push(1) };
  await app.click("start");
  assert.equal(released.length, 1);
  assert.match(app.$("error").textContent, /受信を開始できません/);
});
test("Android starts without the dongle and waits for it to be plugged in", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  let attached = false;
  app.w.JrAndroid = { setReceiving() {}, requestUsb: () => "none", usbAttached: () => attached };
  await app.change("input-kind", "usb");
  await app.click("start");
  // Not found (or bounced off USB just then): the session starts and waits.
  assert.equal(app.calls.some((c) => c.command === "start"), true);
  // While it waits, it says at once that the dongle is missing.
  app.setSnapshot({ status: { ...status(), state: "starting" }, audio: [] });
  await app.poll();
  assert.equal($("error").textContent, "ドングルが見つかりません。挿すと受信を始めます。");
  assert.equal($("state").textContent, "準備中");
  // Plugged in: reception starts.
  attached = true;
  app.setSnapshot({ status: status(), audio: [] });
  await app.poll();
  assert.equal($("error").hidden, true);
  assert.equal($("state").textContent, "受信中");
  // Never plugged in within the wait: the stopped session says so.
  app.setSnapshot({
    status: { ...status(), running: false, state: "failed", error: "USB: 30 秒待ちましたが、ドングルを使えませんでした。挿さっているか、USB の使用を許可したかを確認してください" },
    audio: [],
  });
  await app.poll();
  assert.equal($("error").textContent, "ドングルを使えませんでした。挿し直して、USB の使用を許可してください。");
});
test("a failed session's error does not come back after switching input or starting again", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  await app.change("input-kind", "rtl_tcp");
  await app.click("start");
  const refused = "RTL-TCP: 127.0.0.1:1234 に接続できません (Connection refused (os error 111))";
  app.setSnapshot({ status: { ...status(), running: false, state: "failed", error: refused }, audio: [] });
  await app.poll();
  // A short message, without the OS error code.
  assert.equal($("error").textContent, "ドライバーに接続できません。ドライバーを起動してください。");
  assert.equal($("state").textContent, "受信エラー");
  // Switching to the built-in driver forgets the dead RTL-TCP session.
  await app.change("input-kind", "usb");
  assert.equal($("error").hidden, true);
  assert.equal($("state").textContent, "停止中");
  const polled = app.calls.filter((c) => c.command === "snapshot").length;
  await app.poll();
  assert.equal(app.calls.filter((c) => c.command === "snapshot").length, polled);
  assert.equal($("error").hidden, true);
  // A USB start that fails shows its own reason, not the old one.
  app.w.JrAndroid = { setReceiving() {}, requestUsb: () => "busy" };
  await app.click("start");
  await app.poll();
  assert.match($("error").textContent, /ドングルを開けません/);
  assert.doesNotMatch($("error").textContent, /RTL-TCP/);
});
test("a lost dongle's error is one plain line, and the version dialog keeps no log or diagnosis", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  for (const id of ["about-copy-log", "about-log", "about-lost", "about-lost-title"]) assert.equal($(id), null);
  let asked = 0;
  app.w.JrAndroid = { setReceiving() {}, requestUsb: () => "ok", usbDiagnosis: () => (asked++, "x") };
  await app.click("start");
  const lost =
    "USB: ドングルから 5 秒間データが届きません［ゲイン変更の 0.4 秒後］（60 秒間待ちましたが、ドングルが戻りませんでした。挿し直してから受信を開始してください）［再接続 3 回失敗: USB: ドングルを初期化できません (control transfer timed out)］";
  app.setSnapshot({ status: { ...status(), running: false, state: "failed", error: lost }, audio: [] });
  await app.poll();
  assert.equal($("error").textContent, "ドングルが外れました。挿し直してから受信を開始してください。");
  assert.equal(asked, 0);
  assert.equal(app.w.localStorage.getItem("jr-clrr.usb-diagnosis"), null);
});
test("Android says at once that the dongle is missing, and the message goes when it is back", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  let attached = false;
  app.w.JrAndroid = { setReceiving() {}, requestUsb: () => "none", usbAttached: () => attached };
  await app.change("input-kind", "usb");
  await app.click("start");
  let now = 1_000_000;
  t.mock.method(app.w.Date, "now", () => now);
  // Waiting at the start.
  app.setSnapshot({ status: { ...status(), state: "starting" }, audio: [] });
  await app.poll();
  assert.equal($("error").hidden, false);
  assert.equal($("error").textContent, "ドングルが見つかりません。挿すと受信を始めます。");
  attached = true;
  now += 1000;
  app.setSnapshot({ status: status(), audio: [] });
  await app.poll();
  assert.equal($("error").hidden, true);
  // Lost while receiving: only the state says so (no error line), and the
  // reconnect cause is not shown either.
  attached = false;
  now += 5000;
  app.setSnapshot({
    status: { ...status(), reconnecting: true, input_stalled: true, source_info: "R828D　RTL-SDR Blog V4" },
    audio: [],
  });
  await app.poll();
  assert.equal($("error").hidden, true);
  assert.equal($("state").textContent, "再接続中");
  assert.doesNotMatch($("capture-info").textContent, /USB|外れ|ゲイン変更/);
  // A poll that fails (e.g. while in the background) changes nothing.
  app.setSnapshot(() => {
    throw new Error("IPC timeout");
  });
  await app.poll();
  assert.equal($("error").hidden, true);
  // Giving up shows the error that stopped reception.
  app.setSnapshot({
    status: { ...status(), running: false, state: "failed", error: "USB: 受信を開始できません" },
    audio: [],
  });
  await app.poll();
  assert.match($("error").textContent, /^ドングルの受信を開始できません/);
  assert.equal($("error").hidden, false);
});
test("saving problems that do not stop the saving are not shown; one that stops it is", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  await app.click("start");
  const saving = { state: "recording", options: { audio: true, raw_frames: false, data_messages: false }, files: 1, pcm_samples: 8000, raw_frames: 0, data_messages: 0, error: null, directory: "/sdcard/x" };
  app.setRecording({ ...saving, warning: "D5 の WAV を確定できませんでした", dropped_events: 12 });
  await app.poll();
  assert.equal($("recording-error").hidden, true);
  assert.equal($("error").hidden, true);
  app.setRecording({ ...saving, state: "failed", error: "保存先に書き込めません" });
  await app.poll();
  assert.equal($("recording-error").hidden, false);
  assert.equal($("recording-error").textContent, "保存先に書き込めません");
});
test("Android has no background notice and does not restart reception by itself", async (t) => {
  const bridge = { lastKill: () => "1\t2", setReceiving() {}, requestUsb: () => "ok" };
  const app = await setup(t, {
    platformInfo: { android: true, soapy: false },
    bridge,
    storage: { "jr-clrr-auto-resume": "on" },
  });
  for (let i = 0; i < 5; i++) await tick();
  assert.equal(app.$("background-notice"), null);
  assert.equal(app.$("background-resume"), null);
  assert.equal(app.calls.filter((c) => c.command === "start").length, 0);
});
test("the title bar shows the time and the screen's name", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  assert.match($("clock").textContent, /^[０-９]{2}時[０-９]{2}分[０-９]{2}秒$/);
  assert.match($("clock").dateTime, /^\d{2}:\d{2}:\d{2}$/);
  assert.equal($("screen-title").textContent, "受信状況");
  $("mode-full").click();
  assert.equal($("screen-title").textContent, "詳細表示");
});
test("volume sliders fill their groove up to the value", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $, w } = app;
  assert.equal($("quick-volume").style.getPropertyValue("--fill"), "70%");
  $("quick-volume").value = "40";
  $("quick-volume").dispatchEvent(new w.Event("input", { bubbles: true }));
  assert.equal($("quick-volume").style.getPropertyValue("--fill"), "40%");
  assert.equal($("volume").style.getPropertyValue("--fill"), "40%");
});
test("the version dialog names the build", async (t) => {
  const app = await setup(t, {
    platformInfo: { android: true, soapy: false, simple: true, name: "JR-CLRR For Android", build: "6ee67ce0123456789abcdef" },
  });
  assert.match(app.$("about-dialog").textContent, /ビルド 6ee67ce(?!0)/);
});
test("volume leveling is on unless turned off", async (t) => {
  const fresh = await setup(t, { platformInfo: { android: true, soapy: false } });
  assert.equal(fresh.$("auto-level").checked, true);
  assert.equal(fresh.$("quick-level").checked, true);
});
test("volume leveling is remembered and raises quiet live audio", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false }, storage: { "jr-clrr.level": "off" } });
  const { $ } = app;
  // The checkbox and the wideband input figure no longer share an id.
  assert.equal($("level").tagName, "DD");
  assert.equal($("auto-level").type, "checkbox");
  assert.equal($("auto-level").checked, false);
  $("listen").checked = true;
  await app.click("start");
  const id = status().selected_channel ?? presets[0].id;
  const quiet = (index) => ({ channel: id, epoch: 0, index, pcm: Array(320).fill(600) });
  app.setSnapshot({ status: { ...status(), selected_channel: id }, audio: [quiet(0), quiet(1)] });
  await app.poll();
  assert.deepEqual(app.playback.slice(-1), [600 / 32768]);
  // Turned on (here from the compact view): later frames play louder.
  $("quick-level").checked = true;
  $("quick-level").dispatchEvent(new app.w.Event("change"));
  assert.equal($("auto-level").checked, true);
  assert.equal(app.w.localStorage.getItem("jr-clrr.level"), "on");
  app.setSnapshot({ status: { ...status(), selected_channel: id }, audio: [quiet(2), quiet(3)] });
  await app.poll();
  assert.ok(app.playback.at(-1) > (600 / 32768) * 2);
});
test("receive targets, the monitored channel and auto-select survive reloading the preset", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  await app.click("route-open");
  app.input("route-search", "甲府 小淵沢");
  [...$("route-results").children].find((n) => !n.hidden).querySelector("input").click();
  await app.click("route-apply");
  assert.equal($("total-enabled").textContent, "4");
  const target = [...$("channels").querySelectorAll(".channel-select")][3];
  target.click();
  const chosen = $("selected-frequency").textContent;
  assert.equal($("auto-select").checked, false);
  const saved = JSON.parse(app.w.localStorage.getItem("jr-clrr.selection.east"));
  assert.equal(saved.enabled.length, 4);
  assert.equal(saved.automatic, false);
  // Leave the preset and come back: as after restarting the app.
  await app.change("region", "west");
  await app.change("region", "east");
  assert.equal($("total-enabled").textContent, "4");
  assert.equal($("selected-frequency").textContent, chosen);
  assert.equal($("auto-select").checked, false);
});
test("main page shows calls in progress, with background saving and the one being heard", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  assert.equal($("recent-list"), null);
  assert.equal($("live-calls-empty").textContent, "受信していません");
  $("listen").checked = true;
  await app.click("start");
  const snapshot = status();
  const [first, second] = snapshot.channels;
  app.setSnapshot({ status: { ...snapshot, active_calls: [first.config.id, second.config.id], selected_channel: first.config.id }, audio: [] });
  await app.poll();
  const calls = () => [...$("live-calls").querySelectorAll(".live-call")];
  assert.equal(calls().length, 2);
  assert.equal($("live-calls-empty").hidden, true);
  assert.match(calls()[0].textContent, /再生中/);
  assert.doesNotMatch($("live-calls").textContent, /REC/);
  app.setRecording({ state: "recording", options: { audio: true, raw_frames: false, data_messages: false }, files: 1, pcm_samples: 8000, raw_frames: 0, data_messages: 0, error: null, directory: "/sdcard/x" });
  await app.poll();
  assert.equal($("live-calls").querySelectorAll(".tag-rec").length, 2);
  // Tapping a call listens to it (manual selection).
  calls()[1].click();
  assert.equal($("auto-select").checked, false);
  assert.match(calls()[1].textContent, /再生中/);
});
test("the measured input rate is shown and flagged when it differs from the setting", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  await app.click("start");
  app.setSnapshot({ status: { ...status(), input_rate: 239990.4 }, audio: [] });
  await app.poll();
  assert.match($("capture-info").textContent, /実測 239,990 S\/s　入力 -10\.0 dBFS$/);
  app.setSnapshot({ status: { ...status(), input_rate: 514285 }, audio: [] });
  await app.poll();
  assert.match($("capture-info").textContent, /実測 514,285 S\/s（設定と違います）　入力 -10\.0 dBFS$/);
  app.setSnapshot({ status: { ...status(), input_rate: 240000, source_info: "R828D　RTL-SDR Blog V4" }, audio: [] });
  await app.poll();
  assert.match($("capture-info").textContent, /実測 240,000 S\/s　R828D　RTL-SDR Blog V4　入力/);
  // Automatic frequency correction appears once it moved.
  app.setSnapshot({ status: { ...status(), frequency_correction_hz: 0 }, audio: [] });
  await app.poll();
  assert.doesNotMatch($("capture-info").textContent, /自動補正/);
  app.setSnapshot({ status: { ...status(), frequency_correction_hz: -232.6 }, audio: [] });
  await app.poll();
  assert.match($("capture-info").textContent, /　周波数 自動補正 −233 Hz　入力/);
  app.setSnapshot({ status: { ...status(), frequency_correction_hz: 120 }, audio: [] });
  await app.poll();
  assert.match($("capture-info").textContent, /　周波数 自動補正 \+120 Hz　入力/);
});
test("no diagnosis panels on Android besides the IQ capture in the version dialog", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  for (const id of ["iq-group", "log-group", "connection-log", "recent-block"])
    assert.equal(app.$(id), null, id);
  assert.equal(app.$("iq-capture-group").closest("dialog")?.id, "about-dialog");
  assert.equal(app.$("iq-capture-group").hidden, false);
});
test("IQ capture saves for the chosen length with progress, then lists, replays and deletes captures", async (t) => {
  const root = "/sdcard/Download/JR-CLRR/Recordings/IQ";
  const iq = (stamp, seconds) => ({
    name: `iq-${stamp}-352603125Hz-240000.wav`,
    path: `${root}/iq-${stamp}-352603125Hz-240000.wav`,
    bytes: 44 + 240000 * 4 * seconds,
    modified: 0,
  });
  const app = await setup(t, {
    platformInfo: { android: false, soapy: true },
    iqFiles: [iq("20261123T061112Z", 10)],
  });
  const { $ } = app;
  // Listed at start, newest first, in Japan time with frequency, rate and size.
  const rows = () => [...$("iq-files").querySelectorAll(".iq-file")];
  assert.equal(rows().length, 1);
  assert.equal(rows()[0].querySelector(".iq-file-name").textContent, "11/23 15:11:12　352.603125 MHz・240 kS/s・9.6 MB");
  // Only while receiving, and without an explanation.
  assert.equal($("iq-capture").disabled, true);
  assert.equal($("iq-capture-hint"), null);
  await app.change("iq-seconds", "30");
  await app.click("start");
  await app.poll();
  assert.equal($("iq-capture").disabled, false);
  // Replaying needs reception stopped.
  assert.equal(rows()[0].querySelector(".iq-replay").disabled, true);
  await app.click("iq-capture");
  const request = app.calls.filter((c) => c.command === "capture_iq").at(-1).args;
  assert.equal(request.seconds, 30);
  assert.equal($("iq-capture").disabled, true);
  assert.equal($("iq-capture").textContent, "保存中…");
  const path = `${root}/iq-20261123T061200Z-352603125Hz-240000.wav`;
  const capture = (state, written, extra = {}) => ({
    status: { ...status(), iq_capture: { state, path, message: null, seconds: 30, written_seconds: written, bytes: 44 + 960000 * written, ...extra } },
    audio: [],
  });
  app.setSnapshot(capture("saving", 12.4));
  await app.poll();
  assert.equal($("iq-capture-status").textContent, "保存中… 残り 18 秒");
  // Finished: the list refreshes.
  app.setSnapshot(capture("saved", 30));
  await app.poll();
  assert.equal(
    $("iq-capture-status").textContent,
    "保存しました（30 秒・28.8 MB） 保存先：/sdcard/Download/JR-CLRR/Recordings/IQ/iq-20261123T061200Z-352603125Hz-240000.wav",
  );
  assert.equal($("iq-capture").disabled, false);
  assert.ok(app.calls.filter((c) => c.command === "list_iq_captures").length >= 2);
  // Stopped: replay switches the input to that file at its centre frequency.
  await app.click("start");
  app.setSnapshot({ status: { ...status(), running: false, state: "stopped" }, audio: [] });
  await app.poll();
  assert.equal(rows()[0].querySelector(".iq-replay").disabled, false);
  $("center").value = "350";
  rows()[0].querySelector(".iq-replay").click();
  assert.equal($("input-kind").value, "wave");
  assert.equal($("path").value, iq("20261123T061112Z", 10).path);
  assert.equal($("center").value, "352.603125");
  assert.match($("iq-capture-status").textContent, /IQ WAV ファイル/);
  // Delete asks for a second press.
  const remove = () => [...rows()[0].querySelectorAll("button")].at(-1);
  remove().click();
  assert.equal(remove().textContent, "もう一度押すと削除");
  assert.equal(app.calls.some((c) => c.command === "delete_iq_capture"), false);
  remove().click();
  await tick();
  await tick();
  assert.equal(app.calls.filter((c) => c.command === "delete_iq_capture").at(-1).args.path, iq("20261123T061112Z", 10).path);
  assert.equal(rows().length, 0);
  assert.equal($("iq-capture-status").textContent, "削除しました");
});
test("a failed or cut-short IQ capture says why", async (t) => {
  const app = await setup(t, { platformInfo: { android: false, soapy: true } });
  const { $ } = app;
  await app.click("start");
  await app.poll();
  await app.click("iq-capture");
  const at = (state, extra) => ({
    status: { ...status(), iq_capture: { state, path: "/x/IQ/iq-a.wav", message: null, seconds: 10, written_seconds: 0, bytes: 0, ...extra } },
    audio: [],
  });
  app.setSnapshot(at("saved", { written_seconds: 4, bytes: 44 + 960000 * 4, message: "保存先への書き込みが追いつかないため途中で止めました" }));
  await app.poll();
  assert.equal(
    $("iq-capture-status").textContent,
    "保存しました（4 秒・3.8 MB）：保存先への書き込みが追いつかないため途中で止めました 保存先：/x/IQ/iq-a.wav",
  );
  await app.click("iq-capture");
  app.setSnapshot(at("failed", { message: "IQ を保存できません：Permission denied" }));
  await app.poll();
  assert.equal($("iq-capture-status").textContent, "IQ を保存できません：Permission denied");
});
test("IQ captures replay on desktop; Android keeps them to send on, without an IQ WAV input", async (t) => {
  const file = { name: "iq-20261123T061112Z-352603125Hz-240000.wav", path: "/r/IQ/iq-20261123T061112Z-352603125Hz-240000.wav", bytes: 9600044, modified: 0 };
  const desktop = await setup(t, { platformInfo: { android: false, soapy: true }, iqFiles: [file] });
  assert.equal(desktop.$("iq-capture-group").hidden, false);
  assert.deepEqual([...desktop.$("iq-files").querySelectorAll("button")].map((b) => b.textContent), ["この IQ で受信", "削除"]);
  const preview = await setup(t, { native: false });
  assert.equal(preview.$("iq-capture-group").hidden, true);
  // Android: the capture, but no IQ WAV input to replay it with, so no
  // replay key (it used to leave no input chosen); a run saved with that
  // input comes back on the built-in driver.
  const preferences = {
    value: {
      version: 1,
      preset_file: null,
      input: { kind: "wave", profile: "east", center: "352.603125", rate: "240000", gain: "", host: "", port: "", ppm: "0", args: "", rx_channel: "0", antenna: "", path: "/sdcard/x/IQ/iq-a.wav" },
      output: { enabled: false, directory: null, audio: true, raw_frames: false, data_messages: false },
    },
  };
  const android = await setup(t, { platformInfo: { android: true, soapy: false }, preferences, configureConnection: false, iqFiles: [file] });
  assert.equal(android.$("iq-capture-group").hidden, false);
  assert.deepEqual([...android.$("iq-files").querySelectorAll("button")].map((b) => b.textContent), ["削除"]);
  assert.equal(android.$("input-kind").querySelector('option[value="wave"]'), null);
  assert.equal(android.$("input-kind").value, "usb");
});
test("Android chooses receive targets by route", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  assert.equal($("total-enabled").textContent, "22");
  await app.click("route-open");
  assert.equal($("route-dialog").open, true);
  app.input("route-search", "甲府 小淵沢");
  [...$("route-results").children].find((n) => !n.hidden).querySelector("input").click();
  await app.click("route-apply");
  assert.equal($("route-dialog").open, false);
  assert.equal($("total-enabled").textContent, "4");
});
test("Mac uses the simplified layout but keeps SoapySDR, pickers and Web Audio", async (t) => {
  const app = await setup(t, {
    configureConnection: false,
    platformInfo: { android: false, soapy: true, simple: true, name: "JR-CLRR For Mac" },
  });
  const { $ } = app;
  const root = app.w.document.documentElement;
  assert.ok(root.classList.contains("simple"));
  assert.equal(root.classList.contains("android"), false);
  assert.equal(app.w.document.title, "JR-CLRR For Mac");
  assert.match($("about-description").textContent, /v1\.8 をもとにした Mac 版$/);
  assert.equal($("voice-decoder"), null);
  assert.match($("about-driver").textContent, /SoapySDR/);
  assert.equal($("route-open").hidden, false);
  assert.equal($("channel-search").closest("label").hidden, true);
  assert.equal($("channels-table").hidden, false);
  assert.ok($("mute-toggle"));
  assert.ok($("input-kind").querySelector('option[value="sdr"]'));
  assert.equal($("input-kind").value, "sdr");
  assert.equal($("driver-group").hidden, true);
  for (const id of ["browse", "record-browse", "preset-browse"])
    assert.equal($(id).hidden, false, id);
  $("listen").checked = true;
  await app.click("start");
  await app.poll();
  assert.equal(app.calls.some((c) => c.command === "set_native_monitor"), false);
  assert.ok(app.calls.filter((c) => c.command === "snapshot").every((c) => !("audio" in c.args)));
});
test("Android plays a test sound through Web Audio without receiving", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  assert.ok(app.$("test-sound"));
  assert.equal(app.$("test-sound-note").hidden, true);
  const before = app.audioSources.length;
  await app.click("test-sound");
  await tick();
  assert.equal(app.calls.some((c) => c.command === "play_test_sound"), false);
  assert.equal(app.audioSources.length, before + 1);
  assert.equal(app.calls.some((c) => c.command === "start"), false);
});
test("Android lists saved recordings newest first, by channel or by session, and plays one", async (t) => {
  const root = "/sdcard/Download/JR-CLRR/Recordings";
  const at = (s) => Date.UTC(2026, 9, 18, 13, 31, s) / 1000;
  const file = (session, name, s, seconds) => ({
    name,
    path: `${root}/${session}/${name}`,
    bytes: 44 + 16000 * seconds,
    modified: at(s),
  });
  const first = "recording-20261018T133100.000Z-001";
  const recordings = [
    {
      name: first,
      directory: `${root}/${first}`,
      root,
      incomplete: false,
      files: [
        file(first, "352606250Hz-000001.wav", 10, 12),
        file(first, "352537500Hz-D5_音声第1波-000001.wav", 40, 3),
        file(first, "352606250Hz-000002.wav", 30, 5),
      ],
    },
  ];
  const app = await setup(t, { platformInfo: { android: true, soapy: false }, recordings });
  const { $ } = app;
  app.w.URL.createObjectURL = () => "blob:recording";
  app.w.URL.revokeObjectURL = () => {};
  assert.equal($("recordings-browser").hidden, false);
  $("recordings-browser").open = true;
  $("recordings-browser").dispatchEvent(new app.w.Event("toggle"));
  await tick();
  await tick();
  assert.equal($("recordings-count").textContent, "1 回の保存　3 件");
  const texts = () => [...$("recordings-list").querySelectorAll(".recording-play")].map((b) => b.textContent);
  // Newest first, with the end time (JST) and the channel name from the file.
  assert.deepEqual(texts(), [
    "▶ 10/18 22:31:40　352.53750 MHz　D5 音声第1波　中央・総武緩行線・横浜線 ほか　#1　3 秒",
    "▶ 10/18 22:31:30　352.60625 MHz　D7 音声第2波　山手線・仙石線 ほか　#2　5 秒",
    "▶ 10/18 22:31:10　352.60625 MHz　D7 音声第2波　山手線・仙石線 ほか　#1　12 秒",
  ]);
  await app.change("recordings-sort", "oldest");
  assert.match(texts()[0], /22:31:10/);
  assert.equal(app.w.localStorage.getItem("jr-clrr.recordings-sort"), "oldest");
  await app.change("recordings-sort", "channel");
  const headings = [...$("recordings-list").querySelectorAll(".recording-heading")].map((h) => h.textContent);
  assert.equal(headings.length, 2);
  assert.match(headings[0], /^352\.53750 MHz/);
  await app.change("recordings-sort", "session");
  assert.match($("recordings-list").querySelector("summary").textContent, /^10\/18 22:31:00　3 件$/);
  $("recordings-list").querySelector(".recording-play").click();
  await tick();
  await tick();
  assert.equal(app.calls.filter((c) => c.command === "read_recording").at(-1).args.path, recordings[0].files[0].path);
  assert.equal($("recordings-player").hidden, false);
  assert.equal($("recordings-player").getAttribute("src") ?? $("recordings-player").src, "blob:recording");
  // "⋮" → 削除 → 削除する deletes that call; the player stops if it was playing.
  const menuButton = () => $("recordings-list").querySelector(".recording-more-actions");
  menuButton().click();
  assert.equal(menuButton().getAttribute("aria-expanded"), "true");
  // Escape and a click elsewhere close it.
  app.w.document.dispatchEvent(new app.w.KeyboardEvent("keydown", { key: "Escape" }));
  assert.equal($("recordings-list").querySelector(".recording-menu"), null);
  menuButton().click();
  app.w.document.body.click();
  assert.equal($("recordings-list").querySelector(".recording-menu"), null);
  menuButton().click();
  $("recordings-list").querySelector(".recording-delete").click();
  assert.match($("recordings-list").querySelector(".recording-menu").textContent, /削除しますか/);
  $("recordings-list").querySelector(".recording-delete-cancel").click();
  assert.equal(app.calls.some((c) => c.command === "delete_recording"), false);
  menuButton().click();
  $("recordings-list").querySelector(".recording-delete").click();
  $("recordings-list").querySelector(".recording-delete-confirm").click();
  await tick();
  await tick();
  assert.equal(app.calls.filter((c) => c.command === "delete_recording").at(-1).args.path, recordings[0].files[0].path);
  assert.equal($("recordings-player").hidden, true);
  assert.equal($("recordings-count").textContent, "1 回の保存　2 件");
  assert.equal($("recordings-status").textContent, "削除しました");
  assert.equal($("recordings-list").querySelectorAll(".recording-play").length, 2);
  // A failure is reported and the list stays.
  app.w.__failDelete = "この録音は削除できませんでした";
  menuButton().click();
  $("recordings-list").querySelector(".recording-delete").click();
  $("recordings-list").querySelector(".recording-delete-confirm").click();
  await tick();
  await tick();
  assert.match($("recordings-status").textContent, /削除できませんでした/);
  assert.equal($("recordings-list").querySelectorAll(".recording-play").length, 2);
});
test("desktop hides the recordings browser", async (t) => {
  const { $ } = await setup(t, { platformInfo: { android: false, soapy: true } });
  assert.equal($("recordings-browser").hidden, true);
});
test("Android reports a missing driver app", async (t) => {
  const app = await setup(t, {
    configureConnection: false,
    platformInfo: { android: true, soapy: false },
    driverError: "RTL-SDR ドライバーを起動できませんでした。",
  });
  await app.click("driver-start");
  assert.equal(app.$("error").hidden, false);
  assert.match(app.$("error").textContent, /ドライバーを起動できませんでした/);
});
test("desktop keeps SoapySDR and pickers and never shows the driver button", async (t) => {
  const app = await setup(t, {
    platformInfo: { android: false, soapy: true },
  });
  const { $ } = app;
  await app.click("start");
  await app.poll();
  assert.equal(
    app.calls.some((c) => c.command === "set_native_monitor"),
    false,
  );
  assert.ok(
    app.calls
      .filter((c) => c.command === "snapshot")
      .every((c) => !("audio" in c.args)),
  );
  await app.click("start");
  assert.ok($("input-kind").querySelector('option[value="sdr"]'));
  assert.equal($("driver-group").hidden, true);
  assert.equal($("mute-toggle"), null);
  assert.equal($("test-sound"), null);
  assert.equal($("voice-decoder"), null);
  assert.equal($("route-open").hidden, false);
  for (const id of ["browse", "record-browse", "preset-browse"])
    assert.equal($(id).hidden, false, id);
});
test("route draft is searchable, cancelable, and only applies explicit receive targets", async (t) => {
  const ui = await setup(t);
  ui.$("channels-simple").children[0].querySelector(".channel-select").click();
  const frequency = ui.$("selected-frequency").textContent;
  await ui.click("route-open");
  assert.equal(ui.$("channels-panel").open, false);
  assert.equal(ui.w.document.activeElement.id, "route-search");
  await ui.click("route-apply");
  assert.equal(ui.$("route-error").hidden, false);
  ui.input("route-search", "甲府 小淵沢");
  const visible = [...ui.$("route-results").children].filter((n) => !n.hidden);
  assert.equal(visible.length, 1);
  visible[0].querySelector("input").click();
  assert.equal(ui.$("route-selected-count").textContent, "1 区間　4 波");
  assert.match(ui.$("route-frequencies").textContent, /352\.61250 MHz/);
  assert.equal(ui.$("total-enabled").textContent, "22");
  ui.input("route-search", "該当なし");
  assert.equal(ui.$("route-no-results").hidden, false);
  assert.equal(ui.$("route-chosen").children.length, 1);
  ui.$("route-search").dispatchEvent(new ui.w.KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  assert.equal(ui.$("route-dialog").open, false);
  assert.equal(ui.$("total-enabled").textContent, "22");
  assert.equal(ui.w.document.activeElement.id, "route-open");
  await ui.click("route-open");
  assert.equal(ui.$("route-chosen").children.length, 0);
  ui.input("route-search", "甲府 小淵沢");
  [...ui.$("route-results").children].find((n) => !n.hidden).querySelector("input").click();
  await ui.click("route-apply");
  assert.equal(ui.$("route-dialog").open, false);
  assert.equal(ui.$("total-enabled").textContent, "4");
  assert.equal(ui.$("selected-frequency").textContent, frequency);
  assert.equal(ui.$("auto-select").checked, false);
  assert.equal(ui.calls.some((c) => c.command === "start"), false);
  await ui.click("route-open");
  assert.equal(ui.$("route-chosen").children.length, 1);
  await ui.click("route-cancel");
  await ui.click("start");
  const start = ui.calls.find((c) => c.command === "start");
  assert.deepEqual(Array.from(start.args.config.channels, (c) => c.frequency_hz), [352581250, 352612500, 352625000, 352662500]);
  await ui.poll();
  await ui.click("route-open");
  assert.equal(ui.$("route-apply").disabled, true);
  assert.equal(ui.$("route-locked").hidden, false);
  await ui.change("route-profile", "central");
  ui.$("route-results").querySelector("input").click();
  await ui.click("route-apply");
  assert.equal(ui.$("region").value, "east");
});

test("route selection switches company after confirmation and supports legacy external presets", async (t) => {
  const legacy = structuredClone(catalog[1]);
  legacy.id = "legacy";
  delete legacy.routes;
  const ui = await setup(t, { presetFiles: { path: "/tmp/legacy.json", catalogs: { "/tmp/legacy.json": [legacy] } } });
  await ui.click("route-open");
  await ui.change("route-profile", "central");
  assert.equal(ui.$("route-common").disabled, true);
  ui.$("route-results").querySelector("input").click();
  assert.equal(ui.$("region").value, "east");
  await ui.click("route-apply");
  assert.equal(ui.$("region").value, "central");
  assert.equal(ui.$("center").value, "352.625000");
  assert.equal(ui.$("total-enabled").textContent, "3");
  assert.equal(ui.calls.some((c) => c.command === "start"), false);
  await ui.click("preset-browse");
  await ui.click("route-open");
  assert.equal(ui.$("route-no-data").hidden, false);
  assert.equal(ui.$("route-apply").disabled, true);
  await ui.click("route-close");
  assert.equal(ui.$("all").disabled, false);
});

test("connection and output preferences survive restart without connecting or recording", async (t) => {
  const preferences = { value: null };
  const first = await setup(t, { preferences, configureConnection: false });
  assert.equal(preferences.value, null);
  first.input("host", "::1");
  first.input("port", "1234");
  first.input("ppm", "-3");
  await first.change("input-kind", "sdr");
  await first.change("region", "central");
  first.input("args", "driver=rtlsdr,serial=fixture");
  first.input("center", "352.626");
  first.input("rate", "1024000");
  first.input("gain", "19.7");
  first.input("rx-channel", "1");
  first.input("antenna", "RX");
  first.input("path", "/tmp/受信.wav");
  first.input("record-directory", "/tmp/受信保存");
  await first.click("output-audio");
  await first.click("output-raw");
  await first.click("output-data");
  assert.equal((await first.closeWindow()).prevented, false);
  assert.equal(preferences.value.version, 1);
  const second = await setup(t, {
    preferences,
    configureConnection: false,
    defaultDirectoryError: "OS folder unavailable",
  });
  for (const [id, value] of Object.entries({
    "input-kind": "sdr",
    region: "central",
    host: "::1",
    port: "1234",
    ppm: "-3",
    args: "driver=rtlsdr,serial=fixture",
    center: "352.626",
    rate: "1024000",
    gain: "19.7",
    "rx-channel": "1",
    antenna: "RX",
    path: "/tmp/受信.wav",
    "record-directory": "/tmp/受信保存",
  }))
    assert.equal(second.$(id).value, value, id);
  assert.equal(second.$("device").value, "driver=rtlsdr,serial=fixture");
  assert.equal(second.$("channels-simple").children.length, 3);
  assert.equal(second.$("output-audio").checked, false);
  assert.equal(second.$("output-raw").checked, true);
  assert.equal(second.$("output-data").checked, true);
  assert.equal(second.$("recording-error").hidden, true);
  assert.equal(
    second.calls.some((c) =>
      [
        "start",
        "start_recording",
        "devices",
        "save_preferences",
        "default_recording_directory",
      ].includes(c.command),
    ),
    false,
  );
});
test("saving remains enabled across reception stops and restart, and an explicit saving stop persists", async (t) => {
  const preferences = { value: null };
  const first = await setup(t, { preferences });
  await first.click("start");
  await first.poll();
  await first.click("record-start");
  assert.equal(preferences.value.output.enabled, true);
  await first.click("start");
  assert.equal(preferences.value.output.enabled, true);
  assert.equal(first.$("record-stop").textContent, "保存を無効にする");

  await first.click("start");
  await first.poll();
  assert.equal(first.$("recording-state").textContent, "保存中");
  assert.equal(
    first.calls.filter((c) => c.command === "start_recording").length,
    2,
  );
  await first.closeWindow();

  const second = await setup(t, { preferences, configureConnection: false });
  assert.equal(second.$("recording-state").textContent, "保存待機");
  assert.equal(
    second.calls.some((c) => ["start", "start_recording"].includes(c.command)),
    false,
  );
  await second.click("start");
  second.setSnapshot({ status: { ...status(), state: "starting" }, audio: [] });
  await second.poll();
  assert.equal(second.calls.some((c) => c.command === "start_recording"), false);
  second.setSnapshot({ status: status(), audio: [] });
  await second.poll();
  await second.poll();
  assert.equal(
    second.calls.filter((c) => c.command === "start_recording").length,
    1,
  );
  assert.equal(second.$("recording-state").textContent, "保存中");
  await second.click("record-stop");
  assert.equal(preferences.value.output.enabled, false);
  assert.equal(second.$("start").textContent, "受信を停止");
  const third = await setup(t, { preferences, configureConnection: false });
  await third.click("start");
  await third.poll();
  assert.equal(third.calls.some((c) => c.command === "start_recording"), false);
});

test("restored saving can be disabled before reception without touching the recorder", async (t) => {
  const first = await setup(t);
  await first.click("start");
  await first.poll();
  await first.click("record-start");
  const second = await setup(t, {
    preferences: first.preferences,
    configureConnection: false,
  });
  assert.equal(second.$("record-stop").disabled, false);
  await second.click("record-stop");
  assert.equal(first.preferences.value.output.enabled, false);
  assert.equal(second.$("recording-state").textContent, "未保存");
  assert.equal(
    second.calls.some((c) =>
      ["start_recording", "stop_recording"].includes(c.command),
    ),
    false,
  );
  await second.click("start");
  await second.poll();
  assert.equal(second.calls.some((c) => c.command === "start_recording"), false);
});

test("automatic saving errors do not loop or stop reception, and EOF retains the saved choice", async (t) => {
  const first = await setup(t);
  await first.click("start");
  await first.poll();
  await first.click("record-start");
  first.setSnapshot({
    status: {
      ...status(),
      running: false,
      state: "completed",
      recording: { state: "completed", files: 0, pcm_samples: 0, error: null },
    },
    audio: [],
  });
  await first.poll();
  assert.equal(first.preferences.value.output.enabled, true);
  const second = await setup(t, {
    preferences: first.preferences,
    recordingError: "書き込めません",
  });
  await second.click("start");
  await second.poll();
  await second.poll();
  assert.equal(
    second.calls.filter((c) => c.command === "start_recording").length,
    1,
  );
  assert.equal(second.$("recording-error").hidden, false);
  assert.equal(second.$("start").textContent, "受信を停止");
  assert.equal(first.preferences.value.output.enabled, true);
  await second.click("record-stop");
  assert.equal(first.preferences.value.output.enabled, false);
});

test("editing during an in-flight save and closing waits for the latest settings", async (t) => {
  const preferences = { value: null };
  const ui = await setup(t, { preferences, configureConnection: false });
  let release;
  preferences.beforeSave = () =>
    new Promise((resolve) => {
      release = resolve;
    });
  ui.input("host", "127.0.0.1");
  await tick();
  ui.input("port", "1234");
  ui.input("record-directory", "/tmp/latest");
  let closed = false;
  const closing = ui.closeWindow().then(() => {
    closed = true;
  });
  await tick();
  assert.equal(closed, false);
  assert.equal(preferences.value, null);
  preferences.beforeSave = null;
  release();
  await closing;
  assert.equal(preferences.value.input.port, "1234");
  assert.equal(preferences.value.output.directory, "/tmp/latest");
  assert.equal(
    ui.calls.filter((c) => c.command === "save_preferences").length,
    2,
  );
});
test("preference errors stay visible and can be retried without overwriting unread settings", async (t) => {
  const preferences = {
    value: null,
    loadError: "設定ファイルを確認してください",
  };
  const ui = await setup(t, { preferences, configureConnection: false });
  assert.equal(ui.$("preferences-error").hidden, false);
  assert.equal(ui.$("preferences-retry").textContent, "設定を再読み込み");
  ui.input("host", "127.0.0.1");
  ui.input("port", "1234");
  await tick();
  assert.equal(
    ui.calls.some((c) => c.command === "save_preferences"),
    false,
  );
  preferences.loadError = null;
  await ui.click("preferences-retry");
  assert.equal(ui.$("preferences-error").hidden, true);
  preferences.saveError = "空き容量を確認してください";
  ui.input("port", "1235");
  await tick();
  assert.equal(ui.$("preferences-error").hidden, false);
  assert.equal(ui.$("preferences-retry").textContent, "保存を再試行");
  assert.equal(preferences.value, null);
  assert.equal(ui.$("recording-error").hidden, true);
  preferences.saveError = null;
  await ui.click("preferences-retry");
  assert.equal(preferences.value.input.port, "1235");
  assert.equal(ui.$("preferences-error").hidden, true);
});
test("folder picker choices and intentionally cleared fields persist, and device scans preserve saved arguments", async (t) => {
  const preferences = { value: null };
  const ui = await setup(t, {
    preferences,
    configureConnection: false,
    devices: [{ label: "Other device", args: "driver=other" }],
  });
  ui.input("args", "driver=rtlsdr,serial=saved");
  await ui.change("input-kind", "sdr");
  await ui.click("scan");
  assert.equal(ui.$("args").value, "driver=rtlsdr,serial=saved");
  assert.equal(ui.$("device").value, "driver=rtlsdr,serial=saved");
  await ui.click("record-browse");
  await tick();
  assert.equal(preferences.value.output.directory, "/tmp/recordings");
  ui.input("record-directory", "");
  ui.input("port", "");
  await ui.closeWindow();
  const next = await setup(t, { preferences, configureConnection: false });
  assert.equal(next.$("record-directory").value, "");
  assert.equal(next.$("port").value, "");
  assert.equal(
    next.calls.some((c) => c.command === "default_recording_directory"),
    false,
  );
});
function externalCatalog() {
  return ["central", "east"].map((id) => ({
    ...structuredClone(catalog.find((p) => p.id === id)),
    id: `custom-${id}`,
    label: `外部 ${id}`,
  }));
}
test("external JSON selection persists custom profiles and supplies the receiving channels after restart", async (t) => {
  const preferences = { value: null };
  const path = "/tmp/プリセット/路線.json";
  const presetFiles = { path, catalogs: { [path]: externalCatalog() } };
  const ui = await setup(t, {
    preferences,
    presetFiles,
    configureConnection: false,
  });
  assert.equal(ui.$("preset-settings").open, false);
  await ui.click("preset-browse");
  assert.equal(ui.$("preset-path").textContent, path);
  assert.equal(ui.$("preset-source").textContent, "外部 JSON");
  assert.equal(ui.$("region").value, "custom-central");
  assert.equal(ui.$("region").options.length, 2);
  assert.equal(ui.$("channels-simple").children.length, 3);
  assert.equal(ui.$("center").value, "352.625000");
  assert.equal(ui.$("preset-error").hidden, true);
  await ui.change("region", "custom-east");
  ui.input("center", "352.604");
  ui.input("rate", "1024000");
  await ui.closeWindow();
  assert.equal(preferences.value.preset_file, path);
  assert.equal(preferences.value.input.profile, "custom-east");
  const next = await setup(t, {
    preferences,
    presetFiles,
    configureConnection: false,
  });
  assert.equal(next.$("region").value, "custom-east");
  assert.equal(next.$("center").value, "352.604");
  assert.equal(next.$("rate").value, "1024000");
  assert.equal(next.$("channels-simple").children.length, 22);
  assert.equal(
    next.calls.some((c) =>
      ["start", "start_recording", "save_preferences"].includes(c.command),
    ),
    false,
  );
  next.input("host", "127.0.0.1");
  next.input("port", "1234");
  await next.click("start");
  const started = next.calls.find((c) => c.command === "start");
  assert.deepEqual(
    started.args.config.channels.map((c) => c.frequency_hz),
    presetFiles.catalogs[path][1].channels.map((c) => c.frequency_hz),
  );
  for (const id of ["preset-browse", "preset-reload", "preset-builtin"])
    assert.equal(next.$(id).disabled, true);
  await next.click("start");
  await next.click("preset-builtin");
  assert.equal(preferences.value.preset_file, null);
  assert.equal(next.$("region").options.length, 3);
  assert.equal(next.$("region").value, "east");
  assert.equal(next.$("preset-path").hidden, true);
});
test("cancelled or invalid external files preserve the active catalog, while reload applies edited content", async (t) => {
  const path = "/tmp/custom.json";
  const presetFiles = { path: null, catalogs: { [path]: externalCatalog() } };
  const ui = await setup(t, { presetFiles });
  const before = structuredClone(ui.preferences.value);
  await ui.click("preset-browse");
  assert.deepEqual(ui.preferences.value, before);
  presetFiles.path = path;
  await ui.click("preset-browse");
  ui.input("center", "352.626");
  await ui.click("all");
  await tick();
  const saved = structuredClone(ui.preferences.value);
  presetFiles.catalogs[path] = new Error("帯域に収まりません");
  await ui.click("preset-reload");
  assert.match(ui.$("preset-error").textContent, /帯域に収まりません/);
  assert.equal(ui.$("preset-settings").open, true);
  assert.equal(ui.$("region").value, "custom-central");
  assert.equal(ui.$("center").value, "352.626");
  assert.equal(ui.$("total-enabled").textContent, "0");
  assert.deepEqual(ui.preferences.value, saved);
  presetFiles.path = "/tmp/other-missing.json";
  await ui.click("preset-browse");
  assert.deepEqual(ui.preferences.value, saved);
  assert.equal(ui.$("preset-path").textContent, path);
  presetFiles.catalogs[path] = externalCatalog();
  presetFiles.catalogs[path][0].label = "更新済み <script>";
  await ui.click("preset-reload");
  assert.equal(
    ui.$("region").selectedOptions[0].textContent,
    "更新済み <script>",
  );
  assert.equal(ui.$("region").querySelector("script"), null);
  // The receive targets chosen for this preset (none) are kept on reload.
  assert.equal(ui.$("total-enabled").textContent, "0");
  assert.equal(ui.$("center").value, "352.625000");
  assert.equal(ui.$("preset-error").hidden, true);
});
test("missing saved catalogs block reception and can recover without losing saved tuning or connection settings", async (t) => {
  const path = "/tmp/saved.json";
  const presetFiles = { path, catalogs: { [path]: externalCatalog() } };
  const first = await setup(t, { presetFiles });
  await first.click("preset-browse");
  first.input("center", "352.626");
  await first.closeWindow();
  const preferences = first.preferences;
  delete presetFiles.catalogs[path];
  const ui = await setup(t, {
    presetFiles,
    preferences,
    configureConnection: false,
  });
  assert.equal(ui.$("start").disabled, true);
  assert.equal(ui.$("region").disabled, true);
  assert.equal(ui.$("channels-simple").children.length, 0);
  assert.equal(ui.$("preset-error").hidden, false);
  assert.equal(ui.$("channels-panel").open, true);
  assert.equal(ui.$("preset-path").textContent, path);
  await ui.click("start");
  assert.equal(
    ui.calls.some((c) => c.command === "start"),
    false,
  );
  ui.input("port", "1235");
  await tick();
  assert.equal(preferences.value.preset_file, path);
  assert.equal(preferences.value.input.profile, "custom-central");
  presetFiles.catalogs[path] = externalCatalog();
  await ui.click("preset-reload");
  assert.equal(ui.$("start").disabled, false);
  assert.equal(ui.$("center").value, "352.626");
  assert.equal(ui.$("port").value, "1235");
  assert.equal(ui.$("preset-error").hidden, true);
  delete presetFiles.catalogs[path];
  const missingAgain = await setup(t, {
    presetFiles,
    preferences,
    configureConnection: false,
  });
  await missingAgain.click("preset-builtin");
  assert.equal(missingAgain.$("start").disabled, false);
  assert.equal(missingAgain.$("region").value, "east");
  assert.equal(preferences.value.preset_file, null);
});
test("loading locks receiving controls and a removed saved profile selects and persists the first available profile", async (t) => {
  const path = "/tmp/edited.json";
  let release;
  const presetFiles = {
    path,
    catalogs: {
      [path]: () =>
        new Promise((resolve) => {
          release = resolve;
        }),
    },
  };
  const ui = await setup(t, { presetFiles });
  await ui.click("preset-browse");
  for (const id of ["preset-browse", "region", "start"])
    assert.equal(ui.$(id).disabled, true);
  assert.equal(ui.$("preset-settings").getAttribute("aria-busy"), "true");
  release(externalCatalog());
  await tick();
  await ui.closeWindow();
  presetFiles.catalogs[path] = externalCatalog().slice(1);
  const next = await setup(t, {
    presetFiles,
    preferences: ui.preferences,
    configureConnection: false,
  });
  assert.equal(next.$("region").value, "custom-east");
  assert.equal(next.$("center").value, "352.603125");
  assert.match(next.$("preset-status").textContent, /先頭/);
  await next.closeWindow();
  assert.equal(ui.preferences.value.input.profile, "custom-east");
});
test("automatic selection plays the returned channel while a manual choice pins both views", async (t) => {
  // Exact samples: without leveling.
  const ui = await setup(t, { storage: { "jr-clrr.level": "off" } });
  assert.equal(ui.$("channels-panel").open, false);
  assert.equal(ui.$("monitor-panel").open, false);
  assert.equal(ui.$("auto-select").checked, true);
  ui.$("listen").checked = true;
  await ui.click("start");
  const next = status();
  next.selected_channel = presets[1].id;
  next.active_calls = [presets[1].id, presets[0].id];
  ui.setSnapshot({
    status: next,
    audio: [
      {
        channel: presets[1].id,
        epoch: 0,
        index: 0,
        pcm: Array(320).fill(8000),
      },
    ],
  });
  await ui.poll();
  assert.equal(ui.$("selected-frequency").textContent, "352.54375");
  assert.match(ui.$("monitor-summary").textContent, /352\.54375 MHz/);
  assert.equal(ui.$("message-channel").textContent, ui.$("monitor-summary").textContent);
  assert.equal(ui.$("monitor-panel").open, false);
  assert.deepEqual(ui.playback, [8000 / 32768]);
  assert.equal(
    ui.$("channels-simple").children[1].querySelector(".compact-state")
      .textContent,
    "通話中",
  );
  assert.equal(
    ui.calls.filter((c) => c.command === "snapshot").at(-1).args.automatic,
    true,
  );
  ui.$("channels-simple").children[0].querySelector(".channel-select").click();
  assert.equal(ui.$("auto-select").checked, false);
  await ui.poll(); // even an automatic recommendation cannot overwrite manual mode
  assert.equal(ui.$("selected-frequency").textContent, "352.53750");
  assert.equal(
    ui.calls.filter((c) => c.command === "snapshot").at(-1).args.automatic,
    false,
  );
  assert.deepEqual(ui.playback, [8000 / 32768]);
  await ui.click("auto-select");
  await ui.poll();
  assert.equal(ui.$("selected-frequency").textContent, "352.54375");
  assert.equal(
    ui
      .$("channels")
      .children[1].querySelector(".channel-select")
      .getAttribute("aria-pressed"),
    "true",
  );
});
test("a delayed audio snapshot does not stop the playing frame or insert a new startup delay", async (t) => {
  const ui = await setup(t);
  await ui.click("listen");
  await ui.click("start");
  const burst = (first) => ({
    status: status(),
    audio: Array.from({ length: 4 }, (_, i) => ({
      channel: presets[0].id,
      epoch: 0,
      index: first + i,
      pcm: Array(320).fill(8000),
    })),
  });
  ui.setSnapshot(burst(0));
  await ui.poll();
  const tail = ui.audioSources.at(-1);
  const end = tail.at + tail.buffer.duration / tail.playbackRate.value;
  // IPC/timer delay leaves 10 ms queued: this is not a buffer underrun.
  ui.setAudioTime(end - 0.01);
  ui.setSnapshot(burst(4));
  await ui.poll();
  assert.equal(ui.audioSources.length, 8);
  assert.ok(ui.audioSources.every((node) => !node.stopped));
  assert.ok(Math.abs(ui.audioSources[4].at - end) < 1e-9);
});

test("pinning the playing channel and a stale automatic reply preserve its audio", async (t) => {
  const ui = await setup(t);
  await ui.click("listen");
  await ui.click("start");
  ui.setSnapshot({
    status: status(),
    audio: [
      {
        channel: presets[0].id,
        epoch: 0,
        index: 0,
        pcm: Array(320).fill(8000),
      },
    ],
  });
  await ui.poll();
  let deliver;
  ui.setSnapshot(
    () =>
      new Promise((resolve) => {
        deliver = resolve;
      }),
  );
  const polling = ui.poll();
  await tick();
  ui.$("channels-simple").children[0].querySelector(".channel-select").click();
  assert.equal(ui.$("auto-select").checked, false);
  assert.ok(ui.audioSources.every((node) => !node.stopped));
  deliver({ status: { ...status(), selected_channel: presets[1].id }, audio: [] });
  await polling;
  assert.ok(ui.audioSources.every((node) => !node.stopped));
  await ui.click("listen");
  assert.ok(ui.audioSources.every((node) => node.stopped));
  assert.equal(ui.$("audio-state").textContent, "消音中");
});

test("snapshot work counts toward the polling period rather than extending it", async (t) => {
  const ui = await setup(t);
  await ui.click("start");
  let time = 0;
  ui.w.performance.now = () => time;
  ui.setSnapshot(() => {
    time += 75;
    return { status: status(), audio: [] };
  });
  await ui.poll();
  assert.equal(ui.pollDelays.at(-1), 105);
  ui.setSnapshot(() => {
    time += 250;
    return { status: status(), audio: [] };
  });
  await ui.poll();
  assert.equal(ui.pollDelays.at(-1), 20);
});

test("manual selection rejects an automatic snapshot already in flight", async (t) => {
  const ui = await setup(t);
  await ui.click("start");
  let deliver;
  ui.setSnapshot(
    () =>
      new Promise((resolve) => {
        deliver = resolve;
      }),
  );
  const polling = ui.poll();
  await tick();
  ui.$("channels").children[2].querySelector(".channel-select").click();
  deliver({
    status: {
      ...status([message("late")]),
      selected_channel: presets[1].id,
      active_calls: [presets[1].id],
    },
    audio: [],
  });
  await polling;
  assert.equal(ui.$("selected-frequency").textContent, "352.55000");
  assert.equal(ui.$("auto-select").checked, false);
  assert.equal(ui.$("messages").textContent.includes("late"), false);
  assert.equal(
    ui
      .$("channels-simple")
      .children[2].querySelector(".channel-select")
      .getAttribute("aria-pressed"),
    "true",
  );
});
test("JSONL outputs can be selected without audio and empty output choices are rejected", async (t) => {
  const ui = await setup(t);
  await ui.click("start");
  await ui.poll();
  ui.$("recording-settings").open = true;
  await ui.click("output-audio");
  await ui.click("record-start");
  assert.match(ui.$("recording-error").textContent, /1 つ以上/);
  assert.equal(
    ui.calls.some((c) => c.command === "start_recording"),
    false,
  );
  assert.equal(ui.w.document.activeElement.id, "output-audio");
  await ui.click("output-raw");
  await ui.click("output-data");
  await ui.click("record-start");
  const args = ui.calls.find((c) => c.command === "start_recording").args;
  assert.deepEqual(JSON.parse(JSON.stringify(args.options)), {
    audio: false,
    raw_frames: true,
    data_messages: true,
    min_clip_ms: 1000,
    join_resync_ms: 2000,
    channel_names: true,
  });
  assert.equal(ui.$("output-data").matches(":disabled"), true);
  ui.$("recording-settings").open = false;
  assert.equal(ui.$("record-stop").disabled, false);
  ui.setRecording({
    state: "recording",
    files: 0,
    pcm_samples: 0,
    raw_frames: 17,
    data_messages: 6,
    error: null,
  });
  await ui.poll();
  assert.match(
    ui.$("recording-summary").textContent,
    /生フレーム 17 件.*データ電文 6 件/,
  );
  await ui.click("record-stop");
  assert.equal(ui.$("output-data").matches(":disabled"), false);
  assert.equal(ui.$("start").textContent, "受信を停止");
});
test("configuration load failure shows an error and blocks starting", async (t) => {
  const ui = await setup(t, { catalogError: "設定の検証に失敗しました" });
  assert.match(ui.$("error").textContent, /設定の検証に失敗しました/);
  assert.equal(ui.$("error").hidden, false);
  assert.equal(ui.$("start").disabled, true);
  assert.equal(ui.$("region").disabled, true);
  await ui.click("start");
  assert.equal(
    ui.calls.some((c) => c.command === "start"),
    false,
  );
});
test("about dialog shows product and author, restores focus, and leaves reception and recording running", async (t) => {
  const ui = await setup(t);
  const dialog = ui.$("about-dialog");
  assert.equal(dialog.tagName, "DIALOG");
  assert.equal(dialog.getAttribute("aria-labelledby"), "about-title");
  assert.equal(dialog.open, false);
  assert.doesNotMatch(
    ui.w.document.querySelector("footer").textContent,
    /Author|KIRISHIKI|protonmail/,
  );
  assert.match(dialog.textContent, /JR Conventional-line Radio Receiver/);
  assert.match(dialog.textContent, /JR 在来線デジタル列車無線受信アプリ/);
  assert.match(dialog.textContent, /v1\.8\.0/);
  assert.match(dialog.textContent, /KIRISHIKI Yudai/);
  assert.equal(
    dialog.querySelector("a").getAttribute("href"),
    "mailto:yudai.kirishiki@protonmail.com",
  );
  await ui.click("start");
  await ui.poll();
  await ui.click("record-start");
  const commands = ui.calls.length;
  await ui.click("about-open");
  assert.equal(dialog.open, true);
  assert.deepEqual(ui.modalCalls, ["showModal"]);
  assert.equal(ui.w.document.activeElement.id, "about-close");
  // Opening it only reads the IQ capture list shown in it.
  assert.deepEqual(
    ui.calls.slice(commands).map((c) => c.command),
    ["list_iq_captures"],
  );
  await ui.poll();
  assert.equal(ui.$("state").textContent, "受信中");
  assert.equal(ui.$("recording-state").textContent, "保存中");
  await ui.click("about-close");
  assert.equal(dialog.open, false);
  assert.equal(ui.w.document.activeElement.id, "about-open");
  assert.equal(ui.$("start").textContent, "受信を停止");
  assert.equal(ui.$("record-stop").disabled, false);
  assert.equal(
    ui.calls.some(
      (c) => c.command === "stop" || c.command === "stop_recording",
    ),
    false,
  );
  await ui.click("about-open");
  dialog.close(); // The browser also closes this way after native Escape handling.
  assert.equal(ui.w.document.activeElement.id, "about-open");
});
test("browser preview loads the same structured configuration and can switch profiles", async (t) => {
  const ui = await setup(t, { native: false });
  assert.equal(ui.$("channels").children.length, 22);
  await ui.change("region", "west");
  assert.equal(ui.$("channels").children.length, 19);
  assert.equal(ui.$("center").value, "352.603125");
  assert.equal(ui.$("start").disabled, true);
  assert.equal(ui.$("record-start").disabled, true);
  assert.equal(ui.$("record-browse").disabled, true);
  assert.equal(ui.calls.length, 0);
  await ui.click("about-open");
  assert.equal(ui.$("about-dialog").open, true);
  assert.equal(ui.calls.length, 0);
});

test("simple and detailed views share selection, receive targets, filtering and live state", async (t) => {
  const ui = await setup(t);
  const tiles = ui.$("channels-simple").children;
  const detailed = ui.$("channels").children;
  assert.equal(tiles.length, 22);
  assert.equal(ui.$("channels-simple").hidden, false);
  assert.equal(ui.$("channels-table").hidden, true);
  assert.equal(ui.$("view-simple").getAttribute("aria-pressed"), "true");
  assert.equal(ui.$("view-detailed").getAttribute("aria-pressed"), "false");
  assert.match(tiles[1].querySelector("button").textContent, /352\.54375 MHz/);
  tiles[0].querySelector("input").click();
  tiles[1].querySelector("button").click();
  assert.equal(tiles[0].querySelector(".compact-state").textContent, "対象外");
  assert.equal(detailed[0].querySelector("input").checked, false);
  assert.equal(ui.$("selected-frequency").textContent, "352.54375");

  const calls = ui.calls.length;
  await ui.click("view-detailed");
  assert.equal(ui.calls.length, calls);
  assert.equal(ui.$("channels-simple").hidden, true);
  assert.equal(ui.$("channels-table").hidden, false);
  assert.equal(
    detailed[1].querySelector("button").getAttribute("aria-pressed"),
    "true",
  );
  assert.equal(ui.$("selected-frequency").textContent, "352.54375");
  ui.input("channel-search", "D1");
  assert.ok(Array.from(tiles).some((r) => r.hidden));
  assert.deepEqual(
    Array.from(tiles, (r) => r.hidden),
    Array.from(detailed, (r) => r.hidden),
  );
  await ui.click("view-simple");
  assert.equal(ui.$("view-simple").getAttribute("aria-pressed"), "true");
  assert.equal(ui.$("view-detailed").getAttribute("aria-pressed"), "false");
  await ui.click("start");
  assert.equal(
    ui.calls.find((c) => c.command === "start").args.config.channels.length,
    21,
  );

  const live = status([message("表示を切り替えても残る電文")]);
  live.channels[1].status.messages = live.channels[0].status.messages;
  live.channels[1].status.voice_frames = 7;
  live.channels[2].error = "この波で受信エラー";
  ui.setSnapshot({ status: live, audio: [] });
  await ui.poll();
  assert.equal(tiles[0].querySelector(".compact-state").textContent, "対象外");
  assert.equal(tiles[1].querySelector(".compact-state").textContent, "同期");
  assert.equal(tiles[2].querySelector(".compact-state").textContent, "エラー");
  assert.equal(tiles[3].querySelector(".compact-state").textContent, "探索");
  for (const input of ui.$("channels-simple").querySelectorAll("input"))
    assert.equal(input.disabled, true);
  await ui.click("record-start");
  await ui.click("pause-messages");
  const beforeSwitch = ui.calls.length;
  await ui.click("view-detailed");
  assert.equal(ui.calls.length, beforeSwitch);
  assert.equal(ui.$("recording-state").textContent, "保存中");
  assert.equal(ui.$("record-stop").disabled, false);
  assert.match(ui.$("messages").textContent, /表示を切り替えても残る電文/);
  assert.equal(ui.$("pause-messages").getAttribute("aria-pressed"), "true");
  assert.equal(detailed[1].querySelectorAll(".numeric")[0].textContent, "7");
  assert.equal(detailed[1].querySelector("input").disabled, true);
  await ui.click("start");
  assert.equal(tiles[1].querySelector(".compact-state").textContent, "停止");
  await ui.change("region", "central");
  assert.equal(ui.$("channels-simple").children.length, 3);
  assert.equal(ui.$("channels").children.length, 3);
  assert.equal(ui.$("channels-table").hidden, false);
});
test("recording settings collapse without hiding start, stop or errors", async (t) => {
  const ui = await setup(t);
  const settings = ui.$("recording-settings");
  assert.equal(settings.open, false);
  assert.equal(settings.contains(ui.$("record-start")), false);
  assert.equal(settings.contains(ui.$("record-stop")), false);
  assert.equal(settings.contains(ui.$("recording-error")), false);
  settings.querySelector("summary").click();
  assert.equal(settings.open, true);
  settings.querySelector("summary").click();
  assert.equal(settings.open, false);
  await ui.click("start");
  await ui.poll();
  await ui.click("record-start");
  await ui.poll();
  assert.equal(settings.open, false);
  assert.equal(ui.$("recording-state").textContent, "保存中");
  assert.equal(ui.$("record-stop").disabled, false);
  await ui.click("record-stop");
  assert.equal(settings.open, false);
  assert.equal(ui.$("recording-state").textContent, "保存完了");
  settings.open = true;
  ui.input("record-directory", "");
  settings.open = false;
  await ui.click("record-start");
  assert.equal(settings.open, true);
  assert.equal(ui.w.document.activeElement.id, "record-directory");
  assert.equal(ui.$("recording-error").hidden, false);
});
test("recording starts with the OS default folder without a picker and preserves a custom choice", async (t) => {
  const ui = await setup(t);
  assert.equal(ui.$("record-directory").value, defaultRecordingDirectory);
  await ui.click("start");
  await ui.poll();
  await ui.click("record-start");
  assert.deepEqual(
    JSON.parse(
      JSON.stringify(
        ui.calls.find((c) => c.command === "start_recording").args,
      ),
    ),
    {
      directory: defaultRecordingDirectory,
      options: { audio: true, raw_frames: false, data_messages: false, min_clip_ms: 1000, join_resync_ms: 2000, channel_names: true },
    },
  );
  assert.equal(ui.$("recording-state").textContent, "保存中");
  assert.equal(
    ui.calls.some((c) => c.command === "plugin:dialog|open"),
    false,
  );
  await ui.click("record-stop");
  await ui.click("start");
  ui.input("record-directory", "/tmp/受信録音");
  await ui.change("region", "central");
  await ui.click("start");
  await ui.poll();
  assert.equal(ui.$("record-directory").value, "/tmp/受信録音");
  await ui.click("record-start");
  assert.equal(
    ui.calls.filter((c) => c.command === "start_recording").at(-1).args
      .directory,
    "/tmp/受信録音",
  );
});
test("failure to resolve the default folder allows reception and a manual recording destination", async (t) => {
  const ui = await setup(t, {
    defaultDirectoryError:
      "初期保存先を取得できません。保存先フォルダーを選択してください。",
  });
  assert.equal(ui.$("record-directory").value, "");
  assert.equal(ui.$("recording-error").hidden, false);
  assert.match(ui.$("recording-error").textContent, /保存先フォルダーを選択/);
  assert.equal(ui.$("start").disabled, false);
  assert.equal(ui.$("record-browse").disabled, false);
  await ui.click("record-browse");
  assert.equal(ui.$("recording-error").hidden, true);
  await ui.click("start");
  await ui.poll();
  await ui.click("record-start");
  assert.equal(ui.$("recording-state").textContent, "保存中");
  assert.equal(
    ui.calls.find((c) => c.command === "start_recording").args.directory,
    "/tmp/recordings",
  );
});
test("recording validates its folder, is independent of monitoring, and stops without stopping reception", async (t) => {
  const ui = await setup(t);
  assert.equal(ui.$("record-start").disabled, true);
  await ui.click("start");
  assert.equal(ui.$("record-start").disabled, true);
  await ui.poll();
  ui.input("record-directory", "");
  await ui.click("record-start");
  assert.equal(ui.$("record-directory").getAttribute("aria-invalid"), "true");
  assert.equal(ui.w.document.activeElement.id, "record-directory");
  assert.equal(
    ui.calls.some((c) => c.command === "start_recording"),
    false,
  );
  await ui.click("record-browse");
  assert.equal(
    ui.calls.find((c) => c.command === "plugin:dialog|open").args.options
      .directory,
    true,
  );
  await ui.click("record-start");
  assert.deepEqual(
    JSON.parse(
      JSON.stringify(
        ui.calls.find((c) => c.command === "start_recording").args,
      ),
    ),
    {
      directory: "/tmp/recordings",
      options: { audio: true, raw_frames: false, data_messages: false, min_clip_ms: 1000, join_resync_ms: 2000, channel_names: true },
    },
  );
  assert.equal(ui.$("recording-state").textContent, "保存中");
  assert.equal(ui.$("record-directory").disabled, true);
  assert.equal(ui.$("record-browse").disabled, true);
  assert.equal(ui.w.document.activeElement.id, "record-stop");
  ui.$("channels-simple").querySelectorAll("button")[1].click();
  ui.$("listen").dispatchEvent(new ui.w.Event("change")); // remains muted
  ui.input("channel-search", "D1");
  assert.equal(
    ui.calls.some((c) => c.command === "stop_recording"),
    false,
  );
  ui.setRecording({
    state: "recording",
    files: 2,
    pcm_samples: 8000,
    error: null,
    directory: "/tmp/recordings/recording-test",
  });
  await ui.poll();
  assert.equal(ui.$("recording-summary").textContent, "WAV 2 件　1.0 秒");
  await ui.click("record-stop");
  assert.equal(ui.$("recording-state").textContent, "保存完了");
  assert.equal(ui.$("record-directory").disabled, false);
  assert.equal(ui.$("start").textContent, "受信を停止");
  assert.equal(ui.w.document.activeElement.id, "record-start");
  assert.equal(
    ui.calls.some((c) => c.command === "stop"),
    false,
  );
});
test("receiving stop finalizes recording and leaves the saved folder visible", async (t) => {
  const ui = await setup(t);
  await ui.click("start");
  await ui.poll();
  await ui.click("record-browse");
  await ui.click("record-start");
  ui.setRecording({
    state: "recording",
    files: 1,
    pcm_samples: 320,
    error: null,
    directory: "/tmp/recordings/recording-test",
  });
  ui.setSnapshot({
    status: { ...status(), running: false, state: "stopped" },
    audio: [],
  });
  await ui.click("start");
  assert.equal(ui.$("recording-state").textContent, "保存完了");
  // Switching profiles cancels polling the old session. Final recording state
  // must come from the stop response, not depend on a subsequent poll.
  await ui.change("region", "central");
  await ui.poll();
  assert.equal(ui.$("recording-state").textContent, "保存完了");
  assert.equal(ui.$("record-start").disabled, true);
  assert.equal(ui.$("record-stop").disabled, false);
  assert.equal(ui.$("record-stop").textContent, "保存を無効にする");
  assert.match(ui.$("recording-output").textContent, /recording-test/);
  assert.equal(ui.$("recording-output").hidden, false);
});
test("writer failure is shown separately and does not interrupt reception", async (t) => {
  const ui = await setup(t);
  await ui.click("start");
  await ui.poll();
  await ui.click("record-browse");
  await ui.click("record-start");
  ui.setRecording({
    state: "failed",
    files: 1,
    pcm_samples: 320,
    error: "保存処理が追いつきません",
    directory: "/tmp/recordings/recording-test",
  });
  await ui.poll();
  assert.equal(ui.$("recording-state").textContent, "保存エラー");
  assert.match(ui.$("recording-error").textContent, /保存処理が追いつきません/);
  assert.equal(ui.$("recording-error").hidden, false);
  assert.equal(ui.$("record-start").disabled, false);
  assert.equal(ui.$("state").textContent, "受信中");
  assert.equal(ui.$("total-data").textContent, "418");
  assert.equal(ui.$("error").hidden, true);
  assert.equal(ui.$("recording-settings").open, true);
  ui.$("recording-settings").open = false;
  await ui.poll();
  assert.equal(ui.$("recording-settings").open, false);
  assert.equal(ui.$("recording-error").hidden, false);
});
test("cancelled directory picker and rejected recording start never report recording", async (t) => {
  const ui = await setup(t, {
    folder: null,
    recordingError: "フォルダーへ書き込めません",
  });
  await ui.click("record-browse");
  assert.equal(ui.$("record-directory").value, defaultRecordingDirectory);
  await ui.click("start");
  await ui.poll();
  ui.input("record-directory", "/tmp/read-only");
  await ui.click("record-start");
  assert.equal(ui.$("recording-state").textContent, "未保存");
  assert.equal(ui.$("recording-error").hidden, false);
  assert.match(ui.$("recording-error").textContent, /書き込めません/);
  assert.equal(ui.$("record-directory").disabled, false);
  assert.equal(ui.$("start").textContent, "受信を停止");
});
test("default source requires a user endpoint; filtering never removes active channels", async (t) => {
  const ui = await setup(t, { configureConnection: false });
  assert.equal(ui.$("host").value, "");
  assert.equal(ui.$("port").value, "");
  assert.equal(ui.$("source-summary").textContent, "RTL-TCP　接続先未設定");
  await ui.click("start");
  assert.equal(ui.w.document.activeElement.id, "host");
  assert.equal(
    ui.calls.some((c) => c.command === "start"),
    false,
  );
  ui.input("host", "127.0.0.1");
  await ui.click("start");
  assert.equal(ui.w.document.activeElement.id, "port");
  assert.equal(
    ui.calls.some((c) => c.command === "start"),
    false,
  );
  ui.input("port", "1234");
  assert.equal(ui.$("source-summary").textContent, "RTL-TCP　127.0.0.1:1234");
  assert.equal(
    ui.calls.some((c) => c.command === "start"),
    false,
  );
  assert.equal(ui.$("channels").children.length, 22);
  ui.input("channel-search", "D1");
  assert.ok(ui.$("channels").querySelectorAll("tr:not([hidden])").length < 22);
  await ui.click("start");
  const config = ui.calls.find((c) => c.command === "start").args.config;
  assert.equal(config.channels.length, 22);
  assert.equal(config.input.kind, "rtl_tcp");
  assert.equal(config.input.radio.host, "127.0.0.1");
  assert.equal(config.input.radio.port, 1234);
  // Locked while receiving, except what applies live (gain, ppm, bias tee).
  for (const id of ["host", "port", "rate", "center", "input-kind", "tcp-test"])
    assert.equal(ui.$(id).disabled, true, id);
  await ui.poll();
  for (const id of ["gain", "ppm", "bias-tee"]) assert.equal(ui.$(id).disabled, false, id);
  assert.equal(ui.w.document.activeElement.id, "start");
  await ui.poll();
  assert.equal(ui.$("total-locked").textContent, "3");
  assert.equal(ui.$("total-data").textContent, "418");
  ui.setSnapshot({
    status: { ...status(), running: false, state: "stopped" },
    audio: [],
  });
  await ui.click("start");
  await ui.poll();
  for (const id of ["host", "port", "rate", "gain"]) assert.equal(ui.$(id).disabled, false, id);
  assert.equal(ui.$("state").textContent, "停止中");
  assert.equal(ui.$("channels").querySelectorAll("td.locked").length, 0);
});

test("each company selection starts exactly its assigned channels and updates the band", async (t) => {
  for (const [id, count, center, low, high] of [
    ["central", 3, "352.625000", "352.60000", "352.65000"],
    ["west", 19, "352.603125", "352.53750", "352.66875"],
  ]) {
    const ui = await setup(t);
    await ui.change("region", id);
    assert.equal(ui.$("channels").children.length, count);
    assert.equal(ui.$("all-label").textContent, `全 ${count} 波を受信`);
    assert.equal(ui.$("all").checked, true);
    assert.equal(ui.$("center").value, center);
    assert.equal(ui.$("rate").value, "240000");
    assert.equal(ui.$("band-low").textContent, low);
    assert.equal(ui.$("band-high").textContent, high);
    await ui.click("start");
    const config = ui.calls.find((c) => c.command === "start").args.config;
    assert.equal(config.channels.length, count);
    assert.equal(
      config.input.radio.center_hz,
      Math.round(Number(center) * 1e6),
    );
    assert.equal(config.input.radio.sample_rate, 240000);
    if (id === "west") {
      assert.equal(config.channels[1].id, "352543750");
      assert.equal(config.channels[1].format, "common");
    } else {
      assert.deepEqual(
        Array.from(config.channels, (c) => c.frequency_hz),
        [352600000, 352637500, 352650000],
      );
    }
  }
});
test("returning to East resets radio tuning and a WAV preset switch preserves recording metadata", async (t) => {
  const ui = await setup(t);
  await ui.change("region", "central");
  assert.equal(ui.$("channels").children.length, 3);
  assert.equal(ui.$("center").value, "352.625000");
  await ui.change("region", "east");
  assert.equal(ui.$("channels").children.length, 22);
  assert.equal(ui.$("center").value, "352.603125");
  assert.equal(ui.$("rate").value, "240000");
  await ui.change("input-kind", "wave");
  ui.input("center", "352.600000");
  await ui.change("region", "west");
  assert.equal(ui.$("center").value, "352.600000");
  assert.equal(ui.$("rate").value, "240000");
  assert.equal(ui.$("rate").disabled, true);
});
test("company changes isolate editable formats and restore the source allocation notes", async (t) => {
  const ui = await setup(t);
  assert.equal(ui.$("region").options.length, 3);
  assert.deepEqual(
    Array.from(ui.$("region").options, (o) => o.textContent),
    ["JR 東日本（22波）", "JR 東海（3波）", "JR 西日本（19波）"],
  );
  assert.match(
    ui.$("selected-label").textContent,
    /変則割当：大船渡線 D7 音声第1波/,
  );
  await ui.change("selected-format", "common");
  await ui.change("region", "west");
  assert.equal(ui.$("selected-format").value, "slotted");
  assert.equal(
    ui.$("selected-label").textContent,
    "D2 音声第1波　湖西線・片町線・JR東西線",
  );
  // Route-table line names appear on the channel tiles and are searchable.
  assert.ok(
    Array.from(
      ui.$("channels-simple").querySelectorAll(".channel-lines"),
      (n) => n.textContent,
    ).includes("奈良線・大阪環状線・桜島線・梅田貨物線"),
  );
  ui.input("channel-search", "大阪環状線");
  const visible = Array.from(
    ui.$("channels-simple").children,
  ).filter((item) => !item.hidden);
  assert.deepEqual(
    visible.map((item) => item.querySelector(".channel-label").textContent),
    ["D6 音声第2波", "D6 音声第1波", "D6 データ波"],
  );
  ui.input("channel-search", "");
  await ui.change("region", "east");
  assert.equal(ui.$("selected-format").value, "slotted");
  assert.match(
    ui.$("selected-label").textContent,
    /変則割当：大船渡線 D7 音声第1波/,
  );
});
test("invalid fields expose an error and regain focus without starting", async (t) => {
  const ui = await setup(t);
  ui.input("port", "0");
  await ui.click("start");
  assert.equal(
    ui.calls.some((c) => c.command === "start"),
    false,
  );
  assert.equal(ui.$("port").getAttribute("aria-invalid"), "true");
  assert.equal(ui.w.document.activeElement.id, "port");
  assert.equal(ui.$("field-error").hidden, false);
  ui.input("port", "1234");
  await ui.click("all");
  await ui.click("start");
  assert.equal(ui.$("channels-panel").open, true);
  assert.equal(ui.w.document.activeElement.id, "all");
  assert.equal(ui.$("all").getAttribute("aria-invalid"), "true");
  await ui.click("all");
  await ui.click("start");
  assert.equal(ui.$("port").hasAttribute("aria-invalid"), false);
  assert.equal(ui.$("error").hidden, true);
});
test("empty search has an exit and channel controls have accessible names", async (t) => {
  const ui = await setup(t);
  ui.input("channel-search", "no such channel");
  assert.equal(ui.$("no-channels").hidden, false);
  await ui.click("clear-search");
  assert.equal(
    ui.$("channels").querySelectorAll("tr:not([hidden])").length,
    22,
  );
  assert.equal(ui.w.document.activeElement.id, "channel-search");
  for (const input of ui.$("channels-simple").querySelectorAll("input"))
    assert.match(input.getAttribute("aria-label"), /MHz を受信/);
  assert.equal(
    ui.$("channels-simple").querySelectorAll('button[aria-pressed="true"]')
      .length,
    1,
  );
});
test("pausing data holds the visible message while reception and counts continue", async (t) => {
  const ui = await setup(t);
  await ui.click("start");
  ui.setSnapshot({ status: status([message("first")]), audio: [] });
  await ui.poll();
  assert.match(ui.$("messages").textContent, /first/);
  await ui.click("pause-messages");
  ui.setSnapshot({ status: status([message("second")]), audio: [] });
  await ui.poll();
  assert.match(ui.$("messages").textContent, /first/);
  assert.doesNotMatch(ui.$("messages").textContent, /second/);
  await ui.click("pause-messages");
  assert.match(ui.$("messages").textContent, /second/);
});
test("a snapshot requested before channel selection cannot overwrite the new detail", async (t) => {
  const ui = await setup(t);
  await ui.click("start");
  let deliver;
  ui.setSnapshot(() => new Promise((resolve) => (deliver = resolve)));
  const pending = ui.poll();
  await tick();
  ui.$("channels-simple").querySelectorAll("button")[1].click();
  deliver({ status: status([message("old-channel")]), audio: [] });
  await pending;
  assert.equal(ui.$("selected-frequency").textContent, "352.54375");
  assert.doesNotMatch(ui.$("messages").textContent, /old-channel/);
});

function operationStatus({ receptions = 1, received = "2025-03-14T00:27:00Z", unknown = false } = {}) {
  const s = status();
  const common = s.channels.find((c) => c.config.format === "common");
  common.status.operation_monitor = {
    last_received_at: received, receptions,
    summary: {
      rows: [{ line: "試験Ａ", delayed: 3, on_line: unknown ? null : 40,
        delay_classes: [2, 1, 0], max_delay_min: 7, train_no: unknown ? null : "12C" }],
    },
  };
  return s;
}
test("operation monitor updates independently of manual audio selection and log pause", async (t) => {
  const app = await setup(t);
  await app.click("start");
  const selected = app.$("selected-frequency").textContent;
  app.$("auto-select").checked = false;
  await app.click("pause-messages");
  app.setSnapshot({ status: operationStatus(), audio: [] });
  await app.poll();
  assert.equal(app.$("operation-content").hidden, false);
  assert.match(app.$("operation-rows").textContent, /試験Ａ/);
  assert.match(app.$("operation-rows").textContent, /3 \/ 40/);
  assert.equal(app.$("operation-message-time"), null);
  assert.match(app.$("operation-received-time").textContent, /2025\/03\/14 09:27:00/);
  assert.equal(app.$("selected-frequency").textContent, selected);
  assert.equal(app.$("auto-select").checked, false);
  assert.equal(app.$("pause-messages").getAttribute("aria-pressed"), "true");
  assert.equal(app.$("operation-state").textContent, "受信済み");
  const row = app.$("operation-rows").firstElementChild;
  app.setSnapshot({ status: operationStatus({ receptions: 2, received: "2025-03-14T00:32:00Z" }), audio: [] });
  await app.poll();
  assert.equal(app.$("operation-rows").firstElementChild, row);
  assert.match(app.$("operation-repetitions").textContent, /2 回/);
  assert.match(app.$("operation-received-time").textContent, /09:32:00/);
  assert.equal(app.$("operation-state").textContent, "受信済み");
  // Reveal the controls without disturbing the paused log or audio selection.
  app.w.document.querySelector('.message-channel-bar a').click();
  assert.equal(app.$("channels-panel").open, true);
  assert.equal(app.w.document.activeElement, app.$("channels-title"));
  app.w.document.querySelector('.filter-note a').click();
  assert.equal(app.$("monitor-panel").open, true);
  assert.equal(app.w.document.activeElement, app.$("monitor-title"));
  await app.click("channels-title");
  await app.click("monitor-title");
  assert.equal(app.$("channels-panel").open, false);
  assert.equal(app.$("monitor-panel").open, false);
  assert.equal(app.$("auto-select").checked, false);
  assert.equal(app.$("selected-frequency").textContent, selected);
  assert.equal(app.$("pause-messages").getAttribute("aria-pressed"), "true");
  assert.equal(app.$("operation-rows").firstElementChild, row);
});
test("operation monitor distinguishes missing values and resets on a new receive session or profile", async (t) => {
  const app = await setup(t);
  await app.click("start");
  app.setSnapshot({ status: operationStatus({ unknown: true }), audio: [] });
  await app.poll();
  assert.equal(app.$("operation-state").textContent, "受信済み");
  assert.match(app.$("operation-rows").textContent, /3 \/ 不明/);
  const cells = app.$("operation-rows").querySelectorAll(".operation-value");
  assert.equal(cells[3].textContent, "0");
  assert.equal(cells[5].textContent, "不明");
  await app.click("start");
  assert.match(app.$("operation-state").textContent, /受信停止/);
  await app.click("start");
  assert.equal(app.$("operation-content").hidden, true);
  assert.equal(app.$("operation-rows").children.length, 0);
  app.setSnapshot({ status: operationStatus(), audio: [] });
  await app.poll();
  await app.click("start");
  await app.change("region", "central");
  assert.equal(app.$("operation-content").hidden, true);
  assert.match(app.$("operation-empty-title").textContent, /共用波が受信対象にありません/);
});
test("operation monitor selects by reception time and ignores legacy message dates", async (t) => {
  const app = await setup(t);
  await app.click("start");
  const s = operationStatus();
  const first = s.channels.find((c) => c.status.operation_monitor);
  first.status.operation_monitor.message_time = "2099-12-31T23:59:59";
  const second = structuredClone(first);
  second.config.id = "second-common";
  second.config.label = "試験共用波Ｂ";
  second.status.operation_monitor.message_time = "2000-01-01T00:00:00";
  second.status.operation_monitor.last_received_at = "2025-03-14T00:28:00Z";
  second.status.operation_monitor.summary.rows[0].line = "試験Ｂ";
  s.channels.push(second);
  app.setSnapshot({ status: s, audio: [] });
  await app.poll();
  assert.match(app.$("operation-source").textContent, /試験共用波Ｂ/);
  assert.match(app.$("operation-rows").textContent, /試験Ｂ/);
  assert.match(app.$("operation-received-time").textContent, /09:28:00/);
  assert.equal(app.$("operation-state").textContent, "受信済み");
  assert.equal(app.$("operation-message-time"), null);
  assert.doesNotMatch(app.$("operation-content").textContent, /2099|2000|電文日時/);
  const row = app.$("operation-rows").firstElementChild;
  second.status.operation_monitor.message_time = "invalid legacy date";
  await app.poll();
  assert.equal(app.$("operation-rows").firstElementChild, row);
  assert.equal(app.$("operation-state").textContent, "受信済み");
  const view = new OperationMonitorView(app.w.document);
  view.update(s, { channels: s.channels.map((c) => c.config), enabled: new Set(), running: true, replay: true });
  assert.equal(app.$("operation-received-label").textContent, "最終読取日時（JST）");
  assert.equal(app.$("operation-state").textContent, "IQ再生　受信済み");
});
test("one top button starts and stops reception", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  assert.equal($("stop"), null);
  assert.equal($("start").textContent, "受信を開始");
  assert.ok($("start").classList.contains("primary"));
  await app.click("start");
  assert.equal(app.calls.filter((c) => c.command === "start").length, 1);
  assert.equal($("start").textContent, "受信を停止");
  assert.ok($("start").classList.contains("stop"));
  await app.click("start");
  assert.equal(app.calls.filter((c) => c.command === "stop").length, 1);
  assert.equal($("start").textContent, "受信を開始");
});
test("the top save toggle arms saving while stopped, saves once receiving, and turns it off", async (t) => {
  const preferences = { value: null };
  const app = await setup(t, { platformInfo: { android: true, soapy: false }, preferences });
  const { $ } = app;
  const toggle = $("save-toggle");
  assert.equal(toggle.textContent.trim(), "保存オフ");
  assert.equal(toggle.getAttribute("aria-pressed"), "false");
  assert.equal(toggle.disabled, false);
  await app.click("save-toggle");
  assert.equal(toggle.textContent, "● 保存オン");
  assert.equal(toggle.getAttribute("aria-pressed"), "true");
  assert.equal(app.calls.some((c) => c.command === "start_recording"), false);
  assert.equal(preferences.value.output.enabled, true);
  await app.click("start");
  await app.poll();
  assert.equal(app.calls.filter((c) => c.command === "start_recording").length, 1);
  assert.equal(toggle.textContent, "● 保存中");
  assert.ok(toggle.classList.contains("saving"));
  await app.click("save-toggle");
  assert.equal(app.calls.filter((c) => c.command === "stop_recording").length, 1);
  assert.equal(toggle.textContent, "保存オフ");
  assert.equal(preferences.value.output.enabled, false);
  // Reception keeps running.
  assert.equal(app.calls.some((c) => c.command === "stop"), false);
});
test("phones open in the compact view; the switch next to the logo shows the full page", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  const root = app.w.document.documentElement;
  assert.equal($("view-mode").hidden, false);
  assert.equal($("view-mode").parentElement, app.w.document.querySelector(".brand"));
  assert.ok(root.classList.contains("compact"));
  assert.equal($("quick").hidden, false);
  assert.equal($("mode-compact").getAttribute("aria-pressed"), "true");
  $("listen").checked = true;
  await app.click("start");
  const snapshot = status();
  const id = presets[1].id;
  snapshot.channels[1].status.voice_frames = 7;
  app.setSnapshot({ status: { ...snapshot, selected_channel: id, active_calls: [id] }, audio: [] });
  await app.poll();
  assert.equal($("quick-frequency").textContent, "352.54375");
  assert.equal($("quick-channel").textContent, presets[1].label);
  assert.equal($("quick-sync").textContent, "通話中");
  assert.equal($("quick-locked").textContent, "3/22");
  assert.equal($("quick-recording").textContent, "オフ");
  // No caption; the selected channel's figures sit next to its constellation.
  assert.equal(app.w.document.querySelector(".quick-caption"), null);
  assert.ok($("quick-constellation"));
  assert.equal($("q-sync").textContent, "同期中");
  assert.equal($("q-level").textContent, "-10.0 dBFS");
  assert.equal($("q-evm").textContent, $("evm").textContent);
  assert.equal($("q-voice-count").textContent, "7");
  // The band map: each channel at its frequency, coloured by state; the one
  // being heard is pressed, and tapping another listens to it.
  const map = $("quick-band-map");
  const cell = (n) => map.querySelector(`[data-id="${presets[n].id}"]`);
  assert.equal(map.children.length, 22);
  assert.equal(map.style.gridTemplateColumns, "repeat(22, minmax(0, 1fr))");
  assert.equal($("quick-band-low").textContent, "352.53750");
  assert.equal($("quick-band-high").textContent, "352.66875");
  assert.equal(cell(1).dataset.state, "calling");
  assert.equal(cell(1).getAttribute("aria-pressed"), "true");
  assert.equal(cell(0).dataset.state, "locked");
  assert.equal(cell(5).dataset.state, "idle");
  assert.match(cell(0).getAttribute("aria-label"), /352\.\d{5} MHz .+　同期中/);
  assert.equal($("band-map").children.length, 22);
  cell(5).click();
  assert.equal($("quick-frequency").textContent, (presets[5].frequency_hz / 1e6).toFixed(5));
  assert.equal(cell(5).getAttribute("aria-pressed"), "true");
  assert.equal(cell(1).getAttribute("aria-pressed"), "false");
  assert.equal($("band-map").querySelector(`[data-id="${presets[5].id}"]`).getAttribute("aria-pressed"), "true");
  assert.equal($("auto-select").checked, false);
  $("auto-select").checked = true;
  // Its controls drive the full page's.
  $("quick-auto").checked = false;
  $("quick-auto").dispatchEvent(new app.w.Event("change"));
  assert.equal($("auto-select").checked, false);
  $("quick-volume").value = "35";
  $("quick-volume").dispatchEvent(new app.w.Event("input"));
  assert.equal($("volume").value, "35");
  await app.click("mode-full");
  assert.equal(root.classList.contains("compact"), false);
  assert.equal($("quick").hidden, true);
  assert.equal(app.w.localStorage.getItem("jr-clrr.view"), "full");
});
test("the Mac app opens in the full view and desktop has no view switch", async (t) => {
  const mac = await setup(t, {
    configureConnection: false,
    platformInfo: { android: false, soapy: true, simple: true, name: "JR-CLRR For Mac" },
  });
  assert.equal(mac.$("view-mode").hidden, false);
  assert.equal(mac.w.document.documentElement.classList.contains("compact"), false);
  const desktop = await setup(t);
  assert.equal(desktop.$("view-mode").hidden, true);
});
test("the recordings list shows 30 at a time with a show-more button", async (t) => {
  const root = "/sdcard/Download/JR-CLRR/Recordings";
  const session = "recording-20261030T000000.000Z-001";
  const recordings = [
    {
      name: session,
      directory: `${root}/${session}`,
      root,
      incomplete: false,
      files: Array.from({ length: 45 }, (_, i) => ({
        name: `352606250Hz-${String(i + 1).padStart(6, "0")}.wav`,
        path: `${root}/${session}/${i}.wav`,
        bytes: 44 + 16000,
        modified: 1793000000 + i,
      })),
    },
  ];
  const app = await setup(t, { platformInfo: { android: true, soapy: false }, recordings });
  const { $ } = app;
  $("recordings-browser").open = true;
  $("recordings-browser").dispatchEvent(new app.w.Event("toggle"));
  await tick();
  await tick();
  const shown = () => $("recordings-list").querySelectorAll(".recording-play").length;
  assert.equal(shown(), 30);
  assert.equal($("recordings-more").textContent, "もっと見る（残り 15 件）");
  $("recordings-more").click();
  assert.equal(shown(), 45);
  assert.equal($("recordings-more"), null);
  // A new order starts from the first page again.
  $("recordings-sort").value = "oldest";
  $("recordings-sort").dispatchEvent(new app.w.Event("change"));
  assert.equal(shown(), 30);
});
test("the version dialog credits the dongle drivers", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const { $ } = app;
  assert.equal($("about-driver").hidden, false);
  assert.match($("about-driver").textContent, /rtlsdr-nusb（bastibl、Apache-2\.0）/);
  assert.match($("about-driver").textContent, /librtlsdr/);
  assert.match($("about-driver").textContent, /Rtl-sdr driver/);
  assert.match($("about-font").textContent, /DotGothic16（Fontworks、SIL OFL 1\.1）/);
});

test("gain and ppm changes while receiving are sent without restarting", async (t) => {
  const ui = await setup(t);
  await ui.click("start");
  await ui.poll();
  await ui.change("gain", "30.5");
  ui.$("bias-tee").checked = true;
  ui.$("bias-tee").dispatchEvent(new ui.w.Event("change"));
  await new Promise((resolve) => setImmediate(resolve));
  const tuning = ui.calls.filter((c) => c.command === "set_tuning");
  assert.equal(tuning.length, 2);
  assert.deepEqual(tuning[0].args.control, { gain_db: 30.5, ppm: 0, bias_tee: false, gain_optimize: true });
  assert.deepEqual(tuning[1].args.control, { gain_db: 30.5, ppm: 0, bias_tee: true, gain_optimize: true });
  assert.equal(ui.calls.filter((c) => c.command === "start").length, 1);
});

test("Android has no bias tee: hidden, a saved one is not restored, and none is sent", async (t) => {
  const preferences = {
    value: {
      version: 1,
      preset_file: null,
      input: { kind: "usb", profile: "east", center: "352.603125", rate: "240000", gain: "", host: "", port: "", ppm: "0", args: "", rx_channel: "0", antenna: "", path: "", bias_tee: true },
      output: { enabled: false, directory: null, audio: true, raw_frames: false, data_messages: false },
    },
  };
  const ui = await setup(t, { platformInfo: { android: true, soapy: false }, preferences, bridge: { setReceiving() {}, requestUsb: () => "ok" } });
  assert.equal(ui.$("bias-group").hidden, true);
  assert.equal(ui.$("bias-tee").checked, false);
  await ui.click("start");
  await ui.poll();
  const started = ui.calls.filter((c) => c.command === "start").at(-1).args;
  assert.equal(JSON.stringify(started).includes('"bias_tee":true'), false, JSON.stringify(started));
  ui.$("bias-tee").checked = true;
  await ui.change("gain", "30.5");
  const tuning = ui.calls.filter((c) => c.command === "set_tuning").at(-1).args.control;
  assert.equal(tuning.bias_tee, false);
  // The desktop keeps it.
  const desktop = await setup(t);
  assert.equal(desktop.$("bias-group").hidden, false);
});
test("the automatic gain method is offered for RTL-TCP and USB, sent live and saved, and shows what the optimizer does", async (t) => {
  const ui = await setup(t);
  const { $ } = ui;
  assert.equal($("gain-auto-group").hidden, false);
  // The default checks what decodes.
  assert.equal($("gain-auto").value, "decode");
  await ui.click("start");
  const started = ui.calls.filter((c) => c.command === "start").at(-1).args;
  assert.equal(JSON.stringify(started).includes('"gain_optimize":true'), true, JSON.stringify(started));
  const at = (gain) => ({ status: { ...status(), gain }, audio: [] });
  ui.setSnapshot(at({ phase: "sweeping", gain_db: 7.7, note: "最適なゲインを探しています", floor_rise_db: null }));
  await ui.poll();
  assert.equal($("gain-status").textContent, "最適なゲインを探しています…");
  ui.setSnapshot(at({ phase: "tracking", gain_db: 29.7, note: "受信できたフレームの多い 29.7 dB を選びました（毎秒 320 フレーム）", floor_rise_db: 6.0 }));
  await ui.poll();
  assert.match($("gain-status").textContent, /^受信できたフレームの多い 29\.7 dB/);
  // Switching back while receiving is sent at once.
  await ui.change("gain-auto", "max");
  const tuning = ui.calls.filter((c) => c.command === "set_tuning").at(-1).args.control;
  assert.deepEqual(tuning, { gain_db: null, ppm: 0, bias_tee: false, gain_optimize: false });
  // A manual gain makes the method irrelevant.
  ui.input("gain", "20");
  assert.equal($("gain-auto").disabled, true);
  assert.equal($("gain-status").textContent, "");
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(ui.preferences.value.input.gain_auto, "max");
  // Not for SoapySDR or IQ files.
  await ui.click("start");
  await ui.change("input-kind", "wave");
  assert.equal($("gain-auto-group").hidden, true);
});
test("the gain the optimizer settles on is where the next start begins", async (t) => {
  const ui = await setup(t);
  const { $ } = ui;
  await ui.click("start");
  let started = ui.calls.filter((c) => c.command === "start").at(-1).args;
  assert.equal(JSON.stringify(started).includes('"gain_start_db":null'), true, JSON.stringify(started));
  const at = (gain) => ({ status: { ...status(), gain }, audio: [] });
  // A sweep is not remembered; where it settles is.
  ui.setSnapshot(at({ phase: "sweeping", gain_db: 7.7, note: "最適なゲインを探しています", floor_rise_db: null }));
  await ui.poll();
  assert.equal(ui.w.localStorage.getItem("jr-clrr.gain-start.rtl_tcp"), null);
  ui.setSnapshot(at({ phase: "tracking", gain_db: 37.2, note: "雑音の量から 37.2 dB を選びました", floor_rise_db: 8.1 }));
  await ui.poll();
  assert.equal(ui.w.localStorage.getItem("jr-clrr.gain-start.rtl_tcp"), "37.2");
  // Stopped, then started again.
  await ui.click("start");
  ui.setSnapshot({ status: { ...status(), running: false, state: "stopped" }, audio: [] });
  await ui.poll();
  await ui.click("start");
  started = ui.calls.filter((c) => c.command === "start").at(-1).args;
  assert.equal(JSON.stringify(started).includes('"gain_start_db":37.2'), true, JSON.stringify(started));
});
test("while the input delivers nothing, the level is not shown as current", async (t) => {
  const ui = await setup(t);
  const { $ } = ui;
  await ui.click("start");
  ui.setSnapshot({ status: status(), audio: [] });
  await ui.poll();
  assert.equal($("level").textContent, "-10.0 dBFS");
  ui.setSnapshot({ status: { ...status(), input_stalled: true }, audio: [] });
  await ui.poll();
  assert.equal($("level").textContent, "—");
  ui.setSnapshot({ status: status(), audio: [] });
  await ui.poll();
  assert.equal($("level").textContent, "-10.0 dBFS");
});

test("a gain method saved by an earlier version becomes the one that checks what decodes", async (t) => {
  for (const old of ["clip", "optimize"]) {
    const preferences = {
      value: {
        version: 1,
        preset_file: null,
        input: { kind: "rtl_tcp", profile: "east", center: "352.603125", rate: "240000", gain: "", host: "127.0.0.1", port: "1234", ppm: "0", args: "", rx_channel: "0", antenna: "", path: "", gain_auto: old },
        output: { enabled: false, directory: null, audio: true, raw_frames: false, data_messages: false },
      },
    };
    const ui = await setup(t, { preferences });
    assert.equal(ui.$("gain-auto").value, "decode", old);
  }
});
test("pushed monitor audio plays without polling for it and follows the automatic choice", async (t) => {
  let channel;
  const ui = await setup(t, {
    channelClass: class {
      constructor() {
        channel = this;
      }
    },
  });
  ui.$("listen").checked = true; // the harness starts muted
  await ui.click("start");
  await ui.poll();
  assert.ok(channel, "the page subscribes when the API has channels");
  assert.ok(ui.calls.some((c) => c.command === "subscribe_monitor_audio"));
  const push = ui.calls.filter((c) => c.command === "set_monitor_push").at(-1);
  assert.equal(push.args.settings.enabled, true);
  // Status polls no longer take the audio.
  const snapshot = ui.calls.filter((c) => c.command === "snapshot").at(-1);
  assert.equal(snapshot.args.audio, false);
  const target = presets[2].id;
  ui.$("auto-select").checked = true;
  channel.onmessage({
    channel: target,
    frames: [{ channel: target, epoch: 0, index: 0, pcm: new Array(320).fill(1000) }],
  });
  await new Promise((resolve) => setImmediate(resolve));
  const frequency = (presets[2].frequency_hz / 1e6).toFixed(5);
  assert.ok(ui.$("selected-frequency").textContent.includes(frequency));
  assert.ok(ui.playback.length > 0, "the pushed frame was scheduled");
});

test("Android pauses during a call; only the mute button mutes", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const listening = [];
  let route = { noisy: 0, focus: "held", toggles: 0 };
  app.w.JrAndroid = {
    setReceiving() {},
    setListening: (on) => listening.push(on),
    audioRoute: () => JSON.stringify(route),
  };
  app.$("listen").checked = true;
  await app.click("start");
  const frame = (index) => ({
    status: status(),
    audio: [{ channel: presets[0].id, epoch: 0, index, pcm: new Array(320).fill(1000) }],
  });
  app.setSnapshot(frame(0));
  await app.poll();
  assert.deepEqual(listening, [true]);
  const played = app.playback.length;
  assert.ok(played > 0);
  // A phone call: nothing plays until it ends, "listen" stays on.
  route = { ...route, focus: "transient" };
  app.setSnapshot(frame(1));
  await app.poll();
  assert.equal(app.playback.length, played);
  assert.equal(app.$("listen").checked, true);
  assert.equal(app.$("audio-state").textContent, "通話中のため一時的に消音しています");
  // The call ends; another app taking the audio (or an older bridge's
  // headphone and media button counters) does not mute.
  route = { focus: "lost", noisy: 1, toggles: 1 };
  app.setSnapshot(frame(2));
  await app.poll();
  assert.equal(app.$("listen").checked, true);
  assert.ok(app.playback.length > played);
  assert.equal(listening.at(-1), true);
  // The mute button does.
  await app.click("mute-toggle");
  assert.equal(app.$("listen").checked, false);
  assert.equal(listening.at(-1), false);
});

test("Android keeps live audio playing while a saved recording plays, then takes the audio focus back", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const reclaimed = [];
  let route = { noisy: 0, focus: "held", toggles: 0 };
  app.w.JrAndroid = {
    setReceiving() {},
    setListening() {},
    audioRoute: () => JSON.stringify(route),
    reclaimAudioFocus: () => {
      reclaimed.push(true);
      route = { ...route, focus: "held" };
    },
  };
  let now = 1000;
  app.w.performance.now = () => now;
  app.$("listen").checked = true;
  await app.click("start");
  const frame = (index) => ({
    status: status(),
    audio: [{ channel: presets[0].id, epoch: 0, index, pcm: new Array(320).fill(1000) }],
  });
  app.setSnapshot(frame(0));
  await app.poll();
  const player = app.$("recordings-player");
  // Our own player takes the focus for good: live audio keeps playing.
  player.dispatchEvent(new app.w.Event("play"));
  route = { ...route, focus: "lost" };
  const before = app.playback.length;
  app.setSnapshot(frame(1));
  await app.poll();
  assert.equal(app.$("listen").checked, true);
  assert.ok(app.playback.length > before, "live audio still plays");
  // A short clip asks for the focus only for a while: still no pause.
  route = { ...route, focus: "transient" };
  app.setSnapshot(frame(2));
  const during = app.playback.length;
  await app.poll();
  assert.ok(app.playback.length > during);
  assert.notEqual(app.$("audio-state").textContent, "通話中のため一時的に消音しています");
  // The recording ends: the focus is taken back.
  player.dispatchEvent(new app.w.Event("ended"));
  assert.equal(reclaimed.length, 1);
  app.setSnapshot(frame(3));
  await app.poll();
  assert.equal(app.$("listen").checked, true);
  // Later, another app taking the audio does not mute either.
  now += 5000;
  route = { ...route, focus: "lost" };
  app.setSnapshot(frame(4));
  await app.poll();
  assert.equal(app.$("listen").checked, true);
});

test("Android leaves the audio to another app that pauses a recording in the background, without muting", async (t) => {
  const app = await setup(t, { platformInfo: { android: true, soapy: false } });
  const reclaimed = [];
  app.w.JrAndroid = {
    setReceiving() {},
    setListening() {},
    audioRoute: () => JSON.stringify({ noisy: 0, focus: "lost", toggles: 0 }),
    reclaimAudioFocus: () => reclaimed.push(true),
  };
  app.$("listen").checked = true;
  await app.click("start");
  await app.poll();
  const player = app.$("recordings-player");
  player.dispatchEvent(new app.w.Event("play"));
  Object.defineProperty(app.w.document, "visibilityState", { value: "hidden", configurable: true });
  player.dispatchEvent(new app.w.Event("pause"));
  assert.equal(reclaimed.length, 0);
  assert.equal(app.$("listen").checked, true);
});
