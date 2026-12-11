import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import {
  makeInput,
  makeTuning,
  InputError,
  requiredRate,
  rtlTcpRateSupported,
  validHost,
} from "../../ui/config.mjs";
import { buildCatalog } from "../../ui/presets.mjs";
const catalog = buildCatalog(
  JSON.parse(
    await readFile(new URL("../../ui/radio-presets.json", import.meta.url)),
  ),
);
const channels = catalog.find((p) => p.id === "east").channels;
const values = {
  kind: "rtl_tcp",
  host: "127.0.0.1",
  port: "1234",
  rate: "240000",
  center: "352.603125",
  gain: "",
  ppm: "0",
  path: "",
  args: "",
  antenna: "",
  "rx-channel": "0",
};
test("all 22 frequencies fit the requested RTL-TCP capture", () => {
  const input = makeInput(values, channels);
  assert.deepEqual(input, {
    kind: "rtl_tcp",
    radio: {
      host: "127.0.0.1",
      port: 1234,
      sample_rate: 240000,
      center_hz: 352603125,
      gain_db: null,
      ppm: 0,
      bias_tee: false,
      gain_optimize: true,
      gain_start_db: null,
    },
  });
  assert.equal(makeInput({ ...values, "gain-auto": "max" }, channels).radio.gain_optimize, false);
  // The gain the automatic gain settled on last time, when it is one.
  assert.equal(makeInput({ ...values, gain_start: 37.2 }, channels).radio.gain_start_db, 37.2);
  for (const bad of [Number.NaN, -1, 99, "37.2", null])
    assert.equal(makeInput({ ...values, gain_start: bad }, channels).radio.gain_start_db, null);
});
test("field validation identifies the recoverable control before connecting", () => {
  for (const [field, value] of [
    ["host", "https://example.com"],
    ["host", ""],
    ["port", ""],
    ["port", "0"],
    ["port", "3.5"],
    ["rate", "500000"],
    ["center", "351"],
    ["center", ""],
    ["ppm", ""],
    ["gain", "-11"],
  ]) {
    assert.throws(
      () => makeInput({ ...values, [field]: value }, channels),
      (e) => e instanceof InputError && e.field === field,
    );
  }
  assert.throws(
    () => makeInput(values, []),
    (e) => e.field === "all",
  );
});
test("wave and Soapy inputs keep their own settings", () => {
  assert.deepEqual(
    makeInput(
      { ...values, kind: "wave", path: "/tmp/a.wav", rate: "" },
      channels,
    ),
    { kind: "wave", path: "/tmp/a.wav", center_hz: 352603125, fast: false },
  );
  assert.equal(
    makeInput({ ...values, kind: "wave", path: "/tmp/a.wav", wave_fast: true }, channels).fast,
    true,
  );
  const sdr = makeInput(
    { ...values, kind: "sdr", args: "driver=rtlsdr", gain: "19.7" },
    channels,
  );
  assert.equal(sdr.radio.gain_db, 19.7);
  assert.equal(sdr.radio.channel, 0);
  assert.equal(sdr.radio.ppm, 0);
  assert.equal(sdr.radio.stream_args, "");
  assert.equal(sdr.radio.bias_tee, false);
  assert.throws(
    () => makeInput({ ...values, kind: "sdr" }, channels),
    (e) => e.field === "args",
  );
});
test("host names and scoped IPv6 addresses are accepted, URLs are not", () => {
  for (const host of ["raspberrypi.local", "rtl-tcp.example.org", "fe80::1%wlan0", "192.168.1.20"])
    assert.equal(validHost(host), true, host);
  for (const host of ["https://example.com", "bad host", "", "256.1.1.1", "-a.example", "a..b"])
    assert.equal(validHost(host), false, host);
  assert.equal(
    makeInput({ ...values, host: "raspberrypi.local", bias_tee: true }, channels).radio.bias_tee,
    true,
  );
});
test("live tuning sends automatic or manual gain, ppm and bias tee", () => {
  assert.deepEqual(makeTuning({ gain: "", ppm: "-4", bias_tee: true }, "rtl_tcp"), {
    gain_db: null,
    ppm: -4,
    bias_tee: true,
    gain_optimize: true,
  });
  assert.equal(makeTuning({ gain: "", ppm: "0", gain_auto: "max" }, "usb").gain_optimize, false);
  assert.equal(makeTuning({ gain: "30.5", ppm: "0" }, "sdr").gain_db, 30.5);
  assert.throws(
    () => makeTuning({ gain: "60", ppm: "0" }, "usb"),
    (e) => e instanceof InputError && e.field === "gain",
  );
  assert.throws(
    () => makeTuning({ gain: "", ppm: "1.5" }, "rtl_tcp"),
    (e) => e.field === "ppm",
  );
});
test("IPv6 and edge rates are accepted consistently with the backend", () => {
  assert.equal(
    makeInput({ ...values, host: "::1" }, channels).radio.host,
    "::1",
  );
  for (const rate of [225001, 300000, 900001, 3200000])
    assert.equal(
      makeInput({ ...values, rate: String(rate) }, channels).radio.sample_rate,
      rate,
    );
});
test("all bundled profiles fit RTL-TCP at their recommended centers and rates", () => {
  for (const preset of catalog) {
    const input = makeInput(
      {
        ...values,
        center: String(preset.center_hz / 1e6),
        rate: String(preset.sample_rate),
      },
      preset.channels,
    );
    assert.equal(input.radio.center_hz, preset.center_hz);
  }
});
test("the built-in USB driver gets rate, center, gain and correction only", () => {
  assert.deepEqual(makeInput({ ...values, kind: "usb", gain: "20", ppm: "-3" }, channels), {
    kind: "usb",
    radio: {
      sample_rate: 240000,
      center_hz: 352603125,
      gain_db: 20,
      ppm: -3,
      bias_tee: false,
      gain_optimize: true,
      gain_start_db: null,
    },
  });
  for (const [field, patch] of [
    ["rate", { rate: "320000" }],
    ["gain", { gain: "60" }],
    ["gain", { gain: "-1" }],
    ["ppm", { ppm: "500" }],
  ]) {
    assert.throws(
      () => makeInput({ ...values, kind: "usb", ...patch }, channels),
      (e) => e instanceof InputError && e.field === field,
      field,
    );
  }
});
test("required rate matches the band check used when starting", () => {
  const band = [{ frequency_hz: 352537500 }, { frequency_hz: 352668750 }];
  assert.equal(requiredRate(band, 352603125), 139650);
  assert.equal(requiredRate([], 352603125), 0);
  assert.equal(rtlTcpRateSupported(225000), false);
  assert.equal(rtlTcpRateSupported(240000), true);
  assert.equal(rtlTcpRateSupported(500000), false);
  assert.equal(rtlTcpRateSupported(3200000), true);
});
