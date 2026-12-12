mod band;
#[cfg(target_os = "macos")]
mod icon;
mod native_audio;
mod preferences;
mod recording_directory;
mod recordings;

use receiver_core::{
    pipeline,
    session::{Config, Session},
    source,
};
use std::sync::{Arc, Mutex};
use tauri::Manager;

/// The current session. The lock is held only to read or replace the handle:
/// stopping, recording and status reads work on a clone of the `Arc`, so a
/// slow stop (joining 22 workers, finalizing files) never blocks the UI
/// thread, the notification or the audio thread waiting for this lock.
#[derive(Default, Clone)]
struct Receiver(Arc<Mutex<Option<Arc<Session>>>>);
impl Receiver {
    fn current(&self) -> Option<Arc<Session>> {
        receiver_core::lock(&self.0).clone()
    }
}
#[derive(Default, Clone)]
struct PreferencesStore(Arc<preferences::Store>);
#[tauri::command]
async fn load_preferences(
    app: tauri::AppHandle,
    state: tauri::State<'_, PreferencesStore>,
) -> Result<Option<preferences::Preferences>, String> {
    let store = state.0.clone();
    let path = preferences::path(&app)?;
    tauri::async_runtime::spawn_blocking(move || store.load(&path))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn save_preferences(
    settings: preferences::Preferences,
    app: tauri::AppHandle,
    state: tauri::State<'_, PreferencesStore>,
) -> Result<(), String> {
    let store = state.0.clone();
    let path = preferences::path(&app)?;
    tauri::async_runtime::spawn_blocking(move || store.save(&path, &settings))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn devices() -> Result<Vec<source::Device>, String> {
    tauri::async_runtime::spawn_blocking(source::enumerate)
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
fn presets(region: String) -> Result<Vec<pipeline::ChannelConfig>, String> {
    Ok(receiver_core::presets::resolve(&region)?.channels)
}
#[tauri::command]
async fn preset_catalog(
    path: Option<String>,
) -> Result<Vec<receiver_core::presets::ReceivePreset>, String> {
    tauri::async_runtime::spawn_blocking(move || match path {
        Some(path) => receiver_core::presets::load_file(std::path::Path::new(&path)),
        None => Ok(receiver_core::presets::catalog()?.to_vec()),
    })
    .await
    .map_err(|e| e.to_string())?
}
/// The Android app never powers a bias tee: a phone would supply that
/// current too, and its settings have no such switch.
#[cfg(target_os = "android")]
fn without_bias_tee(input: &mut receiver_core::session::Input) {
    use receiver_core::session::Input;
    match input {
        Input::Sdr { radio } => radio.bias_tee = false,
        Input::RtlTcp { radio } => radio.bias_tee = false,
        Input::Usb { radio } => radio.bias_tee = false,
        Input::Wave { .. } => {}
    }
}
#[tauri::command]
#[cfg_attr(not(target_os = "android"), allow(unused_mut))]
async fn start(mut config: Config, state: tauri::State<'_, Receiver>) -> Result<(), String> {
    #[cfg(target_os = "android")]
    without_bias_tee(&mut config.input);
    let receiver = state.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let previous = {
            let guard = receiver_core::lock(&receiver);
            if guard.as_ref().is_some_and(|s| s.is_running()) {
                return Err("受信中です。停止してから設定を変更してください。".into());
            }
            guard.clone()
        };
        // A finished session's threads have ended; joining them is quick but
        // happens outside the lock all the same.
        if let Some(old) = previous {
            old.stop();
        }
        let session = Arc::new(Session::start(config)?);
        *receiver_core::lock(&receiver) = Some(session);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn stop(
    state: tauri::State<'_, Receiver>,
) -> Result<receiver_core::recording::RecordingStatus, String> {
    let receiver = state.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let session = receiver_core::lock(&receiver).clone();
        if let Some(s) = session {
            s.stop();
            return Ok(s.stop_recording());
        }
        Ok(receiver_core::recording::RecordingStatus::default())
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn default_recording_directory(app: tauri::AppHandle) -> Result<String, String> {
    recording_directory::default_directory(&app)?
        .into_os_string()
        .into_string()
        .map_err(|_| {
            "初期保存先の文字を読み取れませんでした。別の保存先フォルダーを選択してください。"
                .into()
        })
}
#[tauri::command]
async fn start_recording(
    directory: String,
    options: Option<receiver_core::recording::OutputOptions>,
    app: tauri::AppHandle,
    state: tauri::State<'_, Receiver>,
) -> Result<receiver_core::recording::RecordingStatus, String> {
    let receiver = state.0.clone();
    let default = recording_directory::default_directory(&app).ok();
    tauri::async_runtime::spawn_blocking(move || {
        let session = receiver_core::lock(&receiver)
            .clone()
            .ok_or("受信を開始してから録音してください。")?;
        let directory = std::path::Path::new(&directory);
        recording_directory::prepare(directory, default.as_deref())?;
        session.start_recording_with_options(directory, options.unwrap_or_default())
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn stop_recording(
    state: tauri::State<'_, Receiver>,
) -> Result<receiver_core::recording::RecordingStatus, String> {
    let receiver = state.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let session = receiver_core::lock(&receiver)
            .clone()
            .ok_or("録音中の受信セッションがありません。")?;
        Ok(session.stop_recording())
    })
    .await
    .map_err(|e| e.to_string())?
}
/// Monitor audio pushed to the page as it is decoded, instead of waiting for
/// the page's next status poll: the WebView throttles timers in the
/// background (Android) and while minimized, which made polled audio choppy.
#[derive(Default, Clone)]
struct AudioPush {
    channel: Arc<Mutex<Option<tauri::ipc::Channel<PushedAudio>>>>,
    settings: Arc<Mutex<PushSettings>>,
    started: Arc<std::sync::OnceLock<()>>,
}
#[derive(Clone, Default, serde::Deserialize, PartialEq)]
struct PushSettings {
    enabled: bool,
    selected: Option<String>,
    automatic: bool,
}
#[derive(Clone, serde::Serialize)]
struct PushedAudio {
    /// The channel the frames are for (the automatic choice when enabled).
    channel: Option<String>,
    frames: Vec<pipeline::Audio>,
}
/// Every 40 ms (one radio frame) while enabled.
const PUSH_EVERY: std::time::Duration = std::time::Duration::from_millis(40);
#[tauri::command]
async fn subscribe_monitor_audio(
    channel: tauri::ipc::Channel<PushedAudio>,
    receiver: tauri::State<'_, Receiver>,
    push: tauri::State<'_, AudioPush>,
) -> Result<(), String> {
    *receiver_core::lock(&push.channel) = Some(channel);
    let (receiver, push) = (receiver.inner().clone(), push.inner().clone());
    push.started.clone().get_or_init(move || {
        let spawned = std::thread::Builder::new()
            .name("monitor-push".into())
            .spawn(move || loop {
                std::thread::sleep(PUSH_EVERY);
                let settings = receiver_core::lock(&push.settings).clone();
                if !settings.enabled {
                    continue;
                }
                let Some(session) = receiver.current() else {
                    continue;
                };
                let (channel, frames) = session
                    .take_monitor_audio_chosen(settings.selected.as_deref(), settings.automatic);
                if frames.is_empty() {
                    continue;
                }
                let mut target = receiver_core::lock(&push.channel);
                let failed = target
                    .as_ref()
                    .is_some_and(|c| c.send(PushedAudio { channel, frames }).is_err());
                if failed {
                    // The page went away (reload): it subscribes again.
                    *target = None;
                }
            });
        if let Err(e) = spawned {
            receiver_core::diag::note(format!("音声の送出を開始できません：{e}"));
        }
    });
    Ok(())
}
/// AI noise reduction of the monitor audio (see `receiver_core::denoise`).
#[tauri::command]
fn set_noise_reduction(enabled: bool) {
    receiver_core::denoise::set_enabled(enabled);
}
/// What the pushed monitor audio carries; `enabled` false stops draining.
#[tauri::command]
async fn set_monitor_push(
    settings: PushSettings,
    push: tauri::State<'_, AudioPush>,
) -> Result<(), String> {
    *receiver_core::lock(&push.settings) = settings;
    Ok(())
}
/// Gain, frequency correction or bias tee while receiving (see
/// `receiver_core::source::Control`; absent fields stay as they are).
#[tauri::command]
#[cfg_attr(not(target_os = "android"), allow(unused_mut))]
async fn set_tuning(
    mut control: receiver_core::source::Control,
    state: tauri::State<'_, Receiver>,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        control.bias_tee = None;
    }
    state
        .current()
        .ok_or("受信中に変更してください。")?
        .set_control(control)
}
/// Connection test for RTL-TCP: connect, read the header, disconnect.
#[tauri::command]
async fn test_rtl_tcp(
    radio: receiver_core::rtl_tcp::Config,
) -> Result<receiver_core::rtl_tcp::Probe, String> {
    tauri::async_runtime::spawn_blocking(move || {
        receiver_core::rtl_tcp::probe(&radio, &std::sync::atomic::AtomicBool::new(false))
    })
    .await
    .map_err(|e| e.to_string())?
}
#[derive(serde::Serialize)]
struct Snapshot {
    status: receiver_core::session::Overview,
    audio: Vec<pipeline::Audio>,
}
/// `audio: false` leaves the monitor PCM for the Android native player.
/// Asynchronous, so it never runs on (and never blocks) the UI thread.
#[tauri::command]
async fn snapshot(
    selected: Option<String>,
    automatic: Option<bool>,
    audio: Option<bool>,
    state: tauri::State<'_, Receiver>,
) -> Result<Option<Snapshot>, String> {
    Ok(state.current().map(|s| {
        let (status, audio) = s.snapshot_with_options(
            selected.as_deref(),
            automatic.unwrap_or(false),
            audio.unwrap_or(true),
        );
        Snapshot { status, audio }
    }))
}
/// Folders that may hold recordings: the defaults plus the configured folder.
fn recording_roots(app: &tauri::AppHandle, directory: Option<String>) -> Vec<std::path::PathBuf> {
    let mut candidates = Vec::new();
    candidates.extend(recording_directory::default_directory(app).ok());
    candidates.extend(recording_directory::app_music_directory(app).ok());
    candidates.extend(
        directory
            .filter(|d| !d.trim().is_empty())
            .map(|d| std::path::PathBuf::from(d.trim())),
    );
    recordings::roots(candidates)
}
#[tauri::command]
async fn list_recordings(
    directory: Option<String>,
    app: tauri::AppHandle,
) -> Result<Vec<recordings::RecordingSession>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        Ok(recordings::list(&recording_roots(&app, directory)))
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn read_recording(
    path: String,
    directory: Option<String>,
    app: tauri::AppHandle,
) -> Result<tauri::ipc::Response, String> {
    tauri::async_runtime::spawn_blocking(move || {
        recordings::read(&recording_roots(&app, directory), &path).map(tauri::ipc::Response::new)
    })
    .await
    .map_err(|e| e.to_string())?
}
/// Deletes one recorded call from the recordings browser.
#[tauri::command]
async fn delete_recording(
    path: String,
    directory: Option<String>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        recordings::delete(&recording_roots(&app, directory), &path)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn set_native_monitor(
    settings: native_audio::Settings,
    receiver: tauri::State<'_, Receiver>,
    monitor: tauri::State<'_, native_audio::NativeMonitor>,
) -> Result<(), String> {
    monitor.update(settings, &receiver)
}
/// JNI entry points for io.jrradio.receiver.UsbDongle (Kotlin): the app opens
/// the dongle with Android's USB API and hands its descriptor to the built-in
/// driver, and asks whether a session is waiting for one.
#[cfg(target_os = "android")]
mod usb_jni {
    use std::ffi::c_void;
    #[no_mangle]
    /// `identity`: 1 = RTL-SDR Blog V4, 2 = another dongle, 0 = unknown
    /// (from Android's UsbDevice manufacturer/product names).
    pub extern "system" fn Java_io_jrradio_receiver_UsbDongle_offerFd(
        _env: *mut c_void,
        _class: *mut c_void,
        fd: i32,
        identity: i32,
    ) {
        receiver_core::usb::offer_fd(fd, receiver_core::usb::Identity::from_code(identity));
    }
    #[no_mangle]
    pub extern "system" fn Java_io_jrradio_receiver_UsbDongle_wantsDevice(
        _env: *mut c_void,
        _class: *mut c_void,
    ) -> u8 {
        u8::from(receiver_core::usb::wants_device())
    }
}
/// Diagnosis: save the next `seconds` (10 by default) of raw IQ as a WAV in
/// the recordings folder's IQ subfolder (the IQ WAV input replays it).
/// Returns the file path; progress is in the snapshot's `iq_capture`.
#[tauri::command]
async fn capture_iq(
    directory: Option<String>,
    seconds: Option<f64>,
    state: tauri::State<'_, Receiver>,
    app: tauri::AppHandle,
) -> Result<String, String> {
    let folder = match directory.filter(|d| !d.trim().is_empty()) {
        Some(d) => std::path::PathBuf::from(d.trim()),
        None => recording_directory::default_directory(&app)?,
    }
    .join(recordings::IQ_FOLDER);
    std::fs::create_dir_all(&folder).map_err(|e| format!("IQ の保存先を作れませんでした。{e}"))?;
    let session = state.current().ok_or("受信中に保存してください。")?;
    let overview = session.status(None, false);
    let path = folder.join(receiver_core::session::iq_capture_file_name(
        overview.center_hz,
        overview.sample_rate,
    ));
    session.capture_iq(path.clone(), seconds.unwrap_or(10.0))?;
    // The diagnosis beside it (same name, .txt): the state now and the
    // notes so far, such as how every channel lost sync.
    if let Err(e) = std::fs::write(path.with_extension("txt"), session.diagnostic_report()) {
        receiver_core::diag::note(format!("診断を保存できませんでした：{e}"));
    }
    Ok(path.to_string_lossy().into_owned())
}
/// Saves every call's IQ to the recordings folder's IQ subfolder while
/// receiving (see `receiver_core::session::set_iq_on_calls`); `enabled`
/// false stops it.
#[tauri::command]
async fn set_iq_on_calls(
    enabled: bool,
    directory: Option<String>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    let folder = if enabled {
        Some(
            match directory.filter(|d| !d.trim().is_empty()) {
                Some(d) => std::path::PathBuf::from(d.trim()),
                None => recording_directory::default_directory(&app)?,
            }
            .join(recordings::IQ_FOLDER),
        )
    } else {
        None
    };
    receiver_core::session::set_iq_on_calls(folder);
    Ok(())
}
#[tauri::command]
async fn list_iq_captures(
    directory: Option<String>,
    app: tauri::AppHandle,
) -> Result<Vec<recordings::RecordingFile>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        Ok(recordings::list_iq(&recording_roots(&app, directory)))
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn delete_iq_capture(
    path: String,
    directory: Option<String>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        recordings::delete_iq(&recording_roots(&app, directory), &path)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
fn native_audio_status(
    monitor: tauri::State<'_, native_audio::NativeMonitor>,
) -> native_audio::Stats {
    monitor.stats()
}
#[tauri::command]
async fn play_test_sound(
    receiver: tauri::State<'_, Receiver>,
    monitor: tauri::State<'_, native_audio::NativeMonitor>,
) -> Result<(), String> {
    monitor.play_test(&receiver)
}
/// What the frontend needs to adapt to the host: Android has no SoapySDR and
/// no folder picker, but can start an on-device RTL-TCP driver app.
#[derive(serde::Serialize)]
struct Platform {
    android: bool,
    soapy: bool,
    /// The simplified JR-CLRR layout (Android and macOS builds of this fork).
    simple: bool,
    name: Option<&'static str>,
    /// Commit this app was built from (set by the CI workflows).
    build: Option<&'static str>,
}
#[tauri::command]
fn platform() -> Platform {
    Platform {
        android: cfg!(target_os = "android"),
        soapy: cfg!(not(target_os = "android")),
        simple: cfg!(any(target_os = "android", target_os = "macos")),
        name: if cfg!(target_os = "android") {
            Some("JR-CLRR For Android")
        } else if cfg!(target_os = "macos") {
            Some("JR-CLRR For Mac")
        } else {
            None
        },
        build: option_env!("JR_CLRR_BUILD"),
    }
}
/// Starts the "Rtl-sdr driver" app (marto.rtl_tcp_andro), which owns the USB
/// dongle and serves it as an rtl_tcp server on this phone.
#[tauri::command]
fn start_rtl_driver(app: tauri::AppHandle, port: u16) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        use tauri_plugin_opener::OpenerExt;
        app.opener()
            .open_url(format!("iqsrc://-a 127.0.0.1 -p {port} -n 1"), None::<&str>)
            .map_err(|e| {
                format!(
                    "RTL-SDR ドライバーを起動できませんでした。「Rtl-sdr driver」アプリがインストールされているか確認してください。{e}"
                )
            })
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, port);
        Err("ドライバーの起動は Android 版のみ対応しています。".into())
    }
}
/// Inside "JR-CLRR For Mac.app" the SoapySDR RTL-SDR module is bundled in
/// Contents/Resources/SoapySDR/modules (see .github/workflows/macos.yml), so
/// the dongle works without Homebrew. A user-set plugin path wins.
#[cfg(target_os = "macos")]
fn use_bundled_soapy_modules() {
    if std::env::var_os("SOAPY_SDR_PLUGIN_PATH").is_some() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if let Some(dir) = exe
        .parent()
        .map(|d| d.join("../Resources/SoapySDR/modules"))
        .filter(|d| d.is_dir())
    {
        std::env::set_var("SOAPY_SDR_PLUGIN_PATH", dir);
    }
}
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(target_os = "macos")]
    use_bundled_soapy_modules();
    let builder = tauri::Builder::default();
    #[cfg(target_os = "android")]
    let builder = builder.plugin(tauri_plugin_opener::init());
    let receiver = Receiver::default();
    let monitor = native_audio::NativeMonitor::default();
    // The notification's band map reads the same receiver and player.
    #[cfg(target_os = "android")]
    band::register(receiver.clone(), monitor.clone());
    builder
        .setup(|app| {
            #[cfg(target_os = "macos")]
            icon::set_dock_icon()?;
            // Left by versions that kept a connection log.
            if let Ok(dir) = tauri::Manager::path(app).app_data_dir() {
                for name in ["connection.log", "connection.prev.log"] {
                    let _ = std::fs::remove_file(dir.join(name));
                }
            }
            Ok(())
        })
        .manage(receiver)
        .manage(AudioPush::default())
        .manage(PreferencesStore::default())
        .manage(monitor)
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            platform,
            start_rtl_driver,
            set_native_monitor,
            play_test_sound,
            native_audio_status,
            capture_iq,
            list_iq_captures,
            delete_iq_capture,
            list_recordings,
            read_recording,
            delete_recording,
            devices,
            load_preferences,
            save_preferences,
            presets,
            preset_catalog,
            start,
            stop,
            default_recording_directory,
            start_recording,
            stop_recording,
            snapshot,
            set_tuning,
            test_rtl_tcp,
            subscribe_monitor_audio,
            set_noise_reduction,
            set_iq_on_calls,
            set_monitor_push
        ])
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                // Android destroys the window when the app is swiped away or
                // when it reclaims memory in the background: reception goes on
                // in the foreground service (stopped from its notification or
                // the reopened app). Elsewhere closing the window ends it.
                #[cfg(target_os = "android")]
                {
                    let _ = window;
                    receiver_core::diag::note("画面が閉じられました（受信は続けます）");
                }
                #[cfg(not(target_os = "android"))]
                {
                    let session = receiver_core::lock(&window.state::<Receiver>().0).take();
                    if let Some(session) = session {
                        // Closing the app: wait so recordings are finalized.
                        session.stop();
                    }
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("Unable to run receiver");
}
