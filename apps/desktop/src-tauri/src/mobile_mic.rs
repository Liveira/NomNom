//! Virtual Microphone Bridge for NomNom Mobile Manager.
//!
//! Streams raw 48 kHz stereo 16-bit PCM directly from the connected Android phone via
//! `scrcpy-server` (`video=false audio=true audio_codec=raw raw_stream=true`) over ADB TCP
//! (both USB and Wi-Fi), applies lock-free real-time DSP (mute, gain with soft-clipping,
//! smooth noise gate, live VU level telemetry), and renders straight into a Virtual Microphone
//! driver without changing the computer's default speakers:
//! - Windows: native WASAPI `IAudioClient` targeting a Virtual Audio Cable playback endpoint
//!   (such as VB-Audio Virtual Cable `CABLE Input` -> `CABLE Output` mic, VoiceMeeter, VAC,
//!   SteelSeries Sonar or Steam Streaming), plus a one-click official VB-Cable installer.
//! - Linux: native PipeWire / PulseAudio virtual microphone (`NomNom Phone Mic`) created via
//!   `pactl load-module module-null-sink` + `module-remap-source` and fed via `pacat`.

use crate::mobile::{hidden_cmd, locate_adb, locate_scrcpy, record_timeline, stop_child};
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};

type CmdResult<T> = Result<T, String>;

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
const BYTES_PER_FRAME: usize = 4; // stereo i16

