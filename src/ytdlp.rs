//! yt-dlp integration: binary discovery, metadata probing and downloading.
//!
//! Everything runs anonymously: no cookies, no browser profile, no account.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::sync::{Arc, Mutex};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, Default)]
pub struct Tools {
    pub ytdlp: Option<PathBuf>,
    pub mpv: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    /// QuickJS runtime (`qjs.exe`): lets yt-dlp solve YouTube's JS challenges
    /// and use fallback player clients when the default ones are bot-checked.
    pub qjs: Option<PathBuf>,
    /// Local HTTP proxy detected at startup (e.g. `http://127.0.0.1:10809`).
    pub proxy: Option<String>,
}

impl Tools {
    pub fn discover() -> Self {
        Self {
            ytdlp: which("yt-dlp"),
            mpv: which("mpv"),
            ffmpeg: which("ffmpeg"),
            qjs: which("qjs"),
            proxy: crate::proxy::detect(),
        }
    }

    pub fn missing(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.ytdlp.is_none() {
            v.push("yt-dlp");
        }
        if self.mpv.is_none() {
            v.push("mpv");
        }
        v
    }
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn candidates(name: &str) -> Vec<PathBuf> {
    let exe = format!("{name}.exe");
    let mut v = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        v.push(cwd.join("bin").join(&exe));
        v.push(cwd.join(&exe));
    }
    let dir = exe_dir();
    v.push(dir.join("bin").join(&exe));
    v.push(dir.join(&exe));
    if let Some(path) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&path) {
            v.push(p.join(&exe));
        }
    }
    v
}

pub fn which(name: &str) -> Option<PathBuf> {
    candidates(name).into_iter().find(|p| p.is_file())
}

#[derive(Clone, Debug, Default)]
pub struct Meta {
    pub title: String,
    pub duration: f64,
    pub heights: Vec<u32>,
}

/// YouTube extractor profile: try the default high-quality clients first and
/// automatically fall back to `web_embedded`/`mweb` (360p, needs QuickJS) when
/// YouTube answers the default clients with "confirm you're not a bot".
pub const YTDL_EXTRACTOR_ARGS: &str = "youtube:player_client=default,web_embedded,mweb";

/// Append the shared YouTube extraction options (fallback clients + JS runtime).
fn push_ytdl_extra(cmd: &mut Command, qjs: Option<&Path>) {
    cmd.arg("--extractor-args").arg(YTDL_EXTRACTOR_ARGS);
    if let Some(q) = qjs {
        cmd.arg("--js-runtimes").arg(format!("quickjs:{}", q.display()));
    }
}

/// Turn raw yt-dlp errors into a short actionable message when possible.
fn friendly_error(raw: &str) -> String {
    let low = raw.to_ascii_lowercase();
    if low.contains("not a bot") || low.contains("sign in to confirm") {
        "YouTube requires a bot check for this connection (\"Sign in to confirm you're not a bot\"). Switch to another VPN server and try again.".to_string()
    } else {
        raw.to_string()
    }
}

/// Ask yt-dlp for the JSON metadata and collect the available video heights.
pub fn probe(
    ytdlp: &Path,
    qjs: Option<&Path>,
    proxy: Option<&str>,
    url: &str,
) -> Result<Meta, String> {
    let mut cmd = Command::new(ytdlp);
    cmd.args([
        "--dump-single-json",
        "--no-warnings",
        "--no-playlist",
        "--no-progress",
        "--socket-timeout",
        "20",
    ]);
    if let Some(p) = proxy {
        cmd.arg("--proxy").arg(p);
    }
    push_ytdl_extra(&mut cmd, qjs);
    let out = cmd
        .arg(url)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run yt-dlp: {e}"))?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err
            .lines()
            .rev()
            .find(|l| l.contains("ERROR"))
            .unwrap_or("could not read this video")
            .trim()
            .to_string();
        return Err(friendly_error(&msg));
    }

    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("bad yt-dlp output: {e}"))?;

    let mut heights: Vec<u32> = Vec::new();
    if let Some(formats) = v.get("formats").and_then(|f| f.as_array()) {
        for f in formats {
            let vcodec = f.get("vcodec").and_then(|x| x.as_str()).unwrap_or("none");
            let ext = f.get("ext").and_then(|x| x.as_str()).unwrap_or("");
            if vcodec == "none" || ext == "mhtml" {
                continue;
            }
            if let Some(h) = f.get("height").and_then(|x| x.as_u64()) {
                let h = h as u32;
                if h >= 144 && h <= 4320 {
                    heights.push(h);
                }
            }
        }
    }
    heights.sort_unstable();
    heights.dedup();
    heights.reverse();

    Ok(Meta {
        title: v
            .get("title")
            .and_then(|x| x.as_str())
            .unwrap_or("unknown video")
            .to_string(),
        duration: v.get("duration").and_then(|x| x.as_f64()).unwrap_or(0.0),
        heights,
    })
}

