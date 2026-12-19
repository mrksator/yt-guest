//! mpv sidecar control through its JSON IPC (named pipe on Windows).
//!
//! mpv is spawned with `--wid`, i.e. its video surface is embedded into our
//! window; all input is handled by egui, mpv only renders and plays.
//!
//! Note on Windows: the pipe handle is opened with FILE_FLAG_OVERLAPPED and
//! driven with overlapped ReadFile/WriteFile. A synchronous handle serialises
//! I/O, so a pending read would block our next write exactly while mpv is
//! paused and quiet.

use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_IO_PENDING, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{
    CreateEventW, ResetEvent, WaitForSingleObject, INFINITE,
};

#[derive(Clone, Debug)]
pub struct Playback {
    pub time: f64,
    pub duration: f64,
    pub paused: bool,
    pub title: String,
    pub volume: f64,
    pub idle: bool,
    pub eof: bool,
    pub loaded: bool,
    // --- live stream statistics (polled once per second, see `poll_stats`) ---
    pub video_kbps: f64,
    pub audio_kbps: f64,
    /// mpv `cache-speed`: bytes/s flowing from the network into the cache.
    pub net_bps: f64,
    /// mpv `cache-buffering-state`: 0..100 %.
    pub cache_pct: f64,
    pub cache_dur: f64,
    pub buffering: bool,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub vcodec: String,
    pub acodec: String,
    pub hwdec: String,
    /// mpv `frame-drop-count` and `decoder-frame-drop-count`
    pub drop_frame: u64,
    pub drop_dec: u64,
}