#[derive(Debug, Clone, Serialize)]
pub struct VirtualMicEndpoint {
    /// Platform device ID (WASAPI endpoint ID on Windows, sink name on Linux).
    pub id: String,
    /// Render / input endpoint name we feed audio into (e.g. `CABLE Input (VB-Audio Virtual Cable)`).
    pub name: String,
    /// Paired Capture / Microphone name the user picks in Discord, OBS, Zoom or games.
    pub mic_name: Option<String>,
    /// Driver family (`vb-cable`, `voicemeeter`, `vac`, `sonar`, `steam`, `linux-native`, `virtual`, `speaker`).
    pub driver: String,
    /// `virtual_mic` (ready for apps), `virtual_other` (virtual render without active paired mic), or `speaker`.
    pub kind: String,
    pub recommended: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct VirtualMicStatus {
    pub platform: String,
    pub active: bool,
    pub serial: Option<String>,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    pub mic_name: Option<String>,
    pub source: String,
    pub muted: bool,
    pub gain_pct: u32,
    pub noise_gate_db: i32,
    pub monitor_enabled: bool,
    pub has_virtual_driver: bool,
    pub driver_installing: bool,
    pub endpoints: Vec<VirtualMicEndpoint>,
    pub capture_mics: Vec<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MicStartOptions {
    pub device_id: Option<String>,
    pub source: Option<String>,
    pub gain_pct: Option<u32>,
    pub noise_gate_db: Option<i32>,
    pub muted: Option<bool>,
    pub monitor_enabled: Option<bool>,
    pub allow_speaker_fallback: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MicLivePatch {
    pub muted: Option<bool>,
    pub gain_pct: Option<u32>,
    pub noise_gate_db: Option<i32>,
    pub monitor_enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MicLevelEvent {
    pub active: bool,
    pub rms_db: f32,
    pub peak: f32,
    pub gated: bool,
    pub clipping: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DriverInstallProgress {
    pub stage: String,
    pub done: u64,
    pub total: Option<u64>,
}

/// Lock-free live DSP parameters shared between Tauri commands and the real-time audio worker.
pub struct MicLiveControls {
    pub muted: AtomicBool,
    pub gain_pct: AtomicU32,
    pub noise_gate_db: AtomicI32,
    pub monitor_enabled: AtomicBool,
}

impl Default for MicLiveControls {
    fn default() -> Self {
        Self {
            muted: AtomicBool::new(false),
            gain_pct: AtomicU32::new(100),
            noise_gate_db: AtomicI32::new(-90),
            monitor_enabled: AtomicBool::new(false),
        }
    }
}

struct RunningBridge {
    serial: String,
    device_id: String,
    device_name: String,
    mic_name: Option<String>,
    source: String,
    stop: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    started_by_webcam: bool,
    worker: Option<JoinHandle<()>>,
}

pub struct MicBridgeState {
    running: Mutex<Option<RunningBridge>>,
    pub controls: Arc<MicLiveControls>,
    pub driver_installing: AtomicBool,
    pub last_error: Arc<Mutex<Option<String>>>,
    /// Remembered user preference for target endpoint & audio source across starts.
    preferred_device_id: Mutex<Option<String>>,
    preferred_source: Mutex<String>,
}

impl Default for MicBridgeState {
    fn default() -> Self {
        Self {
            running: Mutex::new(None),
            controls: Arc::new(MicLiveControls::default()),
            driver_installing: AtomicBool::new(false),
            last_error: Arc::new(Mutex::new(None)),
            preferred_device_id: Mutex::new(None),
            preferred_source: Mutex::new("mic-voice-communication".to_string()),
        }
    }
}

impl MicBridgeState {
    pub fn is_active_for(&self, serial: &str) -> bool {
        if let Ok(g) = self.running.lock() {
            if let Some(ref b) = *g {
                return b.serial == serial && b.alive.load(Ordering::Relaxed);
            }
        }
        false
    }

    pub fn is_any_active(&self) -> bool {
        if let Ok(g) = self.running.lock() {
            if let Some(ref b) = *g {
                return b.alive.load(Ordering::Relaxed);
            }
        }
        false
    }

    pub fn stop(&self) {
        let taken = self.running.lock().ok().and_then(|mut g| g.take());
        if let Some(mut b) = taken {
            b.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = b.worker.take() {
                let _ = handle.join();
            }
        }
    }

    pub fn stop_if_webcam_owned(&self) {
        let should_stop = self
            .running
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|b| b.started_by_webcam))
            .unwrap_or(false);
        if should_stop {
            self.stop();
        }
    }
}

fn sanitize_source(raw: Option<&str>) -> &'static str {
    match raw.unwrap_or("mic-voice-communication") {
        "mic" => "mic",
        "mic-unprocessed" => "mic-unprocessed",
        "mic-camcorder" => "mic-camcorder",
        "mic-voice-recognition" => "mic-voice-recognition",
        "voice-performance" => "voice-performance",
        _ => "mic-voice-communication",
    }
}

// ======================================================================================
// Real-time PCM DSP processor (pure Rust, unit-tested on all platforms)
// ======================================================================================

struct DspState {
    gate_gain: f32,
}

impl Default for DspState {
    fn default() -> Self {
        Self { gate_gain: 1.0 }
    }
}

struct DspMetrics {
    rms_db: f32,
    peak: f32,
    gated: bool,
    clipping: bool,
}

/// Processes interleaved stereo 16-bit LE PCM frames in-place.
/// Applies mute, gain with smooth soft-clipping, and an envelope noise gate.
fn process_pcm_chunk(
    bytes: &mut [u8],
    muted: bool,
    gain_pct: u32,
    noise_gate_db: i32,
    dsp: &mut DspState,
) -> DspMetrics {
    let frames = bytes.len() / BYTES_PER_FRAME;
    if frames == 0 {
        return DspMetrics {
            rms_db: -96.0,
            peak: 0.0,
            gated: false,
            clipping: false,
        };
    }

    if muted {
        bytes[..frames * BYTES_PER_FRAME].fill(0);
        dsp.gate_gain = 0.0;
        return DspMetrics {
            rms_db: -96.0,
            peak: 0.0,
            gated: false,
            clipping: false,
        };
    }

    let gain = (gain_pct.min(300) as f32) / 100.0;
    let gate_enabled = noise_gate_db > -88;
    let gate_thresh = if gate_enabled {
        10.0_f32.powf((noise_gate_db as f32) / 20.0)
    } else {
        0.0
    };

    // First compute chunk pre-gate peak (after gain) for clean envelope response.
    let mut sum_sq: f64 = 0.0;
    let mut raw_peak: f32 = 0.0;
    for f in 0..frames {
        let off = f * BYTES_PER_FRAME;
        let l = i16::from_le_bytes([bytes[off], bytes[off + 1]]) as f32 / 32768.0;
        let r = i16::from_le_bytes([bytes[off + 2], bytes[off + 3]]) as f32 / 32768.0;
        let al = (l * gain).abs();
        let ar = (r * gain).abs();
        raw_peak = raw_peak.max(al.max(ar));
    }

    let target_gate = if !gate_enabled || raw_peak >= gate_thresh {
        1.0_f32
    } else {
        0.0_f32
    };
    let gated = gate_enabled && target_gate == 0.0;
    // Fast attack (~5ms), smooth release (~90ms) per frame at 48 kHz.
    let alpha = if target_gate > dsp.gate_gain {
        0.008_f32
    } else {
        0.00045_f32
    };

    let mut out_peak: f32 = 0.0;
    let mut clipping = false;

    for f in 0..frames {
        dsp.gate_gain += (target_gate - dsp.gate_gain) * alpha;
        let off = f * BYTES_PER_FRAME;
        let l0 = i16::from_le_bytes([bytes[off], bytes[off + 1]]) as f32 / 32768.0;
        let r0 = i16::from_le_bytes([bytes[off + 2], bytes[off + 3]]) as f32 / 32768.0;

        let mut l = l0 * gain * dsp.gate_gain;
        let mut r = r0 * gain * dsp.gate_gain;

        // Smooth soft-clipper above 0.92 to prevent harsh digital clipping at high boost.
        if l.abs() > 0.92 {
            clipping = true;
            l = l.tanh();
        }
        if r.abs() > 0.92 {
            clipping = true;
            r = r.tanh();
        }

        out_peak = out_peak.max(l.abs().max(r.abs()));
        sum_sq += (l as f64) * (l as f64) + (r as f64) * (r as f64);

        let li = (l.clamp(-1.0, 1.0) * 32767.0) as i16;
        let ri = (r.clamp(-1.0, 1.0) * 32767.0) as i16;
        let lb = li.to_le_bytes();
        let rb = ri.to_le_bytes();
        bytes[off] = lb[0];
        bytes[off + 1] = lb[1];
        bytes[off + 2] = rb[0];
        bytes[off + 3] = rb[1];
    }

    let rms = (sum_sq / ((frames * 2) as f64)).sqrt() as f32;
    let rms_db = if rms > 1e-5 {
        (20.0 * rms.log10()).clamp(-96.0, 0.0)
    } else {
        -96.0
    };

    DspMetrics {
        rms_db,
        peak: out_peak.clamp(0.0, 1.0),
        gated,
        clipping,
    }
}

// ======================================================================================
// Virtual Microphone Driver Classification (shared pure logic + platform enumerators)
// ======================================================================================

fn classify_endpoints(
    renders: &[(String, String)],
    captures: &[String],
) -> Vec<VirtualMicEndpoint> {
    let find_capture = |needles: &[&str]| -> Option<String> {
        captures
            .iter()
            .find(|c| {
                let lc = c.to_lowercase();
                needles.iter().all(|n| lc.contains(n))
            })
            .cloned()
    };

    let mut out = Vec::with_capacity(renders.len());
    for (id, name) in renders {
        let lower = name.to_lowercase();

        let (driver, kind, recommended, mic_name) = if lower.contains("vb-audio")
            && (lower.contains("cable input")
                || lower.contains("cable-a input")
                || lower.contains("cable-b input")
                || lower.contains("cable-c input")
                || lower.contains("cable-d input")
                || lower.contains("hi-fi cable input"))
        {
            let paired = if lower.contains("cable-a") {
                find_capture(&["cable-a output"])
                    .or_else(|| Some("CABLE-A Output (VB-Audio Cable A)".into()))
            } else if lower.contains("cable-b") {
                find_capture(&["cable-b output"])
                    .or_else(|| Some("CABLE-B Output (VB-Audio Cable B)".into()))
            } else if lower.contains("cable-c") {
                find_capture(&["cable-c output"])
                    .or_else(|| Some("CABLE-C Output (VB-Audio Cable C)".into()))
            } else if lower.contains("cable-d") {
                find_capture(&["cable-d output"])
                    .or_else(|| Some("CABLE-D Output (VB-Audio Cable D)".into()))
            } else if lower.contains("hi-fi") {
                find_capture(&["hi-fi cable output"])
                    .or_else(|| Some("Hi-Fi Cable Output (VB-Audio Hi-Fi Cable)".into()))
            } else {
                find_capture(&["cable output", "vb-audio"])
                    .or_else(|| find_capture(&["cable output"]))
                    .or_else(|| Some("CABLE Output (VB-Audio Virtual Cable)".into()))
            };
            ("vb-cable", "virtual_mic", true, paired)
        } else if lower.contains("voicemeeter") && lower.contains("input") {
            let paired = if lower.contains("aux") {
                find_capture(&["voicemeeter", "aux", "output"])
                    .or_else(|| Some("VoiceMeeter Aux Output (VB-Audio)".into()))
            } else if lower.contains("vaio3") {
                find_capture(&["voicemeeter", "vaio3", "output"])
                    .or_else(|| Some("VoiceMeeter VAIO3 Output (VB-Audio)".into()))
            } else {
                find_capture(&["voicemeeter", "output"])
                    .or_else(|| Some("VoiceMeeter Output (VB-Audio)".into()))
            };
            ("voicemeeter", "virtual_mic", true, paired)
        } else if lower.contains("virtual audio cable") {
            let paired = find_capture(&["virtual audio cable"]).or_else(|| Some(name.clone()));
            ("vac", "virtual_mic", true, paired)
        } else if lower.contains("virtual audio driver") || lower.contains("blackhole") {
            let paired = find_capture(&["virtual audio"]).or_else(|| Some(name.clone()));
            ("virtual", "virtual_mic", true, paired)
        } else if lower.contains("steelseries sonar") && lower.contains("microphone") {
            let paired = find_capture(&["steelseries sonar", "microphone"])
                .or_else(|| find_capture(&["sonar"]));
            let is_ready = paired.is_some();
            (
                "sonar",
                if is_ready { "virtual_mic" } else { "virtual_other" },
                is_ready,
                paired,
            )
        } else if lower.contains("steam streaming speakers") {
            let paired = find_capture(&["steam streaming microphone"]);
            let is_ready = paired.is_some();
            (
                "steam",
                if is_ready { "virtual_mic" } else { "virtual_other" },
                false,
                paired,
            )
        } else if lower.contains("cable input")
            || lower.contains("virtual")
            || lower.contains("wave link")
        {
            let paired = find_capture(&["cable output"]).or_else(|| find_capture(&["virtual"]));
            (
                "virtual",
                if paired.is_some() {
                    "virtual_mic"
                } else {
                    "virtual_other"
                },
                paired.is_some(),
                paired,
            )
        } else {
            ("speaker", "speaker", false, None)
        };

        out.push(VirtualMicEndpoint {
            id: id.clone(),
            name: name.clone(),
            mic_name,
            driver: driver.to_string(),
            kind: kind.to_string(),
            recommended,
        });
    }

    // Sort: recommended virtual mics first, then other virtual mics, then virtual_other, then speakers.
    out.sort_by_key(|e| {
        let tier = match (e.kind.as_str(), e.recommended) {
            ("virtual_mic", true) => 0,
            ("virtual_mic", false) => 1,
            ("virtual_other", _) => 2,
            _ => 3,
        };
        (tier, e.name.to_lowercase())
    });
    out
}

#[cfg(windows)]
fn enumerate_audio_endpoints() -> (Vec<VirtualMicEndpoint>, Vec<String>) {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::{
        eCapture, eRender, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED, STGM_READ,
    };

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: matches a successful CoInitializeEx on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    // SAFETY: standard COM initialization and WASAPI read-only device enumeration.
    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _guard = ComGuard(init.is_ok());

        let Ok(enumerator) =
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return (Vec::new(), Vec::new());
        };

        let read_flow = |flow| -> Vec<(String, String)> {
            let mut items = Vec::new();
            let Ok(coll) = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else {
                return items;
            };
            let count = coll.GetCount().unwrap_or(0);
            for i in 0..count {
                let Ok(dev) = coll.Item(i) else { continue };
                let id = match dev.GetId() {
                    Ok(pw) => {
                        let s = pw.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(pw.0 as *const _));
                        s
                    }
                    Err(_) => continue,
                };
                let name = dev
                    .OpenPropertyStore(STGM_READ)
                    .ok()
                    .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName).ok())
                    .map(|p| p.to_string())
                    .unwrap_or_default();
                if !id.is_empty() && !name.is_empty() {
                    items.push((id, name));
                }
            }
            items
        };

        let renders = read_flow(eRender);
        let captures_raw = read_flow(eCapture);
        let capture_names: Vec<String> = captures_raw.into_iter().map(|(_, n)| n).collect();
        let classified = classify_endpoints(&renders, &capture_names);
        (classified, capture_names)
    }
}