/// Format selector used by mpv (mpv merges separate video/audio streams itself).
pub fn mpv_format(height: Option<u32>) -> String {
    match height {
        Some(h) => format!("bestvideo[height<={h}]+bestaudio/best[height<={h}]"),
        None => "bestvideo+bestaudio/best".to_string(),
    }
}

/// Audio-only selector for mpv's "AUDIO" mode (no video stream is downloaded).
pub fn mpv_audio_format() -> String {
    "bestaudio/best".to_string()
}

/// Audio-only bitrates (kbps) offered for MP3 conversion when ffmpeg is available.
pub const AUDIO_BITRATES: &[u32] = &[128, 192, 256, 320];

/// What to download: the video (optionally capped at a height) or just the audio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DlKind {
    Video { height: Option<u32> },
    Audio { kbps: u32 },
}

/// Format selector used by yt-dlp for video downloads.
pub fn download_format(height: Option<u32>, can_merge: bool) -> String {
    match (height, can_merge) {
        (Some(h), true) => format!("bestvideo[height<={h}]+bestaudio/best[height<={h}]"),
        (Some(h), false) => format!("best[height<={h}]/best"),
        (None, true) => "bestvideo+bestaudio/best".to_string(),
        (None, false) => "best".to_string(),
    }
}

#[derive(Clone, Debug, Default)]
pub struct DlState {
    pub pct: f32,
    pub speed: String,
    pub eta: String,
    pub stage: String,
    pub file: Option<PathBuf>,
    pub error: Option<String>,
    pub done: bool,
    pub running: bool,
}

pub struct Download {
    pub child: Child,
    pub state: Arc<Mutex<DlState>>,
    pub dir: PathBuf,
}

impl Download {
    pub fn cancel(&mut self) {
        #[cfg(windows)]
        {
            let pid = self.child.id();
            let killed = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !killed {
                let _ = self.child.kill();
            }
        }
        #[cfg(not(windows))]
        {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        if let Ok(mut s) = self.state.lock() {
            s.running = false;
            s.error = Some("cancelled".to_string());
        }
    }
}

pub fn start(
    ytdlp: &Path,
    ffmpeg: Option<&Path>,
    qjs: Option<&Path>,
    proxy: Option<&str>,
    url: &str,
    kind: &DlKind,
    dir: &Path,
) -> Result<Download, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;

    let template = dir.join("%(title).100B [%(id)s].%(ext)s");

    let mut cmd = Command::new(ytdlp);
    cmd.args([
        "--no-warnings",
        "--no-playlist",
        "--newline",
        "--no-mtime",
        "--retries",
        "3",
        "--fragment-retries",
        "3",
        "--windows-filenames",
    ]);
    match kind {
        DlKind::Video { height } => {
            let can_merge = ffmpeg.is_some();
            let fmt = download_format(*height, can_merge);
            cmd.arg("-f").arg(fmt);
            if let Some(f) = ffmpeg {
                // ffmpeg lives next to yt-dlp in bin\, which is not necessarily in PATH
                cmd.arg("--ffmpeg-location").arg(f);
                cmd.args(["--merge-output-format", "mp4/mkv"]);
            }
        }
        DlKind::Audio { kbps } => {
            cmd.arg("-f").arg("bestaudio/best");
            if let Some(f) = ffmpeg {
                cmd.args(["-x", "--audio-format", "mp3", "--audio-quality"])
                    .arg(format!("{}K", (*kbps).clamp(32, 320)))
                    .arg("--ffmpeg-location")
                    .arg(f);
            }
        }
    }
    if let Some(p) = proxy {
        cmd.arg("--proxy").arg(p);
    }
    push_ytdl_extra(&mut cmd, qjs);
    cmd.arg("-o").arg(&template).arg(url);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|e| format!("cannot run yt-dlp: {e}"))?;

    let state = Arc::new(Mutex::new(DlState {
        running: true,
        stage: "starting".to_string(),
        ..Default::default()
    }));

    if let Some(out) = child.stdout.take() {
        let st = state.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                parse_line(&line, &st);
            }
        });
    }
    if let Some(err) = child.stderr.take() {
        let st = state.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if line.contains("ERROR") {
                    if let Ok(mut s) = st.lock() {
                        s.error = Some(clean_error(&line));
                    }
                }
            }
        });
    }

    Ok(Download {
        child,
        state,
        dir: dir.to_path_buf(),
    })
}

fn clean_error(line: &str) -> String {
    line.trim()
        .trim_start_matches("ERROR:")
        .trim()
        .chars()
        .take(180)
        .collect()
}

