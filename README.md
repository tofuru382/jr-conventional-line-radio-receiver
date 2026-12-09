# JR Conventional-line Radio Receiver

English | [日本語](README.ja.md)

Version: **v1.8.0**

Author: KIRISHIKI Yudai <yudai.kirishiki@protonmail.com>

A desktop receiver for digital train radio on JR conventional lines, built with Rust, Tauri 2, and SoapySDR.
It **demodulates 22 channels at once from one wideband IQ stream and decodes each channel's voice and data independently**.
The interface is in Japanese; this guide gives each on-screen label with its English meaning.
“バージョン情報” (About), at the bottom of the window, shows the product name, version, and author.

![The main window while stopped, with JR East's 22 channels ready to receive over RTL-TCP](docs/images/screenshot.png)

## Getting started

Install stable Rust, the **SoapySDR 0.8 or 0.9 development libraries**, the SoapySDR module for your hardware,
and the [Tauri prerequisites for your OS](https://v2.tauri.app/start/prerequisites/).
The frontend is plain HTML, CSS, and JavaScript, so building and running the app needs no Node.js or npm.
The UI tests use Node.js 24.15 or later and `npm ci`.

Ubuntu / Debian example (package names vary by distribution):

```sh
sudo apt install build-essential pkg-config libsoapysdr-dev soapysdr-tools \
  libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libssl-dev
# Add the module for your device, such as soapysdr-module-rtlsdr.
cargo run --release -p jr-receiver-desktop
```

Use `--release` for reception. `Cargo.lock` is committed.
GitHub Actions builds GUI and CLI binaries for Linux x86_64, Windows x64, and macOS Apple Silicon / Intel.
Manual runs only produce artifacts; pushing a tag that matches the version, such as `v1.8.0`, also publishes a GitHub Release.
Windows archives bundle the SoapySDR DLL; Linux uses the system's SoapySDR 0.8 and macOS uses Homebrew's SoapySDR (0.9).
See the [release guide](docs/RELEASE.md) for builds, runtime dependencies, CI, and publishing.
Local builds and launches have been tested on Linux only. There are no installers, publisher signatures, or notarization.

## Simultaneous reception

[`ui/radio-presets.json`](ui/radio-presets.json) defines channels and receive profiles separately in a custom JSON format, shared by the GUI and CLI as built-in presets.
The desktop app can also load an external file in the same format, without rebuilding.
While stopped, open the settings button at the top right → “プリセットファイル” (Preset file) → “JSON ファイルを選択” (Select JSON file).
“再読み込み” (Reload) applies edits; “組み込みに戻す” (Restore built-in) returns to the three built-in operator profiles.

1. Open the settings button at the top right and choose an input. For RTL-TCP, enter the server's **IP address and port** (empty on first launch).
   For local hardware, choose “SoapySDR デバイス” (SoapySDR device) and pick one with “検索” (Find).
   Advanced settings take SoapySDR arguments, an RX channel index, and an antenna.
2. In settings, choose a receive profile, then check the channels to receive in the channel list on the left. The default is JR East's 22 channels.
   Or use **“路線から選ぶ” (Choose by line)**: search by line, station, or D number, select one or more sections, review their frequencies, and apply. Reception still starts only with “受信を開始”. See [route selection and external route data](docs/ROUTES.md).
   The built-in profiles are JR East (22 channels), JR Central (3), and JR West (19), each with only that operator's frequencies.
   The default “簡易” (Compact) view shows frequency, allocation, and sync state on one line per channel.
   “詳細” (Detailed) shows format and voice/data counts in a table and widens the list. Switching views does not affect reception, recording, the selected channel, or the search.
3. The defaults are a center frequency of **352.603125 MHz** and a requested rate of **240,000 S/s**.
   Buttons under the fields set common rates: 240k, 288k, 1.024M, 2.048M, and 2.4M for RTL-TCP; 240k, 250k, 1M, and 2.048M for SoapySDR. The button for the current rate stays pressed.
   If the rate is outside the RTL-TCP ranges or too low to demodulate every enabled channel at the current center, a note below says so and gives the required rate. Starting reception validates the field value.
   SoapySDR checks bandwidth against the rate and center frequency read back from the device.
   RTL-TCP cannot read settings back, so the app shows and uses the requested values.
   Changing profiles sets its center and recommended rate: **352.603125 MHz** for JR East / West,
   **352.625000 MHz** for JR Central, and **240 kS/s** for all three.
   For IQ WAV input, the center frequency you entered is kept.
4. “受信を開始” (Start reception) processes every checked channel. Launching the app does not connect to a server.
   Select a frequency to see its sync state, EVM, constellation, and decoded data.
5. “音声を聴く” (Listen) plays the selected channel. **“通話を自動選択” (Auto-select calls)** is on by default. Both checkboxes sit in the session bar at the top.
   When calls overlap, the one that started first wins; when it ends, the earliest call still active takes over.
   **Selecting a frequency manually pins that channel**, and the channel stays selected. Turn auto-select back on to resume switching.
   All other channels keep decoding and synthesizing voice; the speaker plays one channel at a time.
6. Under “録音・データ保存” (Recording and data output) in settings, choose WAV, raw-frame JSONL, or data-message JSONL, and the output folder.
   “保存を開始” (Start saving) in the session bar saves every channel being received. Only WAV is on by default.

The constellation and EVM use the signal after receive filtering, timing recovery, carrier correction, and inter-symbol interference cancellation.
That last step uses the sequence detector's current best channel estimate. The plot keeps the received amplitude and phase scatter rather than showing ideal decided symbols.
EVM is an uncalibrated tuning aid, not an SNR or error-rate measurement.

The channels span 352.53750–352.66875 MHz at 6.25 kHz spacing, 131.25 kHz in total.
With the demodulation filter margin, receiving all of them needs a complex sample rate above 139.65 kS/s.
Leave extra margin for your hardware's usable bandwidth and anti-aliasing.
If a device does not support 240 kS/s, choose a higher supported rate such as 1.024 MS/s.
Hardware support depends on the available [SoapySDR drivers](https://github.com/pothosware/SoapySDR/wiki).

### Screen layout

The app fills the window as one screen and the page itself does not scroll; lists and logs scroll inside their panes.

- **Session bar (top):** state, “受信を開始” (Start) and “停止” (Stop), the synchronized count, the two audio checkboxes, the save state with “保存を開始” / “保存を停止”, and the settings button. The settings button names the profile and the input or endpoint, and is outlined when no RTL-TCP server is set.
- **Channels (left):** the band map, “路線から選ぶ”, search, receive-all, and the list. The band map places every channel at its frequency: green is synchronized, a tall amber bar carries a call, red is an error, and an outline is excluded. Search only filters the list; it never changes which channels are received.
- **Selected-channel monitor (top right):** frequency and allocation, diagnostics, the constellation, volume, and decoder settings.
- **Received data and operation monitor (bottom right):** side by side. The received-data pane names its channel, which links to the channel list.
- **Status bar (bottom):** running totals of valid data, voice frames, and dropped processing blocks, input details, saving progress, and version information.

Receive and saving settings live in a panel that slides in from the right when you select the settings button; the live screen stays visible behind it.
Preset errors and invalid setting values open this panel automatically and focus the field to fix.
“更新を一時停止” (Pause updates) freezes the message log while decoding and the operation monitor continue.
Windows 64rem wide or less, or 40rem tall or less, stack the monitor, channels, received data, and operation monitor in one scrolling column. When the list is narrow, the detailed view becomes cards.

### Operation monitor

“運行把握モニタ” (Operation monitor) shows, per line, delayed trains, trains on the line, three delay classes, the maximum delay, and that train's number, from supported JR East common-channel messages. Receive the common channel in the “一斉” format.
It updates independently of audio selection, saving, and the message-log pause. Narrow layouts show each line as a labeled record, and missing values read “不明” (Unknown), not zero.

Message timestamps are not interpreted until the prefix format is known. The monitor shows only the computer's last reception time, labeled “最終受信日時（JST）” (or “最終読取日時（JST）” during IQ WAV playback). That time is not when the information was created, and the table may not reflect current service. No age or ordering is inferred from the prefix.

Complete, validated tables replace the display in reception order. An identical prefix and table update the reception time and repeat count; any change starts a new count. IQ loss keeps the last complete table and its time. A new receive session or a preset change clears it.

The decoder supports the verified `0x22 / C9` common-channel form: an 11-byte prefix, an LH5 archive, and a `0x87` table of seven 21-byte rows. RS/CRC validation and archive header and content checks are required. Other layouts are not guessed from partial data.

### RTL-TCP

RTL-TCP accepts IPv4 or IPv6 addresses (scoped ones such as `fe80::1%wlan0` too) or host names such as `raspberrypi.local`. “接続テスト” (Test connection) checks the server and its tuner without starting reception. Requested rates are 225001–300000 or 900001–3200000 S/s.
An empty gain field selects automatic gain: the app starts at the tuner's highest gain, steps it down while the 8-bit ADC clips, and raises it again gradually after a long stretch with headroom. rtl_tcp's own tuner AGC is not used, because it clips the wideband input and loses frame sync. A number sets manual gain. The ppm correction must be an integer.
The automatic gain method (“自動ゲインの方式”) defaults to “受信状態から最適化” (optimise by what decodes; RTL-TCP with an R820T / R828D, and the built-in USB driver). When reception starts, the app spends about 30 seconds stepping through 11 gains (none above one that clips heavily). At each it measures the noise floor in bins without JR channels and counts the frames all channels decode as voice or data from that gain's IQ. So that a change on the air meanwhile (a call starting, say) does not favour whichever gains came later, the gains that came close to the best (at least 60 % of the most frames: the lowest, the highest and one between) are then received again in turns, three times each, and their totals decide. Of the gains within 10 % of the most frames, it picks the one nearest the noise floor's choice (the lowest gain at which the tuner's noise stands 8 dB above the ADC's, short of intermodulation and clipping). A tuner desensitized by strong stations that the floor does not show therefore still loses. With nothing decodable on the air, the floor alone decides. Afterwards clipping lowers the gain at once. While no call is active, every 20 seconds it tries the next gain up or down for one second and moves there when at least 5 % more frames decode than at its own gain just before and after, so it follows a move or a change on the air step by step (a call starting or clipping during the trial returns at once). The whole choice is redone, only while no call is active, when the floor has moved for over 30 seconds and every 30 minutes. The chosen gain and the reason are shown under the settings. “飽和しない最大（従来）” is the automatic gain described above: the highest gain that does not clip, which can overload the tuner near strong stations. Settings saved by earlier versions switch to the new method.
Gain, ppm correction, bias tee and the automatic gain method can be changed while receiving and take effect without a restart. Turn the bias tee (power for an antenna or LNA over the coax) on only for equipment built for it. The Android app has no bias tee setting and never powers it.
RTL-TCP is an extra Rust TCP input alongside SoapySDR, not a replacement.
The protocol does not report server-side IQ loss or rejected settings. “処理欠落” (Dropped blocks) counts drops in the app's own worker queues only;
it does not prove the server delivered every sample. When fewer samples arrive than requested for a while, an estimated loss (“推定欠落”) is shown.

rtl_tcp traffic is neither encrypted nor authenticated (about 3.8 Mbit/s at 240 kS/s, 16 Mbit/s at 1.024 MS/s). Outside your own LAN, do not expose the port to the internet: use SSH port forwarding (for example `ssh -N -L 1234:localhost:1234 pi@raspberrypi.local`, then connect to `127.0.0.1`, port `1234`) or a VPN such as WireGuard or Tailscale.

## Persistent settings

The desktop app saves changes automatically and restores them at the next launch:

- Input, receive profile, center frequency, sample rate, gain, and the automatic gain method.
- External preset file path, if any.
- RTL-TCP address, port, and ppm correction.
- SoapySDR device arguments, RX channel, and antenna; IQ WAV file path.
- Whether saving is on, the output folder, and the selected output formats.

Saved center frequencies and rates are not replaced by profile defaults at startup, and deliberately empty fields stay empty.
Startup restores settings only; reception starts when you press start. If saving was on, it resumes once reception is ready.
Closing the window waits for pending writes, including recent edits.

Settings are stored as versioned JSON in `settings.json` in Tauri's app config directory. Source files and presets are never modified.

| OS | Location |
| --- | --- |
| Linux | `$XDG_CONFIG_HOME/io.jrradio.receiver/settings.json`, or `~/.config/io.jrradio.receiver/settings.json` when unset |
| macOS | `~/Library/Application Support/io.jrradio.receiver/settings.json` |
| Windows | `%APPDATA%\io.jrradio.receiver\settings.json` |

Each write goes to a temporary file first, then replaces the original. If a write fails, “保存を再試行” (Retry saving) saves the latest input.
A corrupt file or unsupported version is never overwritten; the error shows its path.
Fix or move the file, then select “設定を再読み込み” (Reload settings). Nothing is saved while restoration is failing.
The browser preview does not save settings.

## Automatic call selection

Call order comes from each call's first valid voice frame, compared on the IQ timeline shared by all channels, not from thread scheduling.
Decisions wait 120 ms to allow for sync acquisition; ties follow preset order.
A call ends when valid voice frames stop for **one second**; volume and silent PCM are not used.
Short reception gaps keep priority. Calls that end while waiting are skipped. IQ loss or resync resets call state.
On switching, playback starts from the last 600 ms of audio instead of replaying the queued call.
That limit applies on entry and to unselected channels. While you stay on one channel, queued PCM plays in order, even when RTL-TCP delivers about half a second at once. The five-second queue still bounds memory.
The end of synthesized speech still plays after a brief signal loss. While a channel is pinned, late auto-select responses are ignored.

## Recording and data output

Once the state shows “受信中” (Receiving), select **“保存を開始” (Start saving)** in the session bar.
Saving then stays on for later sessions, including after a restart; stopping reception, reaching end of file, or quitting does not turn it off. “保存を停止” (Stop saving), or “保存を無効にする” (Turn off saving) while idle, turns it off. Older settings files without this preference default to off. If an automatic start fails, the app shows an error and keeps receiving without retrying.
Choose formats and the output folder under “録音・データ保存” in settings. Starting without a folder opens settings there. The status bar shows the session folder.
Formats are independent, so JSONL-only output works. Stop saving before changing them.
Saving errors appear at the top of the window while reception continues.

The default folder is `JR Conventional-line Radio Receiver/Recordings` in your Music folder:
the known Music folder on Windows, `~/Music` on macOS, and `XDG_MUSIC_DIR` on Linux, with `~/Music` as the fallback.
Earlier versions used the misspelled `JR Cconventional-line Radio Receiver/Recordings`; settings carried over from them keep that folder.
The default folder is created when recording starts. You can also choose or type another existing folder.
If the default cannot be resolved or created, the section shows an error so you can pick another.

Every checked channel is recorded, regardless of the displayed channel, search, mute, or volume.
“保存を停止” keeps reception running. Stopping reception, finishing IQ WAV playback, or closing the app also finalizes the recording.
After stopping, you can choose another folder and start again.

- Format: **8 kHz, 16-bit PCM, mono WAV** of voice decoded after saving starts.
- Location: a new `recording-YYYYMMDDTHHMMSS.sssZ-NNN/` folder (UTC time plus a collision counter) inside the chosen folder.
  WAV names hold the frequency and a sequence number, such as `352537500Hz-000001.wav`. Existing files are never overwritten.
- A WAV is created only for channels that produce audio. Without audio, the count stays at zero; selected JSONL files and session metadata are still saved.
- Gaps of up to five seconds are filled with silence. Longer gaps, resync, or the 30-minute limit start a new file.
  Each WAV starts at its first audio, so it is not a continuous wall-clock recording.
- `session.json` holds the settings, `files.jsonl` the frequency and frame range of each finalized WAV, and `result.json` the outcome.
- WAV headers are finalized on rotation or stop, so play files after stopping.
  `INCOMPLETE` remains while recording or after a crash. Recovery after a forced quit or power loss is not automatic.

A dedicated thread with a bounded queue does the writing. If storage falls behind or a write fails, saving stops with an error while reception and playback continue.
The displayed audio duration totals PCM across channels, excluding filled silence; it is not elapsed time.

### JSONL output

`raw-frames.jsonl` and `data-messages.jsonl` are written to the same session folder when selected:
UTF-8, one JSON object per line, flushed about every 500 ms and on stop, and finalized on success.
The UI history limit, pause, and duplicate grouping do not affect them; repeated receptions are saved separately.

| File | Contents |
| --- | --- |
| `raw-frames.jsonl` | Each 48-byte frame extracted by the synchronizer, in reception order, as a 96-character `raw_hex` before descrambling or error correction. Includes frames that fail validation. No IQ samples. |
| `data-messages.jsonl` | One `message` per decoder output: type, identity, transmission time when available, decoded fields, message `raw_hex`, and frame range. Includes voice-channel information and uninterpreted types. Fragmented messages appear once assembled. |

Operation tables have `message.kind: "OperationSummary"` and a `message.operation_summary` object. Its `rows` hold `line`, `delayed`, `on_line`, `delay_classes` (3–9, 10–19, 20+ minutes), `max_delay_min`, `train_no`, and the row's `raw_hex`; missing values are `null`. `message.timestamp` is always `null` for these; the outer `received_at` is the computer's decode time. The unknown prefix is not parsed as a date, and reception time is not substituted. `message.raw_hex` keeps the assembled compressed body; `prefix_hex` and `expanded_hex` keep the prefix and decompressed table. `prefix_sum_matches` records an observed byte-sum relationship of unconfirmed meaning; it is not a verified checksum.

Both files include `schema_version: 1`, `received_at`, `channel_id`, `label`, `frequency_hz`, `format`, `epoch`, `index`, and `bit_offset`.
`received_at` is the computer's UTC time at decoding, not the transmitter's clock.
`index` is the 40 ms frame number within the channel's epoch. `bit_offset` is the bit position within the synchronizer's segment and resets after IQ loss.
Raw frames also include `sync_matched`, `marker_errors`, `voice_accepted`, and `corrected_bits` (numeric only for accepted voice frames).
A data-message row's frame position is the frame that emitted the message.
Rows keep processing order within a channel; order across channels may not follow reception time.
`session.json` lists enabled formats in `outputs`; `result.json` records frame and message counts and any error.
A write failure or queue overflow stops the whole session, leaves `INCOMPLETE`, and shows an error.

On Android, “録音を聞く” plays saved recordings inside the app; live audio keeps playing meanwhile and “listen” stays as it is.

### IQ capture (diagnosis)

“IQ を保存” in the version-information dialog (“バージョン情報”) saves 10 or 30 seconds of the raw band (IQ, all channels) while receiving, for tuning the decoder or investigating problems.
Captures go to an `IQ` folder inside the recordings folder, named like `iq-20261123T061112Z-352603125Hz-240000.wav` (UTC time, centre frequency, sample rate). They are PCM16 stereo (I left, Q right): about 9.6 MB per 10 s at 240 kS/s, about 96 MB at 2.4 MS/s.
A thread of its own writes them; if storage falls behind, the capture stops early without stopping reception (what was written replays). Saved captures are listed in the same dialog, with where they were saved. On desktop, “この IQ で受信” (receive this IQ) sets the input kind and centre frequency to that file. The Android version has no IQ WAV input: its captures are for sending on for analysis. A capture contains every call in the band.

With “通話があったら IQ を自動で保存” (save IQ when there is a call) on, every call is saved the same way without pressing anything: from 3 s before the call is heard (decoding lags the IQ) to 2 s after the last call in the band ended, one file per call (calls less than 2 s apart share one) and at most 2 minutes per file (a longer call goes on in the next file). Nothing is written while the band is quiet. It is off by default (about 58 MB per minute at 240 kS/s), applies to every reception until turned off, and is not done while an IQ WAV file is playing. A capture asked for with “IQ を保存” is still possible during a call.

## IQ playback and CLI

Choose “IQ WAV ファイル” (IQ WAV file) in the GUI to decode all selected channels in real time.
Supported: RIFF/WAVE stereo float32 or PCM16, I left and Q right, 9.6 kS/s to 20 MS/s.
The rate comes from the WAV header; **enter the center frequency used when recording**.
RF64 and WAV files whose RIFF length wraps past 4 GiB are rejected; split or convert them to standard RIFF/WAVE first.

```sh
# List SDR devices or print frequency presets as JSON.
cargo run --release -p jr-receiver -- devices
cargo run --release -p jr-receiver -- presets east
cargo run --release -p jr-receiver -- presets --list
cargo run --release -p jr-receiver -- presets central

# Set RTL_TCP_ENDPOINT to your server's IP address and port.
# Receive all 22 channels for 60 seconds, print JSON statistics, then disconnect.
cargo run --release -p jr-receiver -- \
  monitor-tcp "${RTL_TCP_ENDPOINT:?Set the server IP address and port}" 60 240000 352603125 east

# Inspect a WAV header.
cargo run --release -p jr-receiver -- inspect-wave input.wav

# Decode all 22 channels to files. The final 10 limits processing to ten seconds;
# omit it to process the whole input.
cargo run --release -p jr-receiver -- \
  decode-wave input.wav 352600000 new-output east 10

# Decode saved frames.bin / indices.txt files into voice and data.
cargo run --release -p jr-receiver -- \
  decode-frames captured-stream new-decoded-output slotted
```

The output directory must not exist yet. Each frequency gets `audio.wav` (8 kHz mono PCM16),
`data.jsonl` (every validated message reception), and `messages.json` (up to 128 recent grouped messages).
`decode-frames` writes WAV and JSONL under `stream/` and `report.json` at the top level.
No silence is added at either end; gaps between voice frames are kept as silence.
Streams split by a sync bit-phase change are concatenated, with epoch boundaries in the report.
`INCOMPLETE` remains after a failure or interruption. `report.json` gives accepted, rejected, and corrected counts and processing time per channel.
File decoding applies backpressure so no input is lost; unlike live reception, it is not real-time.

File decoding and RTL-TCP input also build without SoapySDR:

```sh
cargo run --release -p jr-receiver --no-default-features -- --help
```

### Demodulator evaluation (synthetic signals, development tool)

`jr-demod-eval` (`crates/demod-eval`) measures demodulator performance without recordings. It is not part of the product (the desktop app and `jr-receiver`) or its releases. The receiver core builds its frame encoders only with the `synthesis` feature, which this tool enables. It encodes voice frames with random payloads, modulates them as π/4-DQPSK (4,800 symbols/s, root raised cosine, roll-off 0.2), passes them through a synthetic channel, and receives them with the production DSP, frame synchronizer, and voice decoder.
The channel is a tapped delay line with per-path delay, power, and carrier offset (`--paths DELAY_US:POWER_DB[:OFFSET_HZ]`), maximum Doppler shift (0 is static), an optional Rician K factor for the first path, carrier offset, and white Gaussian noise. Fading is a Clarke-model sum of sinusoids normalized to unit average power, and Es/N0 refers to average received power.

```sh
# Static two-path (52 µs) channel, and 40 Hz Rayleigh fading (about 120 km/h)
cargo run --release -p jr-demod-eval -- \
  --es-n0 10,14,18,22,26,30 --paths 0:0,52:0 --frames 400 --seeds 3
cargo run --release -p jr-demod-eval -- \
  --es-n0 10,14,18,22,26,30 --doppler 40 --frames 400 --seeds 3
```

It prints a per-Es/N0 summary to standard error and JSON to standard output. Main fields:

| Field | Meaning |
| --- | --- |
| `symbol_error_rate` / `bit_error_rate` | Differential symbol and bit error rates before FEC, aligned with the transmission block by block. Blocks that cannot be aligned count as `symbols_unaligned` |
| `voice_acceptance` | Fraction of transmitted voice frames whose protected bits were accepted correctly |
| `voice_false` | Accepted frames whose protected bits match nothing transmitted (undetected errors) |
| `alternate_accepted` | Frames accepted only through the alternate (RLS) detector. `--single` disables it for comparison |
| `clock_slips` | Symbols the receiver inserted or dropped, counted from alignment changes between blocks |
| `data_accepted` / `data_false` | With `--traffic data`, data frames whose 28 information bytes were recovered exactly, and frames accepted with content never sent |
| `unprotected_bit_errors` | Errors in the 80 payload bits the radio format leaves unprotected, over accepted frames |
| `fade_bins` | Symbols and errors by instantaneous channel power relative to average at each symbol center, split at −20 / −10 / −5 / 0 dB. Separates errors confined to fades (noise-limited) from errors in strong signal (tracking-limited) |

Per-path offsets model several base stations sending the same channel at once: their slightly different carriers beat, and their signals arrive at different times. For example, `--paths 0:0,208:0:5` is two equal-power stations, the second one symbol later and 5 Hz off.
`--traffic data` sends data frames (RS(42,30) and CRC-16). `--hard` decodes without soft reliabilities, to compare soft-decision gain in one build.
`--receiver differential` is a reference detector: a matched filter at the known symbol timing followed by differential detection. It needs no tracking, so it shows what a non-coherent detector achieves on the same channel. It is not used for reception.
The first three frames train acquisition and are excluded. Results are reproducible per seed.

## Implementation and validation

- `crates/jr-conventional-dsp`: frequency translation, filtering, timing and carrier sync, and equalization. There are two sequence detectors. The primary tracks the channel with LMS (low noise; for static or low-SNR reception). The alternate runs RLS on each tap and its rate of change (a constant-velocity model) to follow fast-varying channels, such as a train passing through an area where several base stations send the same channel. The alternate has its own carrier loop, and both output decisions at the same latency. Each also outputs a per-bit reliability (soft decision), from the differential product of ISI-cancelled observations weighted by the channel estimate, so it shrinks in fades and is zero where the signal was lost.
- [`crates/jr-voice`](crates/jr-voice/README.md): pure Rust CELP synthesis, version 1.3.0. It compares current- and next-frame synthesis candidates with seven frames (280 ms) of total lookahead. The fixed model coefficients in `src/models/` are compiled into the executable.
- `crates/receiver-core`: sync, voice-channel decoding, RS / CRC, data assembly, LH5, Japanese/English text, SoapySDR / RTL-TCP, and concurrent receive workers.
  Both decision streams are frame-synchronized separately, and frames covering the same span (starts less than half a frame apart) are paired. The primary frame is used if it decodes as voice or data, otherwise the alternate frame if that does. Chosen frames sit on the 384-bit grid, and `alternate_frames` in the status counts alternate picks. Running both detectors roughly doubles CPU load per channel. The alternate runs only during calls (for three seconds after the last speech frame) and, on the passenger information channel, while it is synchronized; other channels pay for the primary alone. A channel with nothing on it runs neither: it only searches the filtered signal for frame markers (the phase of each one-symbol differential product correlated with three frames of markers, which neighbouring channels leaking in fail by their offset) and wakes when they show, first demodulating the last second it kept, so a transmission is decoded from its start. In a 22-channel field capture both together cut the CPU time by about 40 %.
  Frame sync checks the marker that opens each 128-bit segment and shifts a segment by one symbol when a timing slip inserted or dropped one. Instead of losing lock and spending three frames to reacquire, it keeps the remaining segments and following frames. Reported bit offsets stay on the 384-bit grid.
  Frames the hard-decision decoders reject are decoded again with the reliabilities: soft-decision Viterbi for voice, with errors-and-erasures repair of its Reed–Solomon tail (up to six least reliable bytes erased), and RS(42,30) with up to eight erasures for data. Acceptance still requires the CRCs and, for voice, a matching CRC-16/RS tail.
- `src-tauri` / `ui`: Japanese GUI, reception controls, and Web Audio playback of the selected channel.
- `crates/receiver-cli`: device listing, RTL-TCP monitoring, and IQ / frame-file decoding.
- `crates/demod-eval`: development tool for evaluating the demodulator on synthetic signals and channels; not part of the product or its releases.

IQ is read once and shared through reference-counted buffers with bounded per-channel queues.
Each channel has its own DSP, sync, voice, and data state on its own thread.
Source overflow or queue loss breaks continuity for the affected stream and triggers resync.
IQ queues hold eight blocks per channel. The TCP input queue holds 32 blocks to absorb bursts (up to 1.28 seconds at 240 kS/s).
TCP header reads time out after three seconds, and five seconds without stream data is an error. Disconnects are distinguished from normal completion.
UI snapshots update about every 180 ms. Data history holds 128 messages per channel, and the audio monitor queue five seconds.
Live playback starts with a 440 ms jitter buffer and schedules PCM continuously on the audio clock, before updating UI details. Small arrival delays do not interrupt playing audio. A continuous linear resampler carries the previous sample and fractional position across 40 ms PCM frames and gradually corrects clock drift (at most ±0.5%). Web Audio receives buffers at the output device's rate, scheduled on whole-sample boundaries with playback rate fixed at 1, which avoids interpolation restarts and boundary artifacts between frames. Scheduled playback is capped at 1.5 seconds to absorb batched input and poll jitter. These adjustments affect monitoring only, not recorded WAV samples.
Stopping joins the input and processing threads; restarting creates fresh state.

**AI noise reduction and leveling** (both on by default; they affect live monitoring only, recordings keep the decoded audio)
- Noise reduction runs RNNoise ([nnnoiseless](https://github.com/jneem/nnnoiseless), BSD-3-Clause: a small recurrent neural network trained on speech and noise) on the channel being listened to. The 8 kHz speech is resampled to 48 kHz, cleaned in 10 ms frames and resampled back; the cleaned audio is mixed half and half with the original (a little more of the original where it hears speech). Fully cleaned audio (10–13 dB less noise between words on recorded calls) made voices sound processed; of fully cleaned, half and half and none, half and half was picked by ear as the least processed. The noise between words is a few dB lower, quiet syllables are not lost, and the leveling below still turns down what the network does not hear as speech. It adds 15 ms of delay and about 1 % of one desktop core.
- RNNoise also gives the probability that each 10 ms is speech. With noise reduction on, the leveling uses it: only what it hears as speech sets the speaker's level and turns the gain up (up to +18 dB, since only speech is raised, so a quiet speaker, often the driver relayed from the train, comes level with the dispatcher; +9 dB from loudness alone), what it hears as no speech for more than 160 ms is turned down by 8 dB, and speech is never turned down for being quiet.
- Chimes (the opening chimes of calls and passenger announcements) are played by the voice decoder as the CELP core decodes them. The learned resynthesis is made for speech: it drew a held note down by 8–11 dB and, shaping each frame from those around it, let neighbouring notes sound into it (an echo). Detection: every 10 ms the strongest peak of the last 64 ms either carries a third of the energy and moves under 0.4 %, or carries 85 % of it with its second harmonic under −21 dB, and has no fundamental at a half or a third of its frequency (a voice's harmonic would), in 8 of the last 12 steps. The synthesis looks ahead, so the switch covers 3 frames before a chime to 7 after. On the recorded calls no speech-only call was taken for a chime. Only held tones before the talk (until 1.5 s of other sound has played in the stream; a broadcast may chime twice first) and held for 3 frames in a row are chimes; later ones are a sound behind the speaker (on recorded D2 calls a warning repeating 789/586 Hz once a second under the talk, “fan-fan”), and a held tone that recurs at the same pitch is notched out with its harmonics until 3 s after it last sounded (a recurrence comes back within 0.4–2 s; a repeated opening chime comes later) (the first one or two notes still play; see the jr-voice README).
- Chime frames arrive flagged, so the leveling treats them as chimes from their first instant: they do not count as the speaker, and a chime is turned down once, as it gets loud, so that its loudest plays at about −20 dBFS at most, and never back up while it lasts: its notes keep their decoded levels against each other and fade as decoded (turned down note by note and back up between them, chimes swelled like a volume slider moved up and down). A transmission's first 200 ms are not raised above their decoded level: a chime's rising start, before it is flagged, was raised by up to 13 dB. Noise reduction lets them pass (it fades out a held tone as noise).
- With "音声補正（AI）" off, voice also plays as the CELP core decodes it (recordings too). The resynthesis is smoother, but as it shapes each frame from those around it some voices sound echoed.
- The resynthesis rolls off above about 2.8 kHz (on some speakers 10–20 dB down at 3.4–3.8 kHz against the CELP core), which sounds muffled, so the band above 2.7 kHz is taken from the core: `learned + HP(g · core − learned)` with a 4th-order Butterworth high-pass, leaving the learned output untouched below the crossover; `g` matches the core to the learned level in 1–2 kHz over about 2 s (matched frame by frame it fell on fricatives, whose highs matter most). On the recorded D2/D3 calls the top band went from 6–23 dB under the core to within about 4 dB.
- At the start of a transmission the speaker's level is the loudest of its first 0.2 s of speech, and the gain is not raised before three blocks (60 ms) of it; a quiet first instant used to blast what followed.
- With noise reduction off, loudness alone decides: the speaker's level is the loudest fifth of the last 1.5 s of speech, and only what stays 20 dB below it for more than 160 ms is turned down, by at most 6 dB.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --exclude jr-receiver-desktop
cargo build --release -p jr-receiver-desktop
npm ci
npm test  # Input validation and DOM state transitions, not rendering.
node scripts/check-contrast.mjs
```

To regression-test the actual playback waveform on Linux, run `/usr/bin/python3 scripts/check-audio-webkit.py` with `python3-gi`, `gir1.2-webkit2-4.1`, and a display (or `xvfb-run`). It renders synthetic constant and sine PCM through WebKitGTK at 44.1, 48, and 96 kHz, checks frame-boundary continuity under clock correction, and exits nonzero on failure. It plays no sound and uses no recordings. Serve the same [test page](tests/audio/playback-render.html) locally to test other browsers.