#[cfg(not(windows))]
fn enumerate_audio_endpoints() -> (Vec<VirtualMicEndpoint>, Vec<String>) {
    let has_pactl = std::process::Command::new("pactl")
        .arg("info")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    let mut endpoints = Vec::new();
    if has_pactl {
        endpoints.push(VirtualMicEndpoint {
            id: "nomnom-native-linux".to_string(),
            name: "NomNom Phone Mic (PipeWire / PulseAudio)".to_string(),
            mic_name: Some("NomNom Phone Mic".to_string()),
            driver: "linux-native".to_string(),
            kind: "virtual_mic".to_string(),
            recommended: true,
        });
    }

    let mut captures = Vec::new();
    if has_pactl {
        if let Ok(out) = std::process::Command::new("pactl")
            .args(["list", "short", "sources"])
            .output()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some(name) = line.split('\t').nth(1) {
                    if !name.ends_with(".monitor") {
                        captures.push(name.to_string());
                    }
                }
            }
        }
    }
    (endpoints, captures)
}

// ======================================================================================
// scrcpy-server raw PCM TCP streaming helpers
// ======================================================================================

fn locate_scrcpy_server(scrcpy_bin: &Path) -> CmdResult<PathBuf> {
    if let Some(parent) = scrcpy_bin.parent() {
        let beside = parent.join("scrcpy-server");
        if beside.is_file() {
            return Ok(beside);
        }
        let beside_jar = parent.join("scrcpy-server.jar");
        if beside_jar.is_file() {
            return Ok(beside_jar);
        }
    }
    #[cfg(not(windows))]
    {
        for candidate in [
            "/usr/share/scrcpy/scrcpy-server",
            "/usr/local/share/scrcpy/scrcpy-server",
        ] {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    Err("scrcpy-server file wasn't found next to scrcpy. Reinstall Android tools in Mobile Manager.".into())
}

fn detect_scrcpy_version(scrcpy_bin: &Path) -> String {
    let out = hidden_cmd(scrcpy_bin)
        .arg("--version")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    if let Ok(o) = out {
        let first = String::from_utf8_lossy(&o.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .to_string();
        // Format: `scrcpy 5.0.1 <https://...>`
        if let Some(ver) = first.split_whitespace().nth(1) {
            if ver.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                return ver.to_string();
            }
        }
    }
    "5.0.1".to_string()
}

fn pick_ephemeral_port() -> CmdResult<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Couldn't allocate local audio port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Couldn't read local audio port: {e}"))?
        .port();
    Ok(port)
}

fn random_scid() -> String {
    let b = *uuid::Uuid::new_v4().as_bytes();
    let v = u32::from_be_bytes([b[0] & 0x7f, b[1], b[2], b[3]]) | 1;
    format!("{v:08x}")
}

struct ScrcpyRawSession {
    adb: PathBuf,
    serial: String,
    port: u16,
    child: Child,
    stream: TcpStream,
    first_chunk: Vec<u8>,
}

impl ScrcpyRawSession {
    fn connect(
        adb: &Path,
        scrcpy: &Path,
        serial: &str,
        audio_source: &str,
    ) -> CmdResult<Self> {
        let server_path = locate_scrcpy_server(scrcpy)?;
        let version = detect_scrcpy_version(scrcpy);
        let scid = random_scid();
        let port = pick_ephemeral_port()?;

        let push = hidden_cmd(adb)
            .args([
                "-s",
                serial,
                "push",
                &server_path.to_string_lossy(),
                "/data/local/tmp/scrcpy-server.jar",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("Couldn't push scrcpy-server to phone: {e}"))?;
        if !push.status.success() {
            let err = String::from_utf8_lossy(&push.stderr).trim().to_string();
            return Err(format!("Couldn't prepare phone audio server: {err}"));
        }

        let fwd = hidden_cmd(adb)
            .args([
                "-s",
                serial,
                "forward",
                &format!("tcp:{port}"),
                &format!("localabstract:scrcpy_{scid}"),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("Couldn't open ADB audio tunnel: {e}"))?;
        if !fwd.status.success() {
            let err = String::from_utf8_lossy(&fwd.stderr).trim().to_string();
            return Err(format!("Couldn't forward phone audio tunnel: {err}"));
        }

        let shell_cmd = format!(
            "CLASSPATH=/data/local/tmp/scrcpy-server.jar app_process / com.genymobile.scrcpy.Server \
             {version} scid={scid} log_level=warn video=false audio=true audio_source={audio_source} \
             audio_codec=raw control=false tunnel_forward=true raw_stream=true cleanup=true"
        );

        let mut child = hidden_cmd(adb)
            .args(["-s", serial, "shell", &shell_cmd])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                let _ = remove_adb_forward(adb, serial, port);
                format!("Couldn't start phone microphone server: {e}")
            })?;

        // Drain stdout/stderr asynchronously so ADB never blocks on a full 4KB pipe buffer
        // while keeping the latest diagnostic text if startup fails.
        let diag = Arc::new(Mutex::new(String::new()));
        if let Some(mut out) = child.stdout.take() {
            let d = diag.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 1024];
                while let Ok(n) = out.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut g) = d.lock() {
                        if g.len() < 2048 {
                            g.push_str(&String::from_utf8_lossy(&buf[..n]));
                        }
                    }
                }
            });
        }
        if let Some(mut err_r) = child.stderr.take() {
            let d = diag.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 1024];
                while let Ok(n) = err_r.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut g) = d.lock() {
                        if g.len() < 2048 {
                            g.push_str(&String::from_utf8_lossy(&buf[..n]));
                        }
                    }
                }
            });
        }

        // Wait until scrcpy-server binds its localabstract socket and yields the first PCM bytes.
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut buf = vec![0u8; 8192];
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                let _ = remove_adb_forward(adb, serial, port);
                std::thread::sleep(Duration::from_millis(60));
                let msg = diag.lock().map(|g| g.trim().to_string()).unwrap_or_default();
                let hint = if msg.is_empty() {
                    format!("Phone microphone server exited ({status}). Requires Android 11+.")
                } else {
                    format!("Phone microphone couldn't start (Android 11+ required): {msg}")
                };
                return Err(hint);
            }

            if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
                let _ = stream.set_nodelay(true);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(350)));
                match stream.read(&mut buf) {
                    Ok(n) if n > 0 => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                        return Ok(Self {
                            adb: adb.to_path_buf(),
                            serial: serial.to_string(),
                            port,
                            child,
                            stream,
                            first_chunk: buf[..n].to_vec(),
                        });
                    }
                    Ok(_) => {
                        // ADB forward accepted TCP before scrcpy-server bound the abstract socket -> retry.
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        // Connected & waiting for first audio frames from Android AudioRecord!
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                        return Ok(Self {
                            adb: adb.to_path_buf(),
                            serial: serial.to_string(),
                            port,
                            child,
                            stream,
                            first_chunk: Vec::new(),
                        });
                    }
                    Err(_) => {}
                }
            }
            std::thread::sleep(Duration::from_millis(120));
        }

        stop_child(child);
        let _ = remove_adb_forward(adb, serial, port);
        let msg = diag.lock().map(|g| g.trim().to_string()).unwrap_or_default();
        if msg.is_empty() {
            Err("Timed out waiting for phone microphone audio stream. Wake your phone screen and try again.".into())
        } else {
            Err(format!("Timed out starting phone microphone: {msg}"))
        }
    }
}