fn parse_line(line: &str, st: &Arc<Mutex<DlState>>) {
    let Ok(mut s) = st.lock() else { return };

    if line.starts_with("[download]") {
        if let Some(num) = line.split('%').next().and_then(|p| p.split_whitespace().last()) {
            if let Ok(pct) = num.parse::<f32>() {
                s.pct = pct.clamp(0.0, 100.0);
                s.stage = "downloading".to_string();
            }
        }
        if let Some(rest) = line.split(" at ").nth(1) {
            s.speed = rest.split_whitespace().next().unwrap_or("").to_string();
        }
        if let Some(rest) = line.split("ETA ").nth(1) {
            s.eta = rest.split_whitespace().next().unwrap_or("").to_string();
        }
        if let Some(rest) = line.split("Destination:").nth(1) {
            s.file = Some(PathBuf::from(rest.trim()));
        }
        if s.file.is_none() {
            if let Some(rest) = line.split("] ").nth(1) {
                if let Some(path) = rest.strip_suffix(" has already been downloaded") {
                    s.file = Some(PathBuf::from(path.trim()));
                    s.stage = "done".to_string();
                }
            }
        }
    } else if line.starts_with("[Merger]") {
        if let Some(start) = line.find('"') {
            if let Some(end) = line[start + 1..].find('"') {
                s.file = Some(PathBuf::from(&line[start + 1..start + 1 + end]));
            }
        }
        s.stage = "merging".to_string();
    } else if line.starts_with("[ExtractAudio]") {
        if let Some(rest) = line.split("Destination:").nth(1) {
            let p = rest.trim();
            if !p.is_empty() {
                s.file = Some(PathBuf::from(p));
            }
        }
        s.stage = "post-processing".to_string();
    } else if line.starts_with("[FixupM3u8]") {
        s.stage = "post-processing".to_string();
    }
}

/// Compact result of a yt-dlp self-update attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateOutcome {
    Updated { version: Option<String> },
    UpToDate { version: Option<String> },
    Failed(String),
}

/// `yt-dlp --version` (e.g. `2026.12.12`).
pub fn version(ytdlp: &Path) -> Option<String> {
    let out = Command::new(ytdlp)
        .arg("--version")
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if v.is_empty() {
        None
    } else {
        Some(v)
    }
}

fn last_error_line(out: &str) -> String {
    out.lines()
        .rev()
        .map(|l| l.trim())
        .find(|l| !l.is_empty() && !l.starts_with("Latest version"))
        .unwrap_or("update failed")
        .chars()
        .take(140)
        .collect()
}

fn classify_update(success: bool, text: &str, version: Option<String>) -> UpdateOutcome {
    let lower = text.to_ascii_lowercase();
    if success {
        if lower.contains("is up to date") {
            UpdateOutcome::UpToDate { version }
        } else if lower.contains("updated")
            || lower.contains("downloading")
            || lower.contains("latest version")
        {
            UpdateOutcome::Updated { version }
        } else {
            UpdateOutcome::UpToDate { version }
        }
    } else {
        let msg = last_error_line(text);
        let low = msg.to_ascii_lowercase();
        let busy = low.contains("access is denied")
            || low.contains("winerror 5")
            || low.contains("being used")
            || low.contains("another process")
            || low.contains("permission denied");
        if busy {
            UpdateOutcome::Failed(
                "yt-dlp.exe is busy - stop playback/download and try again".to_string(),
            )
        } else {
            UpdateOutcome::Failed(msg)
        }
    }
}

/// Self-update through yt-dlp's own updater (`--update` = latest stable build).
pub fn update(ytdlp: &Path, proxy: Option<&str>) -> UpdateOutcome {
    let mut cmd = Command::new(ytdlp);
    cmd.args(["--no-warnings", "--update"]);
    if let Some(p) = proxy {
        cmd.arg("--proxy").arg(p);
    }
    let out = match cmd
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .output()
    {
        Ok(o) => o,
        Err(e) => return UpdateOutcome::Failed(format!("cannot run yt-dlp: {e}")),
    };
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.stderr.is_empty() {
        text.push('\n');
        text.push_str(&String::from_utf8_lossy(&out.stderr));
    }
    classify_update(out.status.success(), &text, version(ytdlp))
}

fn update_stamp_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(dirs::data_local_dir)?;
    Some(base.join("yt-guest").join("ytdlp-update.txt"))
}

/// Automatic update interval (hours * 3600).
const AUTO_UPDATE_EVERY_SECS: u64 = 24 * 60 * 60;

/// True when the automatic update check has not succeeded within the last 24 h.
pub fn auto_update_due() -> bool {
    let Some(p) = update_stamp_path() else { return true };
    let Ok(modified) = std::fs::metadata(&p).and_then(|m| m.modified()) else {
        return true;
    };
    match std::time::SystemTime::now().duration_since(modified) {
        Ok(age) => age.as_secs() >= AUTO_UPDATE_EVERY_SECS,
        Err(_) => true,
    }
}

