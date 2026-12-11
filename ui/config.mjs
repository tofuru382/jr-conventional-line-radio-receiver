export class InputError extends Error {
  constructor(field, message) {
    super(message);
    this.field = field;
  }
}
// Each channel needs its demodulation filter margin inside the complex band.
export const FILTER_MARGIN_HZ = 4200;
export function requiredRate(channels, center_hz) {
  if (!channels.length) return 0;
  return (
    2 *
    (Math.max(...channels.map((c) => Math.abs(c.frequency_hz - center_hz))) +
      FILTER_MARGIN_HZ)
  );
}
export const RATE_CANDIDATES = {
  rtl_tcp: [240000, 288000, 1024000, 2048000, 2400000],
  sdr: [240000, 250000, 1000000, 2048000],
};
export function rtlTcpRateSupported(rate) {
  return (rate > 225000 && rate <= 300000) || (rate > 900000 && rate <= 3200000);
}
// An IPv4/IPv6 address (with an optional IPv6 scope such as %wlan0) or a
// host name; the receiver resolves names when it connects.
export function validHost(host) {
  if (!host || host.length > 253 || !/^[A-Za-z0-9.\-:%_]+$/.test(host))
    return false;
  if (host.includes(":")) {
    try {
      return new URL(`http://[${host.split("%")[0]}]/`).hostname.includes(":");
    } catch {
      return false;
    }
  }
  if (/^[\d.]+$/.test(host))
    return (
      /^(\d{1,3}\.){3}\d{1,3}$/.test(host) &&
      host.split(".").every((n) => Number(n) <= 255 && String(Number(n)) === n)
    );
  return host
    .split(".")
    .every((label) => /^[A-Za-z0-9_]([A-Za-z0-9_-]{0,61}[A-Za-z0-9_])?$/.test(label));
}
// Gain, ppm and bias tee, as a change to send while receiving
// (receiver_core::source::Control). Throws InputError like makeInput.
export function makeTuning(values, kind) {
  const bad = (field, message) => {
    throw new InputError(field, message);
  };
  const gainText = String(values.gain ?? "").trim();
  const gain = gainText === "" ? null : Number(gainText);
  const [low, high] = kind === "usb" ? [0, 52.5] : [-10, 100];
  if (gain !== null && (!Number.isFinite(gain) || gain < low || gain > high))
    bad("gain", `ゲインは ${low}–${high} dB を指定するか、空欄で自動にしてください。`);
  const ppm = Number(values.ppm);
  const ppmLimit = kind === "usb" ? 488 : 1000;
  if (!Number.isInteger(ppm) || Math.abs(ppm) > ppmLimit)
    bad("ppm", `周波数補正は −${ppmLimit}–${ppmLimit} の整数を入力してください。`);
  return {
    gain_db: gain,
    ppm,
    bias_tee: values.bias_tee === true,
    gain_optimize: values.gain_auto !== "max",
  };
}
// The gain the automatic gain settled on last time, to start there.
function startGain(values) {
  const gain = values.gain_start;
  return typeof gain === "number" && Number.isFinite(gain) && gain >= 0 && gain <= 60 ? gain : null;
}
export function makeInput(values, channels) {
  const bad = (field, message) => {
    throw new InputError(field, message);
  };
  const number = (id, min, max, integer = false) => {
    const n = Number(values[id]);
    if (
      String(values[id]).trim() === "" ||
      !Number.isFinite(n) ||
      n < min ||
      n > max ||
      (integer && !Number.isInteger(n))
    )
      bad(
        id,
        `${min.toLocaleString()}–${max.toLocaleString()} の${integer ? "整数" : "数値"}を入力してください。`,
      );
    return n;
  };
  if (!channels.length)
    bad("all", "受信するチャンネルを 1 波以上選んでください。");
  const center_hz = Math.round(number("center", 0.000001, 4294.967295) * 1e6);
  if (values.kind === "wave") {
    if (!values.path.trim()) bad("path", "IQ WAV ファイルを選択してください。");
    return {
      kind: "wave",
      path: values.path.trim(),
      center_hz,
      fast: values.wave_fast === true,
    };
  }
  const sample_rate = number("rate", 9600, 20000000, true);
  if (requiredRate(channels, center_hz) >= sample_rate)
    bad(
      "center",
      `受信対象の ${channels.length} 波が帯域に収まるよう、中心周波数とサンプルレートを設定してください。周波数の中点は ${((Math.min(...channels.map((c) => c.frequency_hz)) + Math.max(...channels.map((c) => c.frequency_hz))) / 2e6).toFixed(6)} MHz です。`,
    );
  const gain_db = values.gain === "" ? null : number("gain", -100, 100);
  if (values.kind === "usb") {
    if (
      !(sample_rate > 225000 && sample_rate <= 300000) &&
      !(sample_rate > 900000 && sample_rate <= 3200000)
    )
      bad(
        "rate",
        "USB 直結は 225001–300000 または 900001–3200000 S/s に対応します。",
      );
    if (gain_db !== null && (gain_db < 0 || gain_db > 52.5))
      bad("gain", "USB 直結のゲインは 0–52.5 dB を指定するか、空欄で自動にしてください。");
    return {
      kind: "usb",
      radio: {
        sample_rate,
        center_hz,
        gain_db,
        ppm: number("ppm", -488, 488, true),
        bias_tee: values.bias_tee === true,
        gain_optimize: values["gain-auto"] !== "max",
        gain_start_db: startGain(values),
      },
    };
  }
  if (values.kind === "rtl_tcp") {
    const host = values.host.trim();
    if (!validHost(host))
      bad(
        "host",
        "利用する RTL-TCP サーバーの IPv4 / IPv6 アドレスかホスト名（例: raspberrypi.local）を入力してください。",
      );
    const port = number("port", 1, 65535, true),
      ppm = number("ppm", -1000, 1000, true);
    if (!rtlTcpRateSupported(sample_rate))
      bad(
        "rate",
        "RTL-TCP は 225001–300000 または 900001–3200000 S/s に対応します。受信対象の全周波数が収まるレートを指定してください。",
      );
    if (gain_db !== null && gain_db < -10)
      bad(
        "gain",
        "RTL-TCP のゲインは −10–100 dB を指定するか、空欄で自動にしてください。",
      );
    return {
      kind: "rtl_tcp",
      radio: {
        host: values.host.trim(),
        port,
        sample_rate,
        center_hz,
        gain_db,
        ppm,
        bias_tee: values.bias_tee === true,
        gain_optimize: values["gain-auto"] !== "max",
        gain_start_db: startGain(values),
      },
    };
  }
  if (!values.args.trim())
    bad("args", "SDR を検索して選択するか、SoapySDR 引数を入力してください。");
  return {
    kind: "sdr",
    radio: {
      args: values.args.trim(),
      sample_rate,
      center_hz,
      gain_db,
      antenna: values.antenna,
      channel: number("rx-channel", 0, 255, true),
      ppm: number("ppm", -1000, 1000, true),
      stream_args: (values["stream-args"] ?? "").trim(),
      bias_tee: values.bias_tee === true,
    },
  };
}