impl Drop for ScrcpyRawSession {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = remove_adb_forward(&self.adb, &self.serial, self.port);
    }
}

fn remove_adb_forward(adb: &Path, serial: &str, port: u16) -> std::io::Result<()> {
    let _ = hidden_cmd(adb)
        .args(["-s", serial, "forward", "--remove", &format!("tcp:{port}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    Ok(())
}

// ======================================================================================
// Platform Audio Renderers (Windows native WASAPI / Linux native PipeWire+PulseAudio)
// ======================================================================================

#[cfg(windows)]
mod platform_sink {
    use super::{BYTES_PER_FRAME, CHANNELS, SAMPLE_RATE};
    use windows::core::PCWSTR;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
        MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVE_FORMAT_PCM,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED,
    };

    struct WasapiOut {
        client: IAudioClient,
        render: IAudioRenderClient,
        buf_frames: u32,
    }

    impl WasapiOut {
        fn open_device(device: &IMMDevice) -> Result<Self, String> {
            // SAFETY: standard WASAPI shared-mode PCM render initialization with autoconvert.
            unsafe {
                let client: IAudioClient = device
                    .Activate(CLSCTX_ALL, None)
                    .map_err(|e| format!("Couldn't open Windows audio device: {e}"))?;
                let wfx = WAVEFORMATEX {
                    wFormatTag: WAVE_FORMAT_PCM as u16,
                    nChannels: CHANNELS,
                    nSamplesPerSec: SAMPLE_RATE,
                    nAvgBytesPerSec: SAMPLE_RATE * (BYTES_PER_FRAME as u32),
                    nBlockAlign: BYTES_PER_FRAME as u16,
                    wBitsPerSample: 16,
                    cbSize: 0,
                };
                let flags =
                    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
                // 80 ms shared buffer (100ns units) keeps latency low while absorbing Wi-Fi jitter.
                client
                    .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 800_000, 0, &wfx, None)
                    .map_err(|e| format!("Couldn't initialize WASAPI stream: {e}"))?;
                let buf_frames = client
                    .GetBufferSize()
                    .map_err(|e| format!("Couldn't query WASAPI buffer size: {e}"))?;
                let render: IAudioRenderClient = client
                    .GetService()
                    .map_err(|e| format!("Couldn't acquire WASAPI render client: {e}"))?;
                client
                    .Start()
                    .map_err(|e| format!("Couldn't start WASAPI playback: {e}"))?;
                Ok(Self {
                    client,
                    render,
                    buf_frames,
                })
            }
        }

        fn write_pcm(&mut self, pcm: &[u8]) -> Result<(), String> {
            let total_frames = pcm.len() / BYTES_PER_FRAME;
            if total_frames == 0 {
                return Ok(());
            }
            // SAFETY: valid slice bounds checked against GetCurrentPadding and buf_frames.
            unsafe {
                let mut offset_frames = 0usize;
                let max_queue_frames = (SAMPLE_RATE * 65 / 1000).min(self.buf_frames);
                while offset_frames < total_frames {
                    let padding = self
                        .client
                        .GetCurrentPadding()
                        .map_err(|e| format!("Audio device disconnected: {e}"))?;
                    // Drop excess backlog if Wi-Fi burst pushed latency above 65ms.
                    if padding >= max_queue_frames {
                        break;
                    }
                    let avail = self.buf_frames.saturating_sub(padding) as usize;
                    if avail == 0 {
                        std::thread::sleep(std::time::Duration::from_millis(4));
                        continue;
                    }
                    let to_write = (total_frames - offset_frames).min(avail);
                    let ptr = self
                        .render
                        .GetBuffer(to_write as u32)
                        .map_err(|e| format!("Audio buffer error: {e}"))?;
                    let src = &pcm[offset_frames * BYTES_PER_FRAME
                        ..(offset_frames + to_write) * BYTES_PER_FRAME];
                    std::ptr::copy_nonoverlapping(src.as_ptr(), ptr, src.len());
                    self.render
                        .ReleaseBuffer(to_write as u32, 0)
                        .map_err(|e| format!("Audio release error: {e}"))?;
                    offset_frames += to_write;
                }
            }
            Ok(())
        }
    }

    impl Drop for WasapiOut {
        fn drop(&mut self) {
            // SAFETY: clean stop of active WASAPI client.
            unsafe {
                let _ = self.client.Stop();
            }
        }
    }

    pub struct AudioSink {
        com_owned: bool,
        enumerator: Option<IMMDeviceEnumerator>,
        target_id: String,
        primary: Option<WasapiOut>,
        monitor: Option<WasapiOut>,
    }

    impl AudioSink {
        pub fn open(device_id: &str) -> Result<Self, String> {
            // SAFETY: initializes COM on the audio worker thread and opens target IMMDevice.
            unsafe {
                let com_owned = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                        .map_err(|e| format!("Couldn't access Windows Audio service: {e}"))?;
                let wide: Vec<u16> = device_id.encode_utf16().chain(Some(0)).collect();
                let device = enumerator
                    .GetDevice(PCWSTR(wide.as_ptr()))
                    .map_err(|e| {
                        format!(
                            "Selected virtual audio device is no longer available ({e}). Refresh devices and try again."
                        )
                    })?;
                let primary = WasapiOut::open_device(&device)?;
                Ok(Self {
                    com_owned,
                    enumerator: Some(enumerator),
                    target_id: device_id.to_string(),
                    primary: Some(primary),
                    monitor: None,
                })
            }
        }

        pub fn write(&mut self, pcm: &[u8], monitor_enabled: bool) -> Result<(), String> {
            if let Some(ref mut primary) = self.primary {
                primary.write_pcm(pcm)?;
            }

            if monitor_enabled {
                if self.monitor.is_none() {
                    if let Some(ref enumerator) = self.enumerator {
                        // SAFETY: opens default render device only if distinct from the virtual mic cable.
                        unsafe {
                            if let Ok(def_dev) =
                                enumerator.GetDefaultAudioEndpoint(eRender, eConsole)
                            {
                                let def_id = def_dev
                                    .GetId()
                                    .ok()
                                    .map(|pw| {
                                        let s = pw.to_string().unwrap_or_default();
                                        CoTaskMemFree(Some(pw.0 as *const _));
                                        s
                                    })
                                    .unwrap_or_default();
                                if !def_id.is_empty() && def_id != self.target_id {
                                    self.monitor = WasapiOut::open_device(&def_dev).ok();
                                }
                            }
                        }
                    }
                }
                if let Some(ref mut mon) = self.monitor {
                    if mon.write_pcm(pcm).is_err() {
                        self.monitor = None;
                    }
                }
            } else if self.monitor.is_some() {
                self.monitor = None;
            }
            Ok(())
        }
    }

    impl Drop for AudioSink {
        fn drop(&mut self) {
            // Release all COM audio interfaces BEFORE CoUninitialize().
            self.monitor = None;
            self.primary = None;
            self.enumerator = None;
            if self.com_owned {
                // SAFETY: matches a successful CoInitializeEx on this audio worker thread.
                unsafe { CoUninitialize() };
            }
        }
    }
}

#[cfg(not(windows))]
mod platform_sink {
    use std::io::Write;
    use std::process::{Child, Command, Stdio};

    pub struct AudioSink {
        sink_mod_id: Option<String>,
        source_mod_id: Option<String>,
        pacat: Child,
        monitor: Option<Child>,
    }

    impl AudioSink {
        pub fn open(_device_id: &str) -> Result<Self, String> {
            let sink_name = "nomnom_phone_mic";
            let source_name = "nomnom_phone_mic_src";

            let sink_out = Command::new("pactl")
                .args([
                    "load-module",
                    "module-null-sink",
                    &format!("sink_name={sink_name}"),
                    "sink_properties=device.description=NomNom_Phone_Mic_Sink",
                ])
                .output()
                .map_err(|e| format!("pactl (PipeWire / PulseAudio) not found: {e}"))?;
            if !sink_out.status.success() {
                return Err(format!(
                    "Couldn't create Linux virtual mic sink: {}",
                    String::from_utf8_lossy(&sink_out.stderr).trim()
                ));
            }
            let sink_mod_id = String::from_utf8_lossy(&sink_out.stdout).trim().to_string();

            let src_out = Command::new("pactl")
                .args([
                    "load-module",
                    "module-remap-source",
                    &format!("master={sink_name}.monitor"),
                    &format!("source_name={source_name}"),
                    "source_properties=device.description=NomNom_Phone_Mic",
                ])
                .output()
                .ok();
            let source_mod_id = src_out
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty());

            let pacat = Command::new("pacat")
                .args([
                    "--playback",
                    &format!("--device={sink_name}"),
                    "--format=s16le",
                    "--rate=48000",
                    "--channels=2",
                    "--latency-msec=25",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| {
                    let _ = Command::new("pactl")
                        .args(["unload-module", &sink_mod_id])
                        .status();
                    if let Some(ref sm) = source_mod_id {
                        let _ = Command::new("pactl").args(["unload-module", sm]).status();
                    }
                    format!("Couldn't start pacat audio bridge: {e}")
                })?;

            Ok(Self {
                sink_mod_id: Some(sink_mod_id),
                source_mod_id,
                pacat,
                monitor: None,
            })
        }

        pub fn write(&mut self, pcm: &[u8], monitor_enabled: bool) -> Result<(), String> {
            if let Some(ref mut stdin) = self.pacat.stdin {
                stdin
                    .write_all(pcm)
                    .map_err(|e| format!("Virtual mic stream closed: {e}"))?;
            }
            if monitor_enabled {
                if self.monitor.is_none() {
                    self.monitor = Command::new("pacat")
                        .args([
                            "--playback",
                            "--format=s16le",
                            "--rate=48000",
                            "--channels=2",
                            "--latency-msec=30",
                        ])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .ok();
                }
                if let Some(ref mut mon) = self.monitor {
                    if let Some(ref mut stdin) = mon.stdin {
                        if stdin.write_all(pcm).is_err() {
                            let _ = mon.kill();
                            let _ = mon.wait();
                            self.monitor = None;
                        }
                    }
                }
            } else if let Some(mut mon) = self.monitor.take() {
                let _ = mon.kill();
                let _ = mon.wait();
            }
            Ok(())
        }
    }

    impl Drop for AudioSink {
        fn drop(&mut self) {
            let _ = self.pacat.kill();
            let _ = self.pacat.wait();
            if let Some(mut mon) = self.monitor.take() {
                let _ = mon.kill();
                let _ = mon.wait();
            }
            if let Some(ref sm) = self.source_mod_id {
                let _ = Command::new("pactl").args(["unload-module", sm]).status();
            }
            if let Some(ref sm) = self.sink_mod_id {
                let _ = Command::new("pactl").args(["unload-module", sm]).status();
            }
        }
    }
}

// ======================================================================================
// Bridge lifecycle (called by Tauri commands AND Mobile Manager Webcam Studio / Home)
// ======================================================================================

fn resolve_target_endpoint(
    endpoints: &[VirtualMicEndpoint],
    requested_id: Option<&str>,
    preferred_id: Option<&str>,
    allow_speaker_fallback: bool,
) -> CmdResult<VirtualMicEndpoint> {
    if let Some(id) = requested_id.filter(|s| !s.is_empty()) {
        if let Some(ep) = endpoints.iter().find(|e| e.id == id) {
            return Ok(ep.clone());
        }
    }
    if let Some(id) = preferred_id.filter(|s| !s.is_empty()) {
        if let Some(ep) = endpoints
            .iter()
            .find(|e| e.id == id && (e.kind != "speaker" || allow_speaker_fallback))
        {
            return Ok(ep.clone());
        }
    }
    if let Some(ep) = endpoints.iter().find(|e| e.kind == "virtual_mic") {
        return Ok(ep.clone());
    }
    if let Some(ep) = endpoints.iter().find(|e| e.kind == "virtual_other") {
        return Ok(ep.clone());
    }
    if allow_speaker_fallback {
        if let Some(ep) = endpoints.first() {
            return Ok(ep.clone());
        }
    }
    #[cfg(windows)]
    {
        Err("No virtual microphone driver detected (such as VB-Cable). Open Mobile Manager → Mic and click \"Install VB-Cable\" so Discord, OBS, Zoom and games can use your phone as a microphone.".into())
    }
    #[cfg(not(windows))]
    {
        Err("PipeWire / PulseAudio (`pactl`) was not found on this system.".into())
    }
}

pub async fn start_bridge(
    app: &AppHandle,
    state: &AppState,
    serial: String,
    opts: MicStartOptions,
    started_by_webcam: bool,
) -> CmdResult<VirtualMicStatus> {
    let adb = locate_adb(state)?;
    let scrcpy = locate_scrcpy(state)?;

    // Apply live DSP preferences before spawning so first audio frame respects them immediately.
    if let Some(m) = opts.muted {
        state.mobile.mic_bridge.controls.muted.store(m, Ordering::Relaxed);
    }
    if let Some(g) = opts.gain_pct {
        state
            .mobile
            .mic_bridge
            .controls
            .gain_pct
            .store(g.clamp(0, 250), Ordering::Relaxed);
    }
    if let Some(db) = opts.noise_gate_db {
        state
            .mobile
            .mic_bridge
            .controls
            .noise_gate_db
            .store(db.clamp(-90, -20), Ordering::Relaxed);
    }
    if let Some(mon) = opts.monitor_enabled {
        state
            .mobile
            .mic_bridge
            .controls
            .monitor_enabled
            .store(mon, Ordering::Relaxed);
    }

    let preferred_id = state
        .mobile
        .mic_bridge
        .preferred_device_id
        .lock()
        .ok()
        .and_then(|g| g.clone());
    let preferred_src = state
        .mobile
        .mic_bridge
        .preferred_source
        .lock()
        .ok()
        .map(|g| g.clone())
        .unwrap_or_else(|| "mic-voice-communication".to_string());

    let source = sanitize_source(opts.source.as_deref().or(Some(preferred_src.as_str()))).to_string();
    let req_id = opts.device_id.clone();
    let allow_speaker = opts.allow_speaker_fallback.unwrap_or(false);

    // Stop any previous active mic bridge cleanly first.
    state.mobile.mic_bridge.stop();
    if let Ok(mut g) = state.mobile.mic_bridge.last_error.lock() {
        *g = None;
    }

    // Enumerate endpoints and connect scrcpy-server + target audio sink on a blocking worker.
    let s_clone = serial.clone();
    let src_clone = source.clone();
    let (target, session) = tokio::task::spawn_blocking(move || -> CmdResult<(VirtualMicEndpoint, ScrcpyRawSession)> {
        let (endpoints, _) = enumerate_audio_endpoints();
        let target = resolve_target_endpoint(
            &endpoints,
            req_id.as_deref(),
            preferred_id.as_deref(),
            allow_speaker,
        )?;
        let session = ScrcpyRawSession::connect(&adb, &scrcpy, &s_clone, &src_clone)?;
        Ok((target, session))
    })
    .await
    .map_err(|e| e.to_string())??;

    // Remember the chosen target & source.
    if let Ok(mut g) = state.mobile.mic_bridge.preferred_device_id.lock() {
        *g = Some(target.id.clone());
    }
    if let Ok(mut g) = state.mobile.mic_bridge.preferred_source.lock() {
        *g = source.clone();
    }

    // Open platform audio sink on the dedicated high-priority audio worker thread (COM MTA must stay on same thread).
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    let stop = Arc::new(AtomicBool::new(false));
    let alive = Arc::new(AtomicBool::new(true));
    let controls = state.mobile.mic_bridge.controls.clone();
    let target_id_for_thread = target.id.clone();
    let stop_for_thread = stop.clone();
    let alive_for_thread = alive.clone();
    let app_for_thread = app.clone();
    let last_err_for_thread = state.mobile.mic_bridge.last_error.clone();

    let worker = std::thread::Builder::new()
        .name("nomnom-virtual-mic".into())
        .spawn(move || {
            let mut session = session;
            let mut sink = match platform_sink::AudioSink::open(&target_id_for_thread) {
                Ok(s) => {
                    let _ = ready_tx.send(Ok(()));
                    s
                }
                Err(e) => {
                    alive_for_thread.store(false, Ordering::SeqCst);
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };

            let mut dsp = DspState::default();
            let mut remainder: Vec<u8> = Vec::with_capacity(4);
            let mut scratch: Vec<u8> = Vec::with_capacity(8192 + 4);
            let mut read_buf = [0u8; 4096];
            let mut last_emit = Instant::now();

            let handle_bytes = |chunk: &[u8],
                                    sink: &mut platform_sink::AudioSink,
                                    dsp: &mut DspState,
                                    remainder: &mut Vec<u8>,
                                    scratch: &mut Vec<u8>,
                                    last_emit: &mut Instant|
             -> Result<(), String> {
                scratch.clear();
                scratch.extend_from_slice(remainder);
                scratch.extend_from_slice(chunk);
                remainder.clear();

                let usable = (scratch.len() / BYTES_PER_FRAME) * BYTES_PER_FRAME;
                if usable < scratch.len() {
                    remainder.extend_from_slice(&scratch[usable..]);
                }
                if usable == 0 {
                    return Ok(());
                }

                let muted = controls.muted.load(Ordering::Relaxed);
                let gain = controls.gain_pct.load(Ordering::Relaxed);
                let gate_db = controls.noise_gate_db.load(Ordering::Relaxed);
                let monitor = controls.monitor_enabled.load(Ordering::Relaxed);

                let metrics =
                    process_pcm_chunk(&mut scratch[..usable], muted, gain, gate_db, dsp);
                sink.write(&scratch[..usable], monitor)?;

                if last_emit.elapsed() >= Duration::from_millis(65) {
                    *last_emit = Instant::now();
                    let _ = app_for_thread.emit(
                        "mobile://mic-level",
                        MicLevelEvent {
                            active: true,
                            rms_db: metrics.rms_db,
                            peak: metrics.peak,
                            gated: metrics.gated,
                            clipping: metrics.clipping,
                        },
                    );
                }
                Ok(())
            };

            // Process initial bytes already read during handshake.
            let initial = std::mem::take(&mut session.first_chunk);
            if !initial.is_empty() {
                if let Err(e) = handle_bytes(
                    &initial,
                    &mut sink,
                    &mut dsp,
                    &mut remainder,
                    &mut scratch,
                    &mut last_emit,
                ) {
                    if let Ok(mut g) = last_err_for_thread.lock() {
                        *g = Some(e);
                    }
                    alive_for_thread.store(false, Ordering::SeqCst);
                    let _ = app_for_thread.emit(
                        "mobile://mic-level",
                        MicLevelEvent {
                            active: false,
                            rms_db: -96.0,
                            peak: 0.0,
                            gated: false,
                            clipping: false,
                        },
                    );
                    return;
                }
            }

            while !stop_for_thread.load(Ordering::Relaxed) {
                match session.stream.read(&mut read_buf) {
                    Ok(0) => {
                        if let Ok(mut g) = last_err_for_thread.lock() {
                            *g = Some("Phone microphone stream ended.".into());
                        }
                        break;
                    }
                    Ok(n) => {
                        if let Err(e) = handle_bytes(
                            &read_buf[..n],
                            &mut sink,
                            &mut dsp,
                            &mut remainder,
                            &mut scratch,
                            &mut last_emit,
                        ) {
                            if let Ok(mut g) = last_err_for_thread.lock() {
                                *g = Some(e);
                            }
                            break;
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        if matches!(session.child.try_wait(), Ok(Some(_))) {
                            break;
                        }
                    }
                    Err(e) => {
                        if !stop_for_thread.load(Ordering::Relaxed) {
                            if let Ok(mut g) = last_err_for_thread.lock() {
                                *g = Some(format!("Phone microphone connection lost: {e}"));
                            }
                        }
                        break;
                    }
                }
            }

            alive_for_thread.store(false, Ordering::SeqCst);
            let _ = app_for_thread.emit(
                "mobile://mic-level",
                MicLevelEvent {
                    active: false,
                    rms_db: -96.0,
                    peak: 0.0,
                    gated: false,
                    clipping: false,
                },
            );
        })
        .map_err(|e| format!("Couldn't spawn audio bridge thread: {e}"))?;

    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            stop.store(true, Ordering::SeqCst);
            let _ = worker.join();
            return Err(e);
        }
        Err(_) => {
            stop.store(true, Ordering::SeqCst);
            let _ = worker.join();
            return Err("Timed out initializing virtual microphone audio output.".into());
        }
    }

    let detail = match target.mic_name.as_deref() {
        Some(mic) => format!("Routing phone mic → {} (use \"{mic}\" in apps)", target.name),
        None => format!("Routing phone mic → {}", target.name),
    };
    *state.mobile.mic_bridge.running.lock().unwrap() = Some(RunningBridge {
        serial: serial.clone(),
        device_id: target.id.clone(),
        device_name: target.name.clone(),
        mic_name: target.mic_name.clone(),
        source,
        stop,
        alive,
        started_by_webcam,
        worker: Some(worker),
    });

    record_timeline(
        state,
        app,
        &serial,
        &serial,
        "audio",
        "Virtual microphone active",
        &detail,
    );

    build_status(state).await
}

pub async fn build_status(state: &AppState) -> CmdResult<VirtualMicStatus> {
    let (endpoints, capture_mics) = tokio::task::spawn_blocking(enumerate_audio_endpoints)
        .await
        .map_err(|e| e.to_string())?;

    let has_virtual_driver = endpoints.iter().any(|e| e.kind == "virtual_mic");
    let controls = &state.mobile.mic_bridge.controls;
    let driver_installing = state
        .mobile
        .mic_bridge
        .driver_installing
        .load(Ordering::Relaxed);
    let last_error = state
        .mobile
        .mic_bridge
        .last_error
        .lock()
        .ok()
        .and_then(|g| g.clone());

    let (active, serial, device_id, device_name, mic_name, source) = {
        let mut guard = state.mobile.mic_bridge.running.lock().unwrap();
        if let Some(ref b) = *guard {
            if b.alive.load(Ordering::Relaxed) {
                (
                    true,
                    Some(b.serial.clone()),
                    Some(b.device_id.clone()),
                    Some(b.device_name.clone()),
                    b.mic_name.clone(),
                    b.source.clone(),
                )
            } else {
                // Reap finished bridge cleanly so status never shows stale active state.
                if let Some(mut finished) = guard.take() {
                    if let Some(h) = finished.worker.take() {
                        let _ = h.join();
                    }
                }
                (
                    false,
                    None,
                    None,
                    None,
                    None,
                    state
                        .mobile
                        .mic_bridge
                        .preferred_source
                        .lock()
                        .ok()
                        .map(|g| g.clone())
                        .unwrap_or_else(|| "mic-voice-communication".into()),
                )
            }
        } else {
            let pref_id = state
                .mobile
                .mic_bridge
                .preferred_device_id
                .lock()
                .ok()
                .and_then(|g| g.clone());
            let picked = pref_id
                .as_deref()
                .and_then(|id| endpoints.iter().find(|e| e.id == id))
                .or_else(|| endpoints.iter().find(|e| e.kind == "virtual_mic"))
                .or_else(|| endpoints.iter().find(|e| e.kind == "virtual_other"));
            (
                false,
                None,
                picked.map(|e| e.id.clone()),
                picked.map(|e| e.name.clone()),
                picked.and_then(|e| e.mic_name.clone()),
                state
                    .mobile
                    .mic_bridge
                    .preferred_source
                    .lock()
                    .ok()
                    .map(|g| g.clone())
                    .unwrap_or_else(|| "mic-voice-communication".into()),
            )
        }
    };

    Ok(VirtualMicStatus {
        platform: if cfg!(windows) { "windows" } else { "linux" }.into(),
        active,
        serial,
        device_id,
        device_name,
        mic_name,
        source,
        muted: controls.muted.load(Ordering::Relaxed),
        gain_pct: controls.gain_pct.load(Ordering::Relaxed),
        noise_gate_db: controls.noise_gate_db.load(Ordering::Relaxed),
        monitor_enabled: controls.monitor_enabled.load(Ordering::Relaxed),
        has_virtual_driver,
        driver_installing,
        endpoints,
        capture_mics,
        last_error,
    })
}

// ======================================================================================
// Tauri Commands
// ======================================================================================

#[tauri::command]
pub async fn mob_mic_status(state: State<'_, AppState>) -> CmdResult<VirtualMicStatus> {
    build_status(&state).await
}

#[tauri::command]
pub async fn mob_mic_start(
    app: AppHandle,
    state: State<'_, AppState>,
    serial: String,
    options: Option<MicStartOptions>,
) -> CmdResult<VirtualMicStatus> {
    start_bridge(&app, &state, serial, options.unwrap_or_default(), false).await
}

#[tauri::command]
pub async fn mob_mic_stop(
    app: AppHandle,
    state: State<'_, AppState>,
) -> CmdResult<VirtualMicStatus> {
    state.mobile.mic_bridge.stop();
    let _ = app.emit(
        "mobile://mic-level",
        MicLevelEvent {
            active: false,
            rms_db: -96.0,
            peak: 0.0,
            gated: false,
            clipping: false,
        },
    );
    build_status(&state).await
}

#[tauri::command]
pub async fn mob_mic_tune(
    state: State<'_, AppState>,
    patch: MicLivePatch,
) -> CmdResult<VirtualMicStatus> {
    let controls = &state.mobile.mic_bridge.controls;
    if let Some(m) = patch.muted {
        controls.muted.store(m, Ordering::Relaxed);
    }
    if let Some(g) = patch.gain_pct {
        controls.gain_pct.store(g.clamp(0, 250), Ordering::Relaxed);
    }
    if let Some(db) = patch.noise_gate_db {
        controls
            .noise_gate_db
            .store(db.clamp(-90, -20), Ordering::Relaxed);
    }
    if let Some(mon) = patch.monitor_enabled {
        controls.monitor_enabled.store(mon, Ordering::Relaxed);
    }
    build_status(&state).await
}

#[tauri::command]
pub async fn mob_mic_open_sound() -> CmdResult<()> {
    #[cfg(windows)]
    {
        std::process::Command::new("control")
            .args(["mmsys.cpl,,1"])
            .spawn()
            .map_err(|e| format!("Couldn't open Windows Sound settings: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        for cmd in ["pavucontrol", "gnome-control-center"] {
            if std::process::Command::new(cmd).spawn().is_ok() {
                return Ok(());
            }
        }
        Err("Open your desktop Sound settings to inspect \"NomNom Phone Mic\".".into())
    }
}

/// Extracts the latest official `VBCABLE_Driver_Pack*.zip` download URL from vb-audio.com HTML.
fn parse_vbcable_zip_url(html: &str) -> Option<String> {
    let mut best: Option<(u32, String)> = None;
    let mut rest = html;
    while let Some(idx) = rest.find("https://download.vb-audio.com/") {
        let slice = &rest[idx..];
        let end = slice
            .find(['"', '\'', ' ', '<', '>', '\n', '\r'])
            .unwrap_or(slice.len());
        let url = &slice[..end];
        if url.contains("VBCABLE_Driver_Pack") && url.ends_with(".zip") {
            let num: u32 = url
                .rsplit("Pack")
                .next()
                .and_then(|s| s.strip_suffix(".zip"))
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            if best.as_ref().is_none_or(|(b, _)| num > *b) {
                best = Some((num, url.to_string()));
            }
        }
        rest = &slice[end..];
    }
    best.map(|(_, u)| u)
}

#[tauri::command]
pub async fn mob_mic_install_driver(
    app: AppHandle,
    state: State<'_, AppState>,
) -> CmdResult<String> {
    #[cfg(not(windows))]
    {
        let _ = (app, state);
        return Ok(
            "Linux already creates a native \"NomNom Phone Mic\" via PipeWire / PulseAudio — no extra driver needed."
                .into(),
        );
    }

    #[cfg(windows)]
    {
        if state
            .mobile
            .mic_bridge
            .driver_installing
            .swap(true, Ordering::SeqCst)
        {
            return Err("VB-Cable driver installation is already running.".into());
        }

        let work_dir = state.paths.tools_dir().join("vbcable");
        let result: CmdResult<String> = async {
            let _ = app.emit(
                "mobile://mic-driver-progress",
                DriverInstallProgress {
                    stage: "Checking official VB-Audio Virtual Cable package…".into(),
                    done: 0,
                    total: None,
                },
            );

            let client = reqwest::Client::builder()
                .user_agent("NomNom/0.7 (+https://github.com/Liveira/NomNom)")
                .timeout(Duration::from_secs(45))
                .build()
                .map_err(|e| format!("HTTP client error: {e}"))?;

            let zip_url = match client.get("https://vb-audio.com/Cable/").send().await {
                Ok(resp) if resp.status().is_success() => resp
                    .text()
                    .await
                    .ok()
                    .and_then(|html| parse_vbcable_zip_url(&html))
                    .unwrap_or_else(|| {
                        "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip"
                            .to_string()
                    }),
                _ => "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip"
                    .to_string(),
            };

            let _ = app.emit(
                "mobile://mic-driver-progress",
                DriverInstallProgress {
                    stage: "Downloading VB-Audio Virtual Cable…".into(),
                    done: 0,
                    total: None,
                },
            );

            let mut resp = client
                .get(&zip_url)
                .send()
                .await
                .map_err(|e| format!("Couldn't download VB-Cable from vb-audio.com: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "VB-Audio download returned HTTP {}. You can also download it manually at https://vb-audio.com/Cable/.",
                    resp.status()
                ));
            }
            let total = resp.content_length();
            let mut bytes = Vec::with_capacity(total.unwrap_or(2_000_000) as usize);
            let mut last_emit = Instant::now();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| format!("Download interrupted: {e}"))?
            {
                bytes.extend_from_slice(&chunk);
                if last_emit.elapsed() >= Duration::from_millis(80) {
                    last_emit = Instant::now();
                    let _ = app.emit(
                        "mobile://mic-driver-progress",
                        DriverInstallProgress {
                            stage: "Downloading VB-Audio Virtual Cable…".into(),
                            done: bytes.len() as u64,
                            total,
                        },
                    );
                }
            }

            let _ = app.emit(
                "mobile://mic-driver-progress",
                DriverInstallProgress {
                    stage: "Extracting driver installer…".into(),
                    done: bytes.len() as u64,
                    total: Some(bytes.len() as u64),
                },
            );

            let extract_dir = work_dir.clone();
            let setup_exe = tokio::task::spawn_blocking(move || -> CmdResult<PathBuf> {
                std::fs::create_dir_all(&extract_dir)
                    .map_err(|e| format!("Couldn't create driver folder: {e}"))?;
                let cursor = std::io::Cursor::new(bytes);
                let mut archive = zip::ZipArchive::new(cursor)
                    .map_err(|e| format!("Downloaded VB-Cable archive is invalid: {e}"))?;
                for i in 0..archive.len() {
                    let mut file = archive
                        .by_index(i)
                        .map_err(|e| format!("Couldn't read archive entry: {e}"))?;
                    let Some(rel) = file.enclosed_name() else {
                        continue;
                    };
                    let dest = extract_dir.join(&rel);
                    if file.is_dir() {
                        let _ = std::fs::create_dir_all(&dest);
                    } else {
                        if let Some(p) = dest.parent() {
                            let _ = std::fs::create_dir_all(p);
                        }
                        let mut out = std::fs::File::create(&dest)
                            .map_err(|e| format!("Couldn't write driver file: {e}"))?;
                        std::io::copy(&mut file, &mut out)
                            .map_err(|e| format!("Couldn't unpack driver file: {e}"))?;
                    }
                }

                let preferred = if cfg!(target_arch = "aarch64") {
                    ["VBCABLE_Setup_arm64.exe", "VBCABLE_Setup_x64.exe", "VBCABLE_Setup.exe"]
                } else {
                    ["VBCABLE_Setup_x64.exe", "VBCABLE_Setup.exe", "VBCABLE_Setup_arm64.exe"]
                };
                for name in preferred {
                    let p = extract_dir.join(name);
                    if p.is_file() {
                        return Ok(p);
                    }
                }
                Err("Couldn't find VBCABLE_Setup_x64.exe inside the downloaded package.".into())
            })
            .await
            .map_err(|e| e.to_string())??;

            let _ = app.emit(
                "mobile://mic-driver-progress",
                DriverInstallProgress {
                    stage: "Approve the Windows administrator prompt to install VB-Cable…".into(),
                    done: 1,
                    total: Some(1),
                },
            );

            // Launch VBCABLE_Setup_x64.exe with UAC elevation ("runas") so Windows installs the signed WDM driver.
            let dir_for_exec = work_dir.clone();
            tokio::task::spawn_blocking(move || -> CmdResult<()> {
                use windows::core::PCWSTR;
                use windows::Win32::UI::Shell::ShellExecuteW;
                use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

                let verb: Vec<u16> = "runas\0".encode_utf16().collect();
                let file: Vec<u16> = setup_exe
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(Some(0))
                    .collect();
                let dir: Vec<u16> = dir_for_exec
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(Some(0))
                    .collect();

                // SAFETY: all pointers are valid null-terminated UTF-16 strings for the duration of the call.
                let hinst = unsafe {
                    ShellExecuteW(
                        None,
                        PCWSTR(verb.as_ptr()),
                        PCWSTR(file.as_ptr()),
                        PCWSTR::null(),
                        PCWSTR(dir.as_ptr()),
                        SW_SHOWNORMAL,
                    )
                };
                if (hinst.0 as isize) <= 32 {
                    return Err(
                        "Installer wasn't started (UAC prompt cancelled or blocked). Try again or install from https://vb-audio.com/Cable/."
                            .into(),
                    );
                }
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())??;

            Ok("VB-Cable installer opened! Click \"Install Driver\" in the setup window, then click Refresh devices here (restart Windows if CABLE Input doesn't appear immediately).".into())
        }
        .await;

        state
            .mobile
            .mic_bridge
            .driver_installing
            .store(false, Ordering::SeqCst);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_virtual_mic_drivers_before_speakers() {
        let renders = vec![
            ("id-spk".into(), "Headphones (Fuxi-H7SE)".into()),
            (
                "id-steam".into(),
                "Speakers (Steam Streaming Speakers)".into(),
            ),
            (
                "id-vb".into(),
                "CABLE Input (VB-Audio Virtual Cable)".into(),
            ),
            (
                "id-vm".into(),
                "VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)".into(),
            ),
        ];
        let captures = vec![
            "Microphone (Fuxi-H7SE)".into(),
            "CABLE Output (VB-Audio Virtual Cable)".into(),
            "VoiceMeeter Output (VB-Audio VoiceMeeter VAIO)".into(),
        ];

        let list = classify_endpoints(&renders, &captures);
        assert_eq!(list[0].driver, "vb-cable");
        assert_eq!(list[0].kind, "virtual_mic");
        assert!(list[0].recommended);
        assert_eq!(
            list[0].mic_name.as_deref(),
            Some("CABLE Output (VB-Audio Virtual Cable)")
        );

        assert_eq!(list[1].driver, "voicemeeter");
        assert_eq!(list[1].kind, "virtual_mic");
        assert!(list[1].recommended);

        // Steam without active Steam Streaming Microphone is flagged as virtual_other, not virtual_mic.
        let steam = list.iter().find(|e| e.id == "id-steam").unwrap();
        assert_eq!(steam.kind, "virtual_other");
        assert!(!steam.recommended);

        // Regular headphones come last as speaker.
        assert_eq!(list.last().unwrap().kind, "speaker");
    }

    #[test]
    fn dsp_mutes_boosts_and_gates_cleanly() {
        let mut dsp = DspState::default();
        // Low-level hiss (~-54 dB): 64 out of 32768
        let mut quiet = Vec::new();
        for _ in 0..2400 {
            quiet.extend_from_slice(&64i16.to_le_bytes());
            quiet.extend_from_slice(&(-64i16).to_le_bytes());
        }
        let m_gate = process_pcm_chunk(&mut quiet, false, 100, -35, &mut dsp);
        assert!(m_gate.gated);

        // Loud speech (~-6 dB): 16000 boosted 200% should soft-clip safely without wrapping.
        let mut loud = Vec::new();
        for _ in 0..480 {
            loud.extend_from_slice(&16000i16.to_le_bytes());
            loud.extend_from_slice(&(-16000i16).to_le_bytes());
        }
        let m_loud = process_pcm_chunk(&mut loud, false, 200, -35, &mut dsp);
        assert!(!m_loud.gated);
        assert!(m_loud.clipping);
        assert!(m_loud.rms_db > -12.0);

        // Muted zeros every byte.
        let m_mute = process_pcm_chunk(&mut loud, true, 150, -90, &mut dsp);
        assert_eq!(m_mute.peak, 0.0);
        assert!(loud.iter().all(|&b| b == 0));
    }

    #[test]
    fn parses_latest_vbcable_zip_from_html() {
        let html = r#"
            <a href="https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack43.zip">old</a>
            <a href="https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip">new</a>
        "#;
        assert_eq!(
            parse_vbcable_zip_url(html).as_deref(),
            Some("https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip")
        );
    }
}