/// Remember that a successful update check just happened.
pub fn mark_update_checked() {
    if let Some(p) = update_stamp_path() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&p, b"ok\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_selectors() {
        assert_eq!(mpv_format(None), "bestvideo+bestaudio/best");
        assert_eq!(
            mpv_format(Some(720)),
            "bestvideo[height<=720]+bestaudio/best[height<=720]"
        );
        assert_eq!(
            download_format(Some(1080), true),
            "bestvideo[height<=1080]+bestaudio/best[height<=1080]"
        );
        assert_eq!(download_format(Some(1080), false), "best[height<=1080]/best");
        assert_eq!(download_format(None, true), "bestvideo+bestaudio/best");
        assert_eq!(download_format(None, false), "best");
    }

    #[test]
    fn parses_progress_and_paths() {
        let st = Arc::new(Mutex::new(DlState::default()));

        parse_line(
            "[download]  12.3% of  10.00MiB at  1.50MiB/s ETA 00:06",
            &st,
        );
        {
            let s = st.lock().unwrap();
            assert!((s.pct - 12.3).abs() < 0.01);
            assert_eq!(s.speed, "1.50MiB/s");
            assert_eq!(s.eta, "00:06");
        }

        parse_line(
            r#"[download] Destination: C:\Users\me\Downloads\yt-guest\Clip [abc].mp4"#,
            &st,
        );
        assert_eq!(
            st.lock().unwrap().file.as_deref(),
            Some(Path::new(r"C:\Users\me\Downloads\yt-guest\Clip [abc].mp4"))
        );

        parse_line(
            r#"[Merger] Merging formats into "C:\Users\me\Downloads\yt-guest\Clip [abc].mkv""#,
            &st,
        );
        {
            let s = st.lock().unwrap();
            assert_eq!(s.stage, "merging");
            assert_eq!(
                s.file.as_deref(),
                Some(Path::new(r"C:\Users\me\Downloads\yt-guest\Clip [abc].mkv"))
            );
        }

        let st2 = Arc::new(Mutex::new(DlState::default()));
        parse_line(
            r#"[download] C:\Users\me\Downloads\yt-guest\Old [x].mp4 has already been downloaded"#,
            &st2,
        );
        assert_eq!(
            st2.lock().unwrap().file.as_deref(),
            Some(Path::new(r"C:\Users\me\Downloads\yt-guest\Old [x].mp4"))
        );
    }

    #[test]
    fn parses_audio_conversion_destination() {
        let st = Arc::new(Mutex::new(DlState::default()));
        parse_line(
            r#"[ExtractAudio] Destination: C:\Users\me\Downloads\yt-guest\Clip [abc].mp3"#,
            &st,
        );
        let s = st.lock().unwrap();
        assert_eq!(s.stage, "post-processing");
        assert_eq!(
            s.file.as_deref(),
            Some(Path::new(r"C:\Users\me\Downloads\yt-guest\Clip [abc].mp3"))
        );
    }

    #[test]
    fn friendly_probe_errors() {
        let raw = "ERROR: [youtube] abc: Sign in to confirm you're not a bot. Use --cookies-from-browser";
        let msg = friendly_error(raw);
        assert!(msg.contains("bot check"), "{msg}");
        assert!(msg.contains("VPN"), "{msg}");
        assert_eq!(friendly_error("ERROR: Video unavailable"), "ERROR: Video unavailable");
    }

    #[test]
    fn classifies_ytdlp_update_output() {
        let up = "Latest version: stable@2026.12.12 from yt-dlp/yt-dlp\nyt-dlp is up to date (stable@2026.12.12 from yt-dlp/yt-dlp)\n";
        assert_eq!(
            classify_update(true, up, Some("2026.12.12".into())),
            UpdateOutcome::UpToDate {
                version: Some("2026.12.12".into())
            }
        );

        let upd = "Current version: 2026.12.12\nLatest version: stable@2026.12.18 from yt-dlp/yt-dlp\nDownloading ...\nUpdated yt-dlp to version 2026.12.18\n";
        assert_eq!(
            classify_update(true, upd, Some("2026.12.18".into())),
            UpdateOutcome::Updated {
                version: Some("2026.12.18".into())
            }
        );

        let busy = "ERROR: Unable to update: [WinError 5] Access is denied: 'yt-dlp.exe'";
        match classify_update(false, busy, None) {
            UpdateOutcome::Failed(msg) => assert!(msg.contains("busy"), "{msg}"),
            other => panic!("unexpected: {other:?}"),
        }

        let net = "ERROR: Unable to download latest version: <urlopen error timed out>";
        match classify_update(false, net, None) {
            UpdateOutcome::Failed(msg) => assert!(msg.contains("timed out"), "{msg}"),
            other => panic!("unexpected: {other:?}"),
        }
    }
}