impl Default for Playback {
    fn default() -> Self {
        Self {
            time: 0.0,
            duration: 0.0,
            paused: true,
            title: String::new(),
            volume: 100.0,
            idle: true,
            eof: false,
            loaded: false,
            video_kbps: 0.0,
            audio_kbps: 0.0,
            net_bps: 0.0,
            cache_pct: 0.0,
            cache_dur: 0.0,
            buffering: false,
            width: 0,
            height: 0,
            fps: 0.0,
            vcodec: String::new(),
            acodec: String::new(),
            hwdec: String::new(),
            drop_frame: 0,
            drop_dec: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Ev {
    FileLoaded,
    EndFile,
    LoadFailed(String),
}

pub struct Mpv {
    child: Child,
    tx: Sender<String>,
    pub playback: Arc<Mutex<Playback>>,
    pub events: Receiver<Ev>,
}

fn file_handle(file: &std::fs::File) -> isize {
    file.as_raw_handle() as isize
}

#[inline]
fn h(raw: isize) -> HANDLE {
    raw as HANDLE
}

impl Mpv {
    pub fn spawn(
        mpv: &Path,
        hwnd: isize,
        ytdlp: Option<&Path>,
        qjs: Option<&Path>,
        proxy: Option<&str>,
    ) -> std::io::Result<Self> {
        let pipe = format!(
            r"\\.\pipe\ytguest-{}-{:x}",
            std::process::id(),
            hwnd as usize
        );

        let mut cmd = Command::new(mpv);
        cmd.args([
            "--no-config",
            "--idle=yes",
            "--force-window=yes",
            "--keep-open=yes",
            "--no-osc",
            "--no-osd-bar",
            "--osd-level=0",
            "--osd-align-x=center",
            "--osd-align-y=bottom",
            "--osd-margin-y=48",
            "--osd-font-size=20",
            "--no-input-default-bindings",
            "--no-input-cursor",
            "--no-border",
            "--really-quiet",
            "--hwdec=auto-safe",
            "--cache=yes",
            "--volume=100",
            "--mute=no",
            "--save-position-on-quit=no",
        ]);
        cmd.arg(format!("--wid={hwnd}"));
        cmd.arg(format!(r"--input-ipc-server={pipe}"));
        if let Some(y) = ytdlp {
            cmd.arg(format!(
                "--script-opts=ytdl_hook-ytdl_path={}",
                y.display()
            ));
        }
        // ytdl_hook options: fallback player clients (the same profile as our
        // probe/download calls) and the QuickJS runtime for JS challenges.
        // Values with commas are wrapped in [...] (mpv key/value list syntax).
        let mut raw: Vec<String> = Vec::new();
        if let Some(p) = proxy {
            raw.push(format!("proxy={p}"));
        }
        raw.push(format!(
            "extractor-args=[{}]",
            crate::ytdlp::YTDL_EXTRACTOR_ARGS
        ));
        if let Some(q) = qjs {
            let q = q.display().to_string().replace('\\', "/");
            raw.push(format!("js-runtimes=quickjs:{q}"));
        }
        cmd.arg(format!("--ytdl-raw-options={}", raw.join(",")));
        if let Some(p) = proxy {
            // mpv's own HTTP stack (lavf) uses --http-proxy; the environment
            // covers anything else that respects proxy variables.
            cmd.arg(format!("--http-proxy={p}"));
            cmd.env("HTTP_PROXY", p)
                .env("HTTPS_PROXY", p)
                .env("ALL_PROXY", p);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }

        let child = cmd.spawn()?;
        let playback = Arc::new(Mutex::new(Playback::default()));
        let (tx, rx) = channel::<String>();
        let (etx, erx) = channel::<Ev>();

        {
            let playback = playback.clone();
            thread::spawn(move || {
                let Some(file) = connect_pipe(&pipe) else {
                    return;
                };
                let handle = file_handle(&file);
                let playback_r = playback.clone();
                let read_ev = new_event();
                let write_ev = new_event();
                thread::spawn(move || read_loop(file, handle, playback_r, etx, read_ev));
                write_loop(handle, rx, write_ev);
            });
        }

        let this = Self {
            child,
            tx,
            playback,
            events: erx,
        };
        this.observe();
        Ok(this)
    }

    fn observe(&self) {
        for (id, name) in [
            (1, "time-pos"),
            (2, "duration"),
            (3, "pause"),
            (4, "media-title"),
            (5, "volume"),
            (6, "idle-active"),
            (7, "eof-reached"),
        ] {
            self.send(json!({"command": ["observe_property", id, name]}));
        }
    }

    /// Ask mpv for the current stream statistics. Responses arrive as JSON
    /// objects with `request_id` 101.. and are applied in `on_line`.
    pub fn poll_stats(&self) {
        const FIELDS: &[(u64, &str)] = &[
            (101, "video-bitrate"),
            (102, "audio-bitrate"),
            (103, "cache-speed"),
            (104, "cache-buffering-state"),
            (105, "demuxer-cache-duration"),
            (106, "paused-for-cache"),
            (107, "frame-drop-count"),
            (108, "decoder-frame-drop-count"),
            (109, "container-fps"),
            (110, "video-params/w"),
            (111, "video-params/h"),
            (112, "video-codec"),
            (113, "audio-codec"),
            (114, "hwdec-current"),
        ];
        for (rid, name) in FIELDS {
            self.send(json!({"command": ["get_property", name], "request_id": rid}));
        }
    }

    fn send(&self, v: Value) {
        let _ = self.tx.send(v.to_string());
    }

    pub fn load(&self, url: &str, fmt: &str) {
        // never carry a muted state over into a new stream
        self.send(json!({"command": ["set_property", "mute", false]}));
        self.send(json!({"command": ["set_property", "ytdl-format", fmt]}));
        self.send(json!({"command": ["loadfile", url, "replace"]}));
    }

    pub fn show_text(&self, text: &str, ms: u64) {
        self.send(json!({"command": ["show-text", text, ms]}));
    }

    pub fn toggle_pause(&self) {
        let at_end = self
            .playback
            .lock()
            .map(|p| p.eof && p.paused)
            .unwrap_or(false);
        if at_end {
            // mpv keeps the last frame open at EOF; restart from the beginning
            self.send(json!({"command": ["seek", 0, "absolute+exact"]}));
            self.send(json!({"command": ["set_property", "pause", false]}));
        } else {
            self.send(json!({"command": ["cycle", "pause"]}));
        }
    }

    pub fn seek_rel(&self, secs: f64) {
        self.send(json!({"command": ["seek", secs, "relative"]}));
    }

    pub fn seek_abs(&self, secs: f64) {
        self.send(json!({"command": ["seek", secs, "absolute+exact"]}));
    }

    pub fn set_volume(&self, v: f64) {
        self.send(json!({"command": ["set_property", "volume", v.clamp(0.0, 100.0)]}));
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        self.send(json!({"command": ["quit"]}));
        thread::sleep(Duration::from_millis(60));
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ------------------------------------------------------------------ IPC glue

const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;

fn connect_pipe(pipe: &str) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    for _ in 0..400 {
        if let Ok(f) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .open(pipe)
        {
            return Some(f);
        }
        thread::sleep(Duration::from_millis(25));
    }
    None
}

fn new_event() -> isize {
    unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as isize }
}

fn write_loop(raw: isize, rx: Receiver<String>, ev_raw: isize) {
    let ev = h(ev_raw);
    if ev.is_null() {
        return;
    }
    let handle = h(raw);
    let mut ol: OVERLAPPED = unsafe { std::mem::zeroed() };
    ol.hEvent = ev;

    for line in rx {
        let mut data = line.into_bytes();
        data.push(b'\n');
        if !write_all(handle, &mut ol, &data) {
            break;
        }
    }
    unsafe { CloseHandle(ev) };
}

fn write_all(handle: HANDLE, ol: &mut OVERLAPPED, data: &[u8]) -> bool {
    let ev = ol.hEvent;
    let mut off = 0usize;
    while off < data.len() {
        unsafe {
            *ol = std::mem::zeroed();
            ol.hEvent = ev;
            ResetEvent(ev);
            let mut n: u32 = 0;
            let ok = WriteFile(
                handle,
                data[off..].as_ptr(),
                (data.len() - off) as u32,
                std::ptr::null_mut(),
                ol,
            );
            if ok == 0 {
                if GetLastError() != ERROR_IO_PENDING {
                    return false;
                }
                if WaitForSingleObject(ev, INFINITE) != 0 {
                    return false;
                }
            }
            if GetOverlappedResult(handle, ol, &mut n, 0) == 0 || n == 0 {
                return false;
            }
            off += n as usize;
        }
    }
    true
}

fn read_loop(
    file: std::fs::File,
    raw: isize,
    playback: Arc<Mutex<Playback>>,
    etx: Sender<Ev>,
    ev_raw: isize,
) {
    let _keep_alive = file;
    let ev = h(ev_raw);
    if ev.is_null() {
        return;
    }
    let handle = h(raw);
    let mut ol: OVERLAPPED = unsafe { std::mem::zeroed() };
    ol.hEvent = ev;
    let mut buf = [0u8; 16384];
    let mut pending: Vec<u8> = Vec::new();

    loop {
        let mut n: u32 = 0;
        unsafe {
            *(&mut ol) = std::mem::zeroed();
            ol.hEvent = ev;
            ResetEvent(h(ev_raw));
            let ok = ReadFile(
                handle,
                buf.as_mut_ptr(),
                buf.len() as u32,
                std::ptr::null_mut(),
                &mut ol,
            );
            if ok == 0 {
                if GetLastError() != ERROR_IO_PENDING {
                    break;
                }
                if WaitForSingleObject(ev, INFINITE) != 0 {
                    break;
                }
            }
            if GetOverlappedResult(handle, &ol, &mut n, 0) == 0 {
                break;
            }
        }
        if n == 0 {
            break;
        }
        pending.extend_from_slice(&buf[..n as usize]);
        while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
            let raw: Vec<u8> = pending.drain(..=pos).collect();
            let text = String::from_utf8_lossy(&raw);
            let line = text.trim();
            if line.is_empty() {
                continue;
            }
            on_line(line, &playback, &etx);
        }
    }
    unsafe { CloseHandle(ev) };
}

fn on_line(line: &str, playback: &Arc<Mutex<Playback>>, etx: &Sender<Ev>) {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return;
    };

    // Responses to our `poll_stats` requests (request_id 101..).
    if let Some(rid) = v.get("request_id").and_then(|r| r.as_u64()) {
        if rid >= 100 {
            let data = &v["data"];
            if data.is_null() {
                return;
            }
            if let Ok(mut p) = playback.lock() {
                match rid {
                    101 => p.video_kbps = data.as_f64().unwrap_or(0.0).max(0.0) / 1000.0,
                    102 => p.audio_kbps = data.as_f64().unwrap_or(0.0).max(0.0) / 1000.0,
                    103 => p.net_bps = data.as_f64().unwrap_or(0.0).max(0.0),
                    104 => p.cache_pct = data.as_f64().unwrap_or(0.0),
                    105 => p.cache_dur = data.as_f64().unwrap_or(0.0),
                    106 => p.buffering = data.as_bool().unwrap_or(false),
                    107 => p.drop_frame = data.as_u64().unwrap_or(0),
                    108 => p.drop_dec = data.as_u64().unwrap_or(0),
                    109 => p.fps = data.as_f64().unwrap_or(0.0),
                    110 => p.width = data.as_u64().unwrap_or(0) as u32,
                    111 => p.height = data.as_u64().unwrap_or(0) as u32,
                    112 => p.vcodec = data.as_str().unwrap_or("").to_string(),
                    113 => p.acodec = data.as_str().unwrap_or("").to_string(),
                    114 => p.hwdec = data.as_str().unwrap_or("").to_string(),
                    _ => {}
                }
            }
            return;
        }
    }

    let event = v.get("event").and_then(|e| e.as_str()).unwrap_or("");
    match event {
        "property-change" => {
            let id = v.get("id").and_then(|i| i.as_u64()).unwrap_or(0);
            let data = &v["data"];
            if let Ok(mut p) = playback.lock() {
                match id {
                    1 => p.time = data.as_f64().unwrap_or(0.0),
                    2 => p.duration = data.as_f64().unwrap_or(0.0),
                    3 => p.paused = data.as_bool().unwrap_or(false),
                    4 => p.title = data.as_str().unwrap_or("").to_string(),
                    5 => p.volume = data.as_f64().unwrap_or(100.0),
                    6 => p.idle = data.as_bool().unwrap_or(true),
                    _ => p.eof = data.as_bool().unwrap_or(false),
                }
            }
        }
        "file-loaded" => {
            if let Ok(mut p) = playback.lock() {
                p.loaded = true;
                p.eof = false;
                p.idle = false;
            }
            let _ = etx.send(Ev::FileLoaded);
        }
        "end-file" => {
            let reason = v.get("reason").and_then(|r| r.as_str()).unwrap_or("");
            if let Ok(mut p) = playback.lock() {
                p.loaded = false;
                p.paused = true;
            }
            if reason == "error" {
                let detail = v
                    .get("error")
                    .and_then(|e| e.as_str())
                    .unwrap_or("unknown error");
                let _ = etx.send(Ev::LoadFailed(format!(
                    "could not play this video ({detail}) - check your connection or VPN"
                )));
            } else {
                let _ = etx.send(Ev::EndFile);
            }
        }
        "idle" => {
            if let Ok(mut p) = playback.lock() {
                p.idle = true;
            }
        }
        _ => {}
    }
}
