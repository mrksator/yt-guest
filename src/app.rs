use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use egui::{Align, Align2, Color32, Key, Layout, Rect, RichText, Sense, TextEdit, Ui, UiBuilder, Vec2};

use crate::dither::Dither;
use crate::mpv::{Ev, Mpv};
use crate::theme;
use crate::url;
use crate::win::Embed;
use crate::ytdlp::{self, DlState, Download, Meta, Tools};

const TITLE_H: f32 = 24.0;
/// Height of the floating player controls strip (link field + buttons + status)
/// shown at the top of the body while a video is open.
const PLAYER_STRIP_H: f32 = 64.0;
const BOT_H: f32 = 52.0;
const QUEUE_W: f32 = 272.0;
const STATS_W: f32 = 300.0;
/// Slim rail kept free for the drawer tab while video is on screen.
const RAIL: f32 = 24.0;
/// Number of 1 Hz samples kept for the bitrate chart (60 s window).
const STATS_MAX: usize = 60;
/// Default-quality choices offered next to the main-screen link field.
const DEFAULT_HEIGHTS: &[u32] = &[2160, 1440, 1080, 720, 480, 360, 240, 144];
const QUEUE_HINT: &str = "one link per line - played in order";
const HINT: &str = "SPACE pause   <-/-> 5s   UP/DOWN volume   F / double-click exit fullscreen";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Loading,
    Playing,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveKind {
    Video,
    Audio,
}

struct SaveDialog {
    kind: SaveKind,
    video_q: Option<u32>,
    audio_kbps: u32,
    dir: PathBuf,
}

pub struct App {
    tools: Tools,
    mpv: Option<Mpv>,
    embed: Option<Embed>,
    hwnd: Option<isize>,
    dither: Dither,

    // yt-dlp version + self-update (startup check and manual refresh button)
    ytdlp_version: Option<String>,
    ytdlp_updating: bool,
    ytdlp_update_rx: Option<Receiver<(Option<ytdlp::UpdateOutcome>, Option<String>, bool)>>,

    // URL / playback state
    url_input: String,
    current_url: Option<String>,
    phase: Phase,
    error: Option<String>,
    meta: Option<Meta>,
    qualities: Vec<u32>,
    quality: Option<u32>,
    probe_rx: Option<Receiver<Result<Meta, String>>>,
    resume_at: Option<f64>,

    // download state
    download: Option<Download>,
    dl: Option<Arc<Mutex<DlState>>>,
    saved_note: Option<(String, Instant)>,
    save_dialog: Option<SaveDialog>,
    download_dir: PathBuf,
    save_dir_ok: bool,
    dl_spec: Option<(ytdlp::DlKind, PathBuf)>,
    dl_retries: u8,
    dl_exit: Option<Instant>,

    // play queue (right drop-down drawer)
    queue_open: bool,
    queue_pinned: bool,
    queue_text: String,
    queue_pos: Option<usize>,
    eof_seen: bool,
    queue_rect: Rect,
    queue_tab_rect: Rect,

    // "geek" statistics (left drop-down drawer)
    stats_open: bool,
    stats_pinned: bool,
    stats_rect: Rect,
    stats_tab_rect: Rect,
    stats_samples: VecDeque<[f32; 3]>,
    stats_last: Instant,

    // ui state
    fullscreen: bool,
    /// "AUDIO" mode: only the audio track is streamed, the video surface is hidden.
    audio_only: bool,
    /// Popup open flags for the two custom quality drop-downs.
    quality_open: bool,
    hero_q_open: bool,
    /// Default quality for newly opened videos (None = best available).
    default_quality: Option<u32>,
    video_rect: Option<Rect>,
    pending_click: Option<Instant>,
    toast: Option<(String, Instant)>,
    last_frame: Instant,
    dt: f32,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::setup(&cc.egui_ctx);

        let tools = Tools::discover();
        let hwnd = window_hwnd(cc);
        if let Some(h) = hwnd {
            crate::win::fit_window(h);
        }

        let mut mpv = None;
        let mut embed = None;
        let mut error = None;

        match (&tools.mpv, hwnd) {
            (Some(path), Some(h)) => {
                match Mpv::spawn(
                path,
                h,
                tools.ytdlp.as_deref(),
                tools.qjs.as_deref(),
                tools.proxy.as_deref(),
            ) {
                    Ok(p) => {
                        mpv = Some(p);
                        embed = Some(Embed::new(h));
                    }
                    Err(e) => error = Some(format!("cannot start mpv: {e}")),
                }
            }
            (None, _) => {}
            (_, None) => error = Some("unsupported window backend".to_string()),
        }

        let download_dir = default_download_dir();
        let save_dir_ok = dir_writable(&download_dir);

        let mut app = Self {
            tools,
            mpv,
            embed,
            hwnd,
            dither: Dither::new(),
            ytdlp_version: None,
            ytdlp_updating: false,
            ytdlp_update_rx: None,
            url_input: String::new(),
            current_url: None,
            phase: Phase::Idle,
            error,
            meta: None,
            qualities: Vec::new(),
            quality: None,
            probe_rx: None,
            resume_at: None,
            download: None,
            dl: None,
            saved_note: None,
            save_dialog: None,
            download_dir,
            save_dir_ok,
            dl_spec: None,
            dl_retries: 0,
            dl_exit: None,
            queue_open: false,
            queue_pinned: false,
            queue_text: String::new(),
            queue_pos: None,
            eof_seen: false,
            queue_rect: Rect::NOTHING,
            queue_tab_rect: Rect::NOTHING,
            stats_open: false,
            stats_pinned: false,
            stats_rect: Rect::NOTHING,
            stats_tab_rect: Rect::NOTHING,
            stats_samples: VecDeque::new(),
            stats_last: Instant::now(),
            fullscreen: false,
            audio_only: false,
            quality_open: false,
            hero_q_open: false,
            default_quality: None,
            video_rect: None,
            pending_click: None,
            toast: None,
            last_frame: Instant::now(),
            dt: 0.0,
        };
        // background version check; also self-updates yt-dlp if the last
        // successful check is older than 24 hours
        app.start_ytdlp_update(&cc.egui_ctx, true);
        app
    }

    /// Fetch the yt-dlp version and (auto mode: at most once per 24 h) run
    /// `yt-dlp --update` in a background thread. The result is polled in `tick`.
    fn start_ytdlp_update(&mut self, ctx: &egui::Context, auto: bool) {
        if self.ytdlp_updating {
            return;
        }
        let Some(y) = self.tools.ytdlp.clone() else { return };
        let proxy = self.tools.proxy.clone();
        let (tx, rx) = channel::<(Option<ytdlp::UpdateOutcome>, Option<String>, bool)>();
        self.ytdlp_updating = true;
        self.ytdlp_update_rx = Some(rx);
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let outcome = if auto && !ytdlp::auto_update_due() {
                None
            } else {
                let r = ytdlp::update(&y, proxy.as_deref());
                if !matches!(r, ytdlp::UpdateOutcome::Failed(_)) {
                    ytdlp::mark_update_checked();
                }
                Some(r)
            };
            let version = ytdlp::version(&y);
            let _ = tx.send((outcome, version, !auto));
            ctx2.request_repaint();
        });
    }

    fn has_video(&self) -> bool {
        self.current_url.is_some() && matches!(self.phase, Phase::Loading | Phase::Playing)
    }

    // ------------------------------------------------------------------ logic

    /// If no proxy was found at startup (VPN was off), look again right before
    /// loading a link. mpv only reads its proxy options at spawn time, so the
    /// idle sidecar is restarted when a proxy appears.
    fn ensure_proxy(&mut self) {
        if self.tools.proxy.is_some() || self.tools.mpv.is_none() {
            return;
        }
        let Some(p) = crate::proxy::detect() else { return };
        self.tools.proxy = Some(p);
        if let (Some(path), Some(h)) = (self.tools.mpv.clone(), self.hwnd) {
            self.mpv = None;
            match Mpv::spawn(
                &path,
                h,
                self.tools.ytdlp.as_deref(),
                self.tools.qjs.as_deref(),
                self.tools.proxy.as_deref(),
            ) {
                Ok(m) => self.mpv = Some(m),
                Err(e) => self.error = Some(format!("cannot start mpv: {e}")),
            }
            if self.embed.is_none() {
                self.embed = Some(Embed::new(h));
            }
        }
    }

    fn start_watch(&mut self, ctx: &egui::Context) {
        self.error = None;
        self.toast = None;
        self.ensure_proxy();

        let Some(canon) = url::canonical(&self.url_input) else {
            self.error = Some("that does not look like a youtube link".to_string());
            return;
        };
        if self.mpv.is_none() {
            self.error = Some(if self.tools.mpv.is_none() {
                "mpv is not available - see the note below".to_string()
            } else {
                "mpv failed to start".to_string()
            });
            return;
        }

        self.url_input = canon.clone();
        self.current_url = Some(canon.clone());
        self.queue_pos = self.queue_entries().iter().position(|e| *e == canon);
        self.meta = None;
        self.qualities.clear();
        // every newly opened video starts in the quality chosen on the main screen
        self.quality = self.default_quality;
        self.resume_at = None;
        self.phase = Phase::Loading;
        self.saved_note = None;
        self.stats_samples.clear();
        self.stats_last = Instant::now();
        self.quality_open = false;
        self.hero_q_open = false;

        if let Some(m) = &self.mpv {
            let fmt = if self.audio_only {
                ytdlp::mpv_audio_format()
            } else {
                ytdlp::mpv_format(self.quality)
            };
            m.load(&canon, &fmt);
        }

        if let Some(y) = &self.tools.ytdlp {
            let (tx, rx) = channel();
            let y = y.clone();
            let u = canon.clone();
            let px = self.tools.proxy.clone();
            let qj = self.tools.qjs.clone();
            let ctx2 = ctx.clone();
            std::thread::spawn(move || {
                let r = ytdlp::probe(&y, qj.as_deref(), px.as_deref(), &u);
                let _ = tx.send(r);
                ctx2.request_repaint();
            });
            self.probe_rx = Some(rx);
        }
    }

    /// Restart the current video with the selected quality, resuming at the same position.
    fn reload(&mut self) {
        let Some(mpv) = self.mpv.as_ref() else { return };
        let Some(u) = self.current_url.clone() else { return };
        let t = mpv.playback.lock().map(|p| p.time).unwrap_or(0.0);
        if t > 0.5 {
            self.resume_at = Some(t);
        }
        let fmt = if self.audio_only {
            ytdlp::mpv_audio_format()
        } else {
            ytdlp::mpv_format(self.quality)
        };
        mpv.load(&u, &fmt);
        self.phase = Phase::Loading;
    }

    /// Switch between the full video and audio-only playback. The stream is
    /// reloaded with an audio-only (or video+audio) format and resumes at the
    /// exact second the other mode was at.
    fn toggle_audio_only(&mut self) {
        if !self.has_video() {
            return;
        }
        let t = self
            .mpv
            .as_ref()
            .and_then(|m| m.playback.lock().ok().map(|p| p.time))
            .unwrap_or(0.0);
        let Some(u) = self.current_url.clone() else { return };
        self.audio_only = !self.audio_only;
        self.resume_at = if t > 0.5 { Some(t) } else { None };
        self.eof_seen = false;
        self.stats_samples.clear();
        self.phase = Phase::Loading;
        let fmt = if self.audio_only {
            ytdlp::mpv_audio_format()
        } else {
            ytdlp::mpv_format(self.quality)
        };
        if let Some(m) = &self.mpv {
            m.load(&u, &fmt);
        }
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
        if self.fullscreen {
            if let Some(m) = &self.mpv {
                m.show_text(HINT, 3000);
            }
        }
    }

    // ------------------------------------------------------------------ queue

    /// Canonical links from the queue editor, in order.
    fn queue_entries(&self) -> Vec<String> {
        self.queue_text
            .lines()
            .filter_map(url::canonical)
            .collect()
    }

    /// Next queue slot after the current video (or the first one when the
    /// current video is not part of the queue).
    fn next_queue_entry(&self) -> Option<(usize, String)> {
        let entries = self.queue_entries();
        if entries.is_empty() {
            return None;
        }
        let cur = self.current_url.clone().unwrap_or_default();
        if let Some(i) = self.queue_pos {
            if entries.get(i) == Some(&cur) {
                return entries.get(i + 1).cloned().map(|u| (i + 1, u));
            }
        }
        match entries.iter().position(|e| *e == cur) {
            Some(i) => entries.get(i + 1).cloned().map(|u| (i + 1, u)),
            None => Some((0, entries[0].clone())),
        }
    }

    fn start_queue_entry(&mut self, ctx: &egui::Context, idx: usize, url: String) {
        self.url_input = url;
        self.start_watch(ctx);
        if self.phase == Phase::Loading {
            self.queue_pos = Some(idx);
        }
    }

    fn queue_play(&mut self, ctx: &egui::Context) {
        match self.next_queue_entry() {
            Some((i, u)) => self.start_queue_entry(ctx, i, u),
            None => {
                let msg = if self.queue_entries().is_empty() {
                    "queue is empty - paste links into the queue panel"
                } else {
                    "end of queue"
                };
                self.toast = Some((msg.to_string(), Instant::now()));
            }
        }
    }

    // --------------------------------------------------------------- download

    fn open_save_dialog(&mut self) {
        if self.download.is_some() {
            self.toast = Some(("a download is already running".to_string(), Instant::now()));
            return;
        }
        if self.tools.ytdlp.is_none() {
            self.toast = Some(("yt-dlp not found".to_string(), Instant::now()));
            return;
        }
        self.save_dialog = Some(SaveDialog {
            kind: SaveKind::Video,
            video_q: self.quality,
            audio_kbps: 192,
            dir: self.download_dir.clone(),
        });
    }

    fn start_download_from_dialog(&mut self) {
        let Some(dlg) = self.save_dialog.take() else { return };
        if self.tools.ytdlp.is_none() {
            self.toast = Some(("yt-dlp not found".to_string(), Instant::now()));
            return;
        }
        let Some(u) = self.current_url.clone() else { return };
        let _ = u;
        let kind = match dlg.kind {
            SaveKind::Video => ytdlp::DlKind::Video { height: dlg.video_q },
            SaveKind::Audio => ytdlp::DlKind::Audio { kbps: dlg.audio_kbps },
        };
        self.download_dir = dlg.dir.clone();
        self.save_dir_ok = dir_writable(&dlg.dir);
        self.dl_spec = Some((kind, dlg.dir));
        self.dl_retries = 0;
        self.spawn_download();
    }

    /// Start a fresh yt-dlp process for the stored download spec.
    fn spawn_download(&mut self) {
        let Some(y) = self.tools.ytdlp.clone() else {
            self.toast = Some(("yt-dlp not found".to_string(), Instant::now()));
            return;
        };
        let Some(u) = self.current_url.clone() else { return };
        let Some((kind, dir)) = self.dl_spec.clone() else { return };
        match ytdlp::start(
            &y,
            self.tools.ffmpeg.as_deref(),
            self.tools.qjs.as_deref(),
            self.tools.proxy.as_deref(),
            &u,
            &kind,
            &dir,
        ) {
            Ok(d) => {
                self.dl = Some(d.state.clone());
                self.download = Some(d);
                self.dl_exit = None;
            }
            Err(e) => {
                self.toast = Some((e.clone(), Instant::now()));
                if let Some(st) = &self.dl {
                    if let Ok(mut s) = st.lock() {
                        s.running = false;
                        s.error = Some(e);
                    }
                }
            }
        }
    }

    fn cancel_download(&mut self) {
        if let Some(d) = &mut self.download {
            d.cancel();
        }
    }

    fn dismiss_download(&mut self) {
        self.download = None;
        self.dl = None;
    }

    fn tick(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.dt = (now - self.last_frame).as_secs_f32().clamp(0.0, 0.2);
        self.last_frame = now;

        // deferred single click on the video (so double-click only toggles fullscreen)
        if let Some(t) = self.pending_click {
            if t.elapsed() >= Duration::from_millis(230) {
                self.pending_click = None;
                if self.has_video() {
                    if let Some(m) = &self.mpv {
                        m.toggle_pause();
                    }
                }
            }
        }

        // metadata probe result
        let mut probe_result = None;
        if let Some(rx) = &self.probe_rx {
            match rx.try_recv() {
                Ok(r) => probe_result = Some(Some(r)),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => probe_result = Some(None),
            }
        }
        if let Some(res) = probe_result {
            self.probe_rx = None;
            match res {
                Some(Ok(meta)) => {
                    self.qualities = meta.heights.clone();
                    self.meta = Some(meta);
                }
                Some(Err(e)) => {
                    let msg = format!("formats unavailable: {e}");
                    self.toast = Some((msg.clone(), now));
                    if !self.has_video() {
                        self.error = Some(msg);
                    }
                }
                None => {}
            }
        }

        // yt-dlp version / self-update result
        let mut upd_msg = None;
        if let Some(rx) = &self.ytdlp_update_rx {
            match rx.try_recv() {
                Ok(m) => upd_msg = Some(m),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.ytdlp_update_rx = None;
                    self.ytdlp_updating = false;
                }
            }
        }
        if let Some((outcome, version, manual)) = upd_msg {
            self.ytdlp_update_rx = None;
            self.ytdlp_updating = false;
            if let Some(v) = version {
                self.ytdlp_version = Some(v);
            }
            match outcome {
                Some(ytdlp::UpdateOutcome::Updated { .. }) => {
                    let v = self.ytdlp_version.clone().unwrap_or_else(|| "?".into());
                    self.toast = Some((format!("yt-dlp updated to {v}"), now));
                }
                Some(ytdlp::UpdateOutcome::UpToDate { .. }) => {
                    if manual {
                        let v = self.ytdlp_version.clone().unwrap_or_else(|| "?".into());
                        self.toast = Some((format!("yt-dlp is up to date ({v})"), now));
                    }
                }
                Some(ytdlp::UpdateOutcome::Failed(e)) => {
                    if manual {
                        self.toast = Some((format!("yt-dlp update failed: {e}"), now));
                    }
                }
                None => {}
            }
        }

        // mpv events
        loop {
            let ev = self.mpv.as_ref().and_then(|m| m.events.try_recv().ok());
            let Some(ev) = ev else { break };
            match ev {
                Ev::FileLoaded => {
                    self.phase = Phase::Playing;
                    if let Some(t) = self.resume_at.take() {
                        if t > 1.0 {
                            if let Some(m) = &self.mpv {
                                m.seek_abs(t);
                            }
                        }
                    }
                    // start collecting stream statistics right away
                    self.stats_samples.clear();
                    self.stats_last = Instant::now() - Duration::from_millis(500);
                    if let Some(m) = &self.mpv {
                        m.poll_stats();
                    }
                }
                Ev::EndFile => {}
                Ev::LoadFailed(msg) => {
                    self.phase = Phase::Idle;
                    // prefer the yt-dlp error text if the probe already reported one
                    let detail = self.toast.take().map(|(m, _)| m).unwrap_or(msg);
                    self.error = Some(detail);
                }
            }
        }

        // auto-advance through the play queue when the current video reaches EOF
        let at_eof = self.phase == Phase::Playing
            && self
                .mpv
                .as_ref()
                .and_then(|m| m.playback.lock().ok().map(|p| p.eof))
                .unwrap_or(false);
        if at_eof {
            if !self.eof_seen {
                self.eof_seen = true;
                if let Some((i, u)) = self.next_queue_entry() {
                    self.start_queue_entry(ctx, i, u);
                }
            }
        } else {
            self.eof_seen = false;
        }

        // download completion (with automatic retries for transient YouTube refusals)
        let mut finished = None;
        if let Some(d) = &mut self.download {
            if let Ok(Some(status)) = d.child.try_wait() {
                let since = *self.dl_exit.get_or_insert_with(Instant::now);
                // give the stdout/stderr reader threads a moment to flush their last lines
                if since.elapsed() >= Duration::from_millis(180) {
                    finished = Some(status);
                }
            }
        }
        if let Some(status) = finished {
            self.dl_exit = None;
            let mut retry = false;
            let mut final_err: Option<String> = None;
            if let Some(st) = &self.dl {
                if let Ok(mut s) = st.lock() {
                    if status.success() {
                        s.running = false;
                        s.done = true;
                        s.pct = 100.0;
                        s.stage = "done".to_string();
                    } else {
                        let raw = s
                            .error
                            .clone()
                            .unwrap_or_else(|| format!("yt-dlp exited with {status}"));
                        let low = raw.to_ascii_lowercase();
                        let transient = low.contains("403")
                            || low.contains("unable to download")
                            || low.contains("not a bot")
                            || low.contains("429");
                        if transient && self.dl_retries < 2 {
                            retry = true;
                        } else {
                            s.running = false;
                            final_err = Some(if transient {
                                format!(
                                    "{raw} - YouTube refused this download; try again later or switch the VPN server"
                                )
                            } else {
                                raw
                            });
                        }
                    }
                }
            }
            if retry {
                // fresh yt-dlp run: new extraction, new media URLs
                self.dl_retries += 1;
                self.download = None;
                self.dl = None;
                self.spawn_download();
            } else if let Some(e) = final_err {
                if let Some(st) = &self.dl {
                    if let Ok(mut s) = st.lock() {
                        s.error = Some(e);
                    }
                }
            }
        }

        // 1 Hz stream statistics sampling for the "geek" panel
        if self.has_video() {
            if self.stats_last.elapsed() >= Duration::from_secs(1) {
                self.stats_last = Instant::now();
                if let Some(m) = &self.mpv {
                    if let Ok(p) = m.playback.lock() {
                        let sample = [
                            p.video_kbps as f32,
                            p.audio_kbps as f32,
                            (p.net_bps * 8.0 / 1000.0) as f32,
                        ];
                        if self.stats_samples.len() >= STATS_MAX {
                            self.stats_samples.pop_front();
                        }
                        self.stats_samples.push_back(sample);
                    }
                    m.poll_stats();
                }
            }
        }

        // expire transient messages
        if let Some((_, t)) = &self.toast {
            if t.elapsed() > Duration::from_secs(8) {
                self.toast = None;
            }
        }
        if let Some((_, t)) = &self.saved_note {
            if t.elapsed() > Duration::from_secs(8) {
                self.saved_note = None;
            }
        }
    }

    fn keys(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        let (space, left, right, up, down, f, esc) = ctx.input(|i| {
            (
                i.key_pressed(Key::Space),
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::F),
                i.key_pressed(Key::Escape),
            )
        });
        self.handle_keys(ctx, space, left, right, up, down, f, esc);
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_keys(
        &mut self,
        ctx: &egui::Context,
        space: bool,
        left: bool,
        right: bool,
        up: bool,
        down: bool,
        f: bool,
        esc: bool,
    ) {
        // The save dialog is modal: only Esc (cancel) works while it is open.
        if self.save_dialog.is_some() {
            if esc {
                self.save_dialog = None;
            }
            return;
        }
        // An open quality drop-down swallows hotkeys; Esc closes it.
        if self.quality_open || self.hero_q_open {
            if esc {
                self.quality_open = false;
                self.hero_q_open = false;
            }
            return;
        }
        if !self.has_video() {
            if esc && self.fullscreen {
                self.toggle_fullscreen(ctx);
            }
            return;
        }

        let Some(mpv) = &self.mpv else { return };

        if space {
            mpv.toggle_pause();
        }
        if left {
            mpv.seek_rel(-5.0);
        }
        if right {
            mpv.seek_rel(5.0);
        }
        if up || down {
            let cur = if up { 1.0 } else { -1.0 } * 5.0;
            let cur = mpv.playback.lock().map(|p| p.volume).unwrap_or(100.0) + cur;
            mpv.set_volume(cur);
        }
        if f {
            self.toggle_fullscreen(ctx);
        }
        if esc && self.fullscreen {
            self.toggle_fullscreen(ctx);
        }
    }

    // --------------------------------------------------------------------- ui

    fn frame(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // A minimised window stops painting; do not lay anything out or touch
        // the embedded video surface until it is restored, otherwise mpv gets
        // bogus tiny/hidden window states and the playback glitches.
        if ctx.input(|i| i.viewport().minimized.unwrap_or(false)) {
            ctx.request_repaint_after(Duration::from_millis(200));
            return;
        }
        self.tick(ctx);
        self.keys(ctx);

        let scr = ctx.screen_rect();
        let stats_open = self.stats_open && !self.fullscreen;
        let queue_open = self.queue_open && !self.fullscreen;
        let has_video = self.has_video();
        let video_picture = has_video && !self.audio_only;
        let chrome_h = if self.fullscreen { 0.0 } else { TITLE_H };
        let bot_h = if !self.fullscreen && has_video { BOT_H } else { 0.0 };
        let body_h = (scr.height() - chrome_h - bot_h).max(80.0);

        if !self.fullscreen {
            // custom frameless title bar (native window decorations are off)
            egui::TopBottomPanel::top("title-bar")
                .exact_height(TITLE_H)
                .frame(panel_frame())
                .show(ctx, |ui| self.title_bar(ui));

            // the player bar only exists while a video is open
            if has_video {
                egui::TopBottomPanel::bottom("bottom-bar")
                    .exact_height(BOT_H)
                    .frame(panel_frame())
                    .show(ctx, |ui| self.bottom_bar(ui));
            }
        }

        // The dithered background is always painted across the whole body, so
        // opening a drawer never squishes or moves it; drawers are opaque
        // overlays drawn later (see below). Only the foreground content (hero
        // or video) is laid out in the part not covered by an open drawer.
        egui::CentralPanel::default()
            .frame(panel_frame())
            .show(ctx, |ui| {
                let full = ui.max_rect();
                let mut vis = full;
                if !self.fullscreen {
                    if stats_open {
                        vis.min.x += STATS_W;
                    } else if video_picture {
                        // slim rail for the drawer tab; stays black (no background)
                        vis.min.x += RAIL;
                    }
                    if queue_open {
                        vis.max.x -= QUEUE_W;
                    } else if video_picture {
                        vis.max.x -= RAIL;
                    }
                }
                self.body(ui, full, vis);
            });

        // ---- overlay drawers (drawn on top of the body, never reflowing it)
        self.stats_rect = Rect::NOTHING;
        self.queue_rect = Rect::NOTHING;
        if stats_open {
            let resp = egui::Area::new(egui::Id::new("stats-drawer"))
                .order(egui::Order::Foreground)
                .anchor(Align2::LEFT_TOP, Vec2::new(0.0, chrome_h))
                .movable(false)
                .show(ctx, |ui| self.stats_panel(ui, &scr, body_h, has_video));
            self.stats_rect = resp.response.rect;
        }
        if queue_open {
            let resp = egui::Area::new(egui::Id::new("queue-drawer"))
                .order(egui::Order::Foreground)
                .anchor(Align2::RIGHT_TOP, Vec2::new(0.0, chrome_h))
                .movable(false)
                .show(ctx, |ui| self.queue_panel(ui, body_h));
            self.queue_rect = resp.response.rect;
        }

        // ---- slim drawer tabs on both edges (hidden in fullscreen)
        if !self.fullscreen {
            let ltab = egui::Area::new(egui::Id::new("stats-tab"))
                .order(egui::Order::Foreground)
                .anchor(Align2::LEFT_CENTER, Vec2::new(5.0, 0.0))
                .show(ctx, |ui| {
                    drawer_tab(ui, if self.stats_open { "<" } else { ">" }, self.stats_open)
                });
            self.stats_tab_rect = ltab.response.rect;

            let rtab = egui::Area::new(egui::Id::new("queue-tab"))
                .order(egui::Order::Foreground)
                .anchor(Align2::RIGHT_CENTER, Vec2::new(-5.0, 0.0))
                .show(ctx, |ui| {
                    drawer_tab(ui, if self.queue_open { ">" } else { "<" }, self.queue_open)
                });
            self.queue_tab_rect = rtab.response.rect;

            let lclick = ltab.inner.clicked();
            let rclick = rtab.inner.clicked();
            // Both drawers can be open (and pinned) at the same time.
            if lclick {
                self.stats_open = !self.stats_open;
            }
            if rclick {
                self.queue_open = !self.queue_open;
            }
            // Unpinned drawers behave like drop-downs: a click outside closes them.
            if self.save_dialog.is_none() && ctx.input(|i| i.pointer.any_click()) {
                if let Some(pos) = ctx.input(|i| i.pointer.interact_pos()) {
                    if self.queue_open
                        && !self.queue_pinned
                        && !self.queue_rect.contains(pos)
                        && !self.queue_tab_rect.contains(pos)
                        && !lclick
                    {
                        self.queue_open = false;
                    }
                    if self.stats_open
                        && !self.stats_pinned
                        && !self.stats_rect.contains(pos)
                        && !self.stats_tab_rect.contains(pos)
                        && !rclick
                    {
                        self.stats_open = false;
                    }
                }
            }
        }

        // save dialog modal (drawn in-window above the video surface)
        if self.save_dialog.is_some() {
            self.save_modal(ctx);
        }

        // frameless window chrome: resize handles at the edges + 1px outline
        if !self.fullscreen {
            self.window_chrome(ctx, &scr);
        }

        // glue mpv's embedded window to the video rectangle; egui popups and the
        // save dialog live in our own window, so the native video child window
        // has to step aside while they are open - otherwise it would cover them.
        if let Some(e) = &self.embed {
            if let Some(r) = self.video_rect {
                let ppp = ctx.pixels_per_point();
                let origin = ctx.screen_rect().min;
                let x = ((r.left() - origin.x) * ppp).round() as i32;
                let y = ((r.top() - origin.y) * ppp).round() as i32;
                let w = (r.width() * ppp).round() as i32;
                let h = (r.height() * ppp).round() as i32;
                e.set_rect(x, y, w, h);
            }
            let popup_open = ctx.memory(|m| m.any_popup_open()) || self.quality_open;
            let overlay = popup_open || self.save_dialog.is_some();
            e.set_visible(
                self.phase == Phase::Playing
                    && self.video_rect.is_some()
                    && !overlay
                    && !self.audio_only,
            );
        }

        let wait = if self.download.is_some() {
            80
        } else if self.has_video() {
            100
        } else {
            45
        };
        ctx.request_repaint_after(Duration::from_millis(wait));
    }

    /// Thin frameless title bar in the app style (the native Windows title
    /// bar is disabled). Dragging moves the window, double-click maximizes,
    /// the square icon chips minimise / maximize / close it.
    fn title_bar(&mut self, ui: &mut Ui) {
        let r = ui.max_rect();
        let p = ui.painter().clone();
        p.rect_filled(
            Rect::from_min_max(egui::pos2(r.left(), r.bottom() - 1.0), r.max),
            0.0,
            theme::LINE,
        );
        let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));

        let b = 18.0_f32;
        let gap = 3.0_f32;
        let pad = 5.0_f32;
        let y = r.center().y - b * 0.5 + 0.5;
        let close = Rect::from_min_size(egui::pos2(r.right() - pad - b, y), Vec2::splat(b));
        let maxi = Rect::from_min_size(egui::pos2(close.left() - gap - b, y), Vec2::splat(b));
        let mini = Rect::from_min_size(egui::pos2(maxi.left() - gap - b, y), Vec2::splat(b));
        let resp_close = win_chip(ui, close, "close", ui.id().with("win-close"));
        let resp_max = win_chip(
            ui,
            maxi,
            if maximized { "restore" } else { "max" },
            ui.id().with("win-max"),
        );
        let resp_min = win_chip(ui, mini, "min", ui.id().with("win-min"));

        let ctx = ui.ctx().clone();
        if resp_min.clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        if resp_max.clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        }
        if resp_close.clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        // everything left of the buttons is the drag area
        let drag_rect = Rect::from_min_max(r.min, egui::pos2(mini.left() - 6.0, r.bottom() - 1.0));
        let drag = ui.interact(drag_rect, ui.id().with("title-drag"), Sense::click_and_drag());
        if drag.double_clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        } else if drag.drag_started() && !maximized {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        // title text
        let g1 = p.layout_no_wrap("yt-guest".to_string(), theme::mono(10.5), theme::FG);
        let w1 = g1.size().x;
        let g2 = p.layout_no_wrap(
            "  /  anonymous youtube viewer  /  by markusator".to_string(),
            theme::mono(10.5),
            theme::DIM,
        );
        let x = r.left() + 10.0;
        let ty = r.center().y - g1.size().y * 0.5 - 0.5;
        p.galley(egui::pos2(x, ty), g1, theme::FG);
        p.galley(egui::pos2(x + w1, ty), g2, theme::DIM);
    }

    /// Frameless window chrome: invisible resize handles along the edges and
    /// corners (native resize via `BeginResize`) plus a subtle 1px outline.
    fn window_chrome(&mut self, ctx: &egui::Context, scr: &Rect) {
        use egui::viewport::ResizeDirection as D;
        let scr = *scr;
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if !maximized {
            let p = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("window-outline"),
            ));
            theme::border(&p, scr.shrink(0.5), theme::LINE);
        }
        if maximized {
            return;
        }
        let t = 4.0_f32;
        let c = 10.0_f32;
        let zones: [(Rect, D); 8] = [
            (
                Rect::from_min_max(scr.min, egui::pos2(scr.max.x - c, scr.min.y + t)),
                D::North,
            ),
            (
                Rect::from_min_max(egui::pos2(scr.min.x + c, scr.max.y - t), scr.max),
                D::South,
            ),
            (
                Rect::from_min_max(
                    egui::pos2(scr.min.x, scr.min.y + c),
                    egui::pos2(scr.min.x + t, scr.max.y - c),
                ),
                D::West,
            ),
            (
                Rect::from_min_max(
                    egui::pos2(scr.max.x - t, scr.min.y + c),
                    egui::pos2(scr.max.x, scr.max.y - c),
                ),
                D::East,
            ),
            (Rect::from_min_size(scr.min, Vec2::splat(c)), D::NorthWest),
            (
                Rect::from_min_size(egui::pos2(scr.max.x - c, scr.min.y), Vec2::splat(c)),
                D::NorthEast,
            ),
            (
                Rect::from_min_size(egui::pos2(scr.min.x, scr.max.y - c), Vec2::splat(c)),
                D::SouthWest,
            ),
            (
                Rect::from_min_size(egui::pos2(scr.max.x - c, scr.max.y - c), Vec2::splat(c)),
                D::SouthEast,
            ),
        ];
        for (i, (rect, dir)) in zones.iter().enumerate() {
            let resp = egui::Area::new(egui::Id::new(("resize-zone", i)))
                .order(egui::Order::Foreground)
                .fixed_pos(rect.min)
                .movable(false)
                .fade_in(false)
                .show(ctx, |ui| {
                    let (_, resp) = ui.allocate_exact_size(rect.size(), Sense::click_and_drag());
                    if resp.hovered() || resp.dragged() {
                        ui.ctx().set_cursor_icon(match dir {
                            D::North | D::South => egui::CursorIcon::ResizeVertical,
                            D::East | D::West => egui::CursorIcon::ResizeHorizontal,
                            D::NorthEast | D::SouthWest => egui::CursorIcon::ResizeNeSw,
                            _ => egui::CursorIcon::ResizeNwSe,
                        });
                    }
                    resp
                });
            if resp.inner.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(*dir));
            }
        }
    }

    /// Floating player controls drawn directly over the body (no solid panel):
    /// link field + WATCH + AUDIO/VIDEO toggle on the first row, and plated
    /// `NOW PLAYING` / toast / guest labels on the second row.
    fn player_strip(&mut self, ui: &mut Ui, strip: Rect) {
        let w = strip.width();
        let field_w = (w - 12.0 - 8.0 - 76.0 - 8.0 - 62.0 - 12.0).max(110.0);
        let mut go = false;

        let title = self
            .mpv
            .as_ref()
            .and_then(|m| m.playback.lock().ok().map(|p| p.title.clone()))
            .filter(|t| !t.is_empty())
            .or_else(|| self.meta.as_ref().map(|m| m.title.clone()))
            .unwrap_or_else(|| self.current_url.clone().unwrap_or_default());
        let right_raw = match &self.toast {
            Some((msg, _)) => format!("! {}", msg),
            None => "GUEST / NO LOGIN / NO COOKIES".to_string(),
        };
        let rchars = (((w * 0.40) / 6.1) as usize).clamp(12, 34);
        let lchars = (((w - 76.0 - rchars as f32 * 6.1) / 6.4).floor() as usize).clamp(12, 110);
        let title_keep = lchars.saturating_sub(14).max(6);
        let left_txt = format!("NOW PLAYING  {}", truncate_chars(&title, title_keep));
        let right_txt = truncate_chars(&right_raw, rchars);
        let has_toast = self.toast.is_some();
        let audio_label = if self.audio_only { "VIDEO" } else { "AUDIO" };

        ui.scope_builder(
            UiBuilder::new()
                .max_rect(strip)
                .layout(Layout::top_down(Align::LEFT)),
            |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.add_space(12.0);
                    let resp = ui.add_sized(
                        [field_w, 26.0],
                        TextEdit::singleline(&mut self.url_input)
                            .font(theme::mono(12.5))
                            .hint_text("paste a youtube link...")
                            .margin(egui::Margin::symmetric(8, 5)),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        go = true;
                    }
                    if theme::button(ui, "WATCH", 76.0, 26.0, true).clicked() {
                        go = true;
                    }
                    if theme::button(ui, audio_label, 62.0, 26.0, true).clicked() {
                        self.toggle_audio_only();
                    }
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.add_space(12.0);
                    theme::label_plate(
                        ui,
                        &left_txt,
                        theme::mono(10.0),
                        theme::DIM,
                        lchars as f32 * 6.4 + 4.0,
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(12.0);
                        theme::label_plate(
                            ui,
                            &right_txt,
                            theme::mono(9.5),
                            if has_toast { theme::FG } else { theme::FAINT },
                            rchars as f32 * 6.1 + 4.0,
                        );
                    });
                });
            },
        );

        if go {
            self.start_watch(ui.ctx());
        }
    }

    /// Tiny plated `MAIN MENU` / `GUEST / NO LOGIN / NO COOKIES` labels in the
    /// top corners of the main screen (drawn straight over the background).
    fn hero_corners(&self, ui: &Ui, rect: Rect) {
        let p = ui.painter();
        let pad = Vec2::new(10.0, 5.0);
        let y = rect.top() + 8.0;

        let g_left = p.layout_no_wrap("MAIN MENU".to_string(), theme::mono(10.0), theme::DIM);
        let lrect = Rect::from_min_size(
            egui::pos2(rect.left() + 12.0, y),
            g_left.size() + pad * 2.0,
        );
        p.rect_filled(lrect, 0.0, theme::BG);
        p.galley(lrect.min + pad, g_left, theme::DIM);

        let g_right = p.layout_no_wrap(
            "GUEST / NO LOGIN / NO COOKIES".to_string(),
            theme::mono(9.5),
            theme::FAINT,
        );
        let rsize = g_right.size() + pad * 2.0;
        let rrect = Rect::from_min_size(
            egui::pos2(rect.right() - 12.0 - rsize.x, y),
            rsize,
        );
        p.rect_filled(rrect, 0.0, theme::BG);
        p.galley(rrect.min + pad, g_right, theme::FAINT);
    }

    fn bottom_bar(&mut self, ui: &mut Ui) {
        let r = ui.max_rect();
        ui.painter().rect_filled(
            Rect::from_min_max(r.min, egui::pos2(r.max.x, r.min.y + 1.0)),
            0.0,
            theme::LINE,
        );

        let dl_snap: Option<DlState> = self.dl.as_ref().and_then(|d| d.lock().ok().map(|s| s.clone()));

        // thin progress strip along the top edge of the bar
        if let Some(s) = &dl_snap {
            if s.running {
                let w = r.width() * (s.pct.clamp(0.0, 100.0) / 100.0);
                ui.painter().rect_filled(
                    Rect::from_min_size(r.min, Vec2::new(w, 2.0)),
                    0.0,
                    theme::FG,
                );
            }
        }

        let (paused, time, mpv_dur, volume) = match &self.mpv {
            Some(m) => match m.playback.lock() {
                Ok(p) => (p.paused, p.time, p.duration, p.volume),
                Err(_) => (true, 0.0, 0.0, 100.0),
            },
            None => (true, 0.0, 0.0, 100.0),
        };
        let dur = if mpv_dur > 0.0 {
            mpv_dur
        } else {
            self.meta.as_ref().map(|m| m.duration).unwrap_or(0.0)
        };
        let playing = self.has_video();

        ui.add_space(10.0);
        ui.horizontal_centered(|ui| {
            ui.add_space(14.0);
            ui.spacing_mut().item_spacing.x = 8.0;

            let play_label = if paused { "PLAY" } else { "PAUSE" };
            if theme::button(ui, play_label, 62.0, 26.0, playing).clicked() {
                if let Some(m) = &self.mpv {
                    m.toggle_pause();
                }
            }

            ui.label(
                RichText::new(format!("{} / {}", fmt_time(time), fmt_time(dur)))
                    .font(theme::mono(11.0))
                    .color(theme::DIM),
            );

            // --- volume: label + slider (UP/DOWN step by 5%) -------------------
            let mut vol = volume.clamp(0.0, 100.0);
            ui.label(
                RichText::new(format!("VOL {:>3.0}%", vol.round()))
                    .font(theme::mono(11.0))
                    .color(if playing { theme::DIM } else { theme::FAINT }),
            );
            if let Some(nv) = volume_slider(ui, &mut vol, 62.0, playing) {
                if let Some(m) = &self.mpv {
                    m.set_volume(nv);
                }
            }

            // --- download states replace the seek bar -------------------------
            if let Some(s) = &dl_snap {
                if s.running {
                    let avail = (ui.available_width() - 72.0).max(120.0);
                    let text = match s.stage.as_str() {
                        "merging" => "MERGING VIDEO + AUDIO ...".to_string(),
                        "post-processing" => "CONVERTING AUDIO ...".to_string(),
                        _ => format!(
                            "SAVING {:>5.1}%   {}   ETA {}",
                            s.pct,
                            if s.speed.is_empty() { "--" } else { &s.speed },
                            if s.eta.is_empty() { "--:--" } else { &s.eta }
                        ),
                    };
                    ui.allocate_ui_with_layout(
                        Vec2::new(avail, 26.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(text)
                                        .font(theme::mono(11.0))
                                        .color(theme::FG),
                                )
                                .truncate(),
                            );
                        },
                    );
                    if theme::button(ui, "STOP", 62.0, 26.0, true).clicked() {
                        self.cancel_download();
                    }
                    return;
                }

                let (text, ok) = match (&s.error, s.done) {
                    (Some(e), _) => (format!("! {}", truncate_chars(e, 80)), false),
                    (None, true) => {
                        let name = s
                            .file
                            .as_ref()
                            .and_then(|p| p.file_name())
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| "saved".to_string());
                        (format!("SAVED  {}", truncate_chars(&name, 70)), true)
                    }
                    _ => ("starting...".to_string(), false),
                };
                let avail = (ui.available_width() - 144.0).max(120.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(avail, 26.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(text)
                                    .font(theme::mono(11.0))
                                    .color(if ok { theme::FG } else { theme::DIM }),
                            )
                            .truncate(),
                        );
                    },
                );
                if ok && theme::button(ui, "OPEN", 62.0, 26.0, true).clicked() {
                    open_download(s.file.as_deref(), self.download.as_ref().map(|d| d.dir.as_path()));
                }
                if theme::button(ui, "X", 36.0, 26.0, true).clicked() {
                    self.dismiss_download();
                }
                return;
            }

            // --- seek bar ------------------------------------------------------
            let seek_w = (ui.available_width() - 84.0 - 62.0 - 62.0 - 40.0).max(60.0);
            if let Some(target) = seek_bar(ui, time, dur, seek_w) {
                if let Some(m) = &self.mpv {
                    m.seek_abs(target);
                }
            }

            // --- quality selector (square custom drop-down) ---------------------
            let selected = match self.quality {
                Some(h) => format!("{h}p"),
                None => "AUTO".to_string(),
            };
            let qbtn = theme::drop_button(ui, &selected, 76.0, 26.0, self.quality_open, playing);
            let qbtn_rect = qbtn.rect;
            if qbtn.clicked() {
                self.quality_open = !self.quality_open;
            }
            if self.quality_open {
                let mut items: Vec<(u32, String)> = vec![(0, "AUTO".to_string())];
                for h in &self.qualities {
                    items.push((*h, format!("{h}p")));
                }
                let sel = self.quality.unwrap_or(0);
                let height = theme::drop_menu_height(items.len());
                let scr = ui.ctx().screen_rect();
                let mut pos = egui::pos2(
                    (qbtn_rect.right() - 76.0).max(4.0),
                    (qbtn_rect.top() - height - 4.0).max(4.0),
                );
                if pos.y + height > scr.bottom() - 4.0 {
                    pos.y = (scr.bottom() - height - 4.0).max(4.0);
                }
                let (chosen, mrect) =
                    theme::drop_menu(ui.ctx(), "quality-menu", pos, 76.0, &items, sel);
                if let Some(v) = chosen {
                    self.quality_open = false;
                    let nq = if v == 0 { None } else { Some(v) };
                    if nq != self.quality {
                        self.quality = nq;
                        // in AUDIO mode the quality is only remembered for the video return
                        if playing && !self.audio_only {
                            self.reload();
                        }
                    }
                } else {
                    let esc = ui.input(|i| i.key_pressed(Key::Escape));
                    let click_out = ui.input(|i| i.pointer.any_click())
                        && ui
                            .input(|i| i.pointer.interact_pos())
                            .map(|p| !mrect.contains(p) && !qbtn_rect.contains(p))
                            .unwrap_or(false);
                    if esc || click_out {
                        self.quality_open = false;
                    }
                }
            }

            // --- save (opens the small download dialog) -------------------------
            let can_save = playing && self.tools.ytdlp.is_some();
            if theme::button(ui, "SAVE", 62.0, 26.0, can_save).clicked() {
                self.open_save_dialog();
            }

            // --- fullscreen -----------------------------------------------------
            let full_label = if self.fullscreen { "EXIT" } else { "FULL" };
            if theme::button(ui, full_label, 62.0, 26.0, playing).clicked() {
                self.toggle_fullscreen(ui.ctx());
            }
        });
    }

    fn body(&mut self, ui: &mut Ui, full: Rect, vis: Rect) {
        let strip_h = if self.has_video() && !self.fullscreen {
            PLAYER_STRIP_H
        } else {
            0.0
        };
        // area below the floating player controls strip
        let content = Rect::from_min_max(
            egui::pos2(vis.min.x, vis.min.y + strip_h),
            vis.max,
        );
        let strip = Rect::from_min_max(vis.min, egui::pos2(vis.max.x, vis.min.y + strip_h));

        if self.has_video() && self.audio_only {
            // AUDIO mode: no video surface at all - the animated main-screen
            // background fills the body, with a small "AUDIO ONLY" plate.
            self.dither.paint(ui, self.dt, full);
            self.video_rect = None;

            if strip_h > 0.0 {
                self.player_strip(ui, strip);
            }

            if !self.quality_open {
                let resp = ui.interact(content, ui.id().with("video-surface"), Sense::click());
                if resp.double_clicked() {
                    self.pending_click = None;
                    self.toggle_fullscreen(ui.ctx());
                } else if resp.clicked() {
                    self.pending_click = Some(Instant::now());
                }
            }

            self.audio_overlay(ui, content);

            if self.save_dialog.is_some() {
                ui.painter()
                    .rect_filled(full, 0.0, Color32::from_black_alpha(170));
            }
        } else if self.has_video() {
            // Video mode: the animated background only fills the video area;
            // the side rails stay solid black (no main-screen background
            // peeking out beside the video).
            self.dither.paint(ui, self.dt, content);
            self.video_rect = Some(content);

            if strip_h > 0.0 {
                self.player_strip(ui, strip);
            }

            if self.phase == Phase::Loading {
                let galley = ui.painter().layout_no_wrap(
                    "CONNECTING / BUFFERING".to_string(),
                    theme::mono(13.0),
                    theme::DIM,
                );
                let pad = Vec2::new(12.0, 6.0);
                let box_rect = Rect::from_center_size(content.center(), galley.size() + pad * 2.0);
                ui.painter().rect_filled(box_rect, 0.0, theme::BG);
                ui.painter().galley(box_rect.min + pad, galley, theme::DIM);
            }

            if !self.quality_open {
                let resp = ui.interact(content, ui.id().with("video-surface"), Sense::click());
                if resp.double_clicked() {
                    self.pending_click = None;
                    self.toggle_fullscreen(ui.ctx());
                } else if resp.clicked() {
                    self.pending_click = Some(Instant::now());
                }
            }

            // Dim scrim behind the save dialog (the video child window is
            // hidden while the dialog is open, so the dithered backdrop shows).
            if self.save_dialog.is_some() {
                ui.painter()
                    .rect_filled(full, 0.0, Color32::from_black_alpha(170));
            }
        } else {
            // Main screen: the background covers the full body, drawers are overlays.
            self.dither.paint(ui, self.dt, full);
            self.video_rect = None;
            self.hero(ui, vis);
        }
    }

    /// Centered caption shown while listening in AUDIO mode.
    fn audio_overlay(&mut self, ui: &mut Ui, vis: Rect) {
        let col_w = (vis.width() - 48.0).clamp(180.0, 560.0);
        let col = Rect::from_center_size(vis.center(), Vec2::new(col_w, 140.0));
        let title = self
            .mpv
            .as_ref()
            .and_then(|m| m.playback.lock().ok().map(|p| p.title.clone()))
            .filter(|t| !t.is_empty())
            .or_else(|| self.meta.as_ref().map(|m| m.title.clone()))
            .unwrap_or_else(|| "streaming audio".to_string());
        let loading = self.phase == Phase::Loading;
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(col)
                .layout(Layout::top_down(Align::Center)),
            |ui| {
                theme::label_plate(
                    ui,
                    "AUDIO ONLY",
                    theme::mono(if col_w < 320.0 { 20.0 } else { 30.0 }),
                    theme::C_AUDIO,
                    col_w - 16.0,
                );
                ui.add_space(2.0);
                theme::label_plate(
                    ui,
                    &truncate_chars(&title, 90),
                    theme::mono(12.0),
                    theme::FG,
                    col_w - 16.0,
                );
                ui.add_space(2.0);
                let hint = if loading {
                    "loading audio stream..."
                } else if self.fullscreen {
                    "press F or Esc to exit fullscreen"
                } else {
                    "press VIDEO in the top bar to bring the picture back"
                };
                theme::label_plate(ui, hint, theme::mono(10.5), theme::DIM, col_w - 16.0);
            },
        );
    }

    fn hero(&mut self, ui: &mut Ui, rect: Rect) {
        // plated `MAIN MENU` / `GUEST / NO LOGIN / NO COOKIES` in the corners,
        // floating directly over the background (no top panel)
        self.hero_corners(ui, rect);
        let rect = Rect::from_min_max(egui::pos2(rect.min.x, rect.min.y + 28.0), rect.max);
        let col_w = (rect.width() - 32.0).clamp(170.0, 760.0);
        let plate_w = col_w - 16.0;
        let narrow = col_w < 330.0;
        let tight = col_w < 250.0;
        // Centre the block in the space above the footer (clamped on small windows).
        let h_est = 280.0;
        let top = rect.top() + ((rect.height() - 62.0 - h_est) * 0.5).max(6.0);
        let col = Rect::from_min_size(
            egui::pos2(rect.center().x - col_w * 0.5, top),
            Vec2::new(col_w, h_est),
        );

        ui.scope_builder(
            UiBuilder::new()
                .max_rect(col)
                .layout(Layout::top_down(Align::Center)),
            |ui| {
                let title_size = if narrow { 28.0 } else { 56.0 };
                theme::label_plate(ui, "YT//GUEST", theme::mono(title_size), theme::FG, plate_w);
                ui.add_space(2.0);
                if !tight {
                    theme::label_plate(
                        ui,
                        "ANONYMOUS YOUTUBE VIEWER",
                        theme::mono(12.0),
                        theme::DIM,
                        plate_w,
                    );
                }
                ui.add_space(8.0);
                let (rr, _) = ui.allocate_exact_size(Vec2::new(440.0f32.min(col_w), 10.0), Sense::hover());
                theme::dither_rule(ui.painter(), rr, 7);
                ui.add_space(if tight { 8.0 } else { 16.0 });

                if let Some(e) = self.error.clone() {
                    theme::label_plate(
                        ui,
                        &format!("! {}", truncate_chars(&e, 160)),
                        theme::mono(12.0),
                        theme::FG,
                        plate_w,
                    );
                    ui.add_space(8.0);
                }

                let mut go = false;
                let q_label = match self.default_quality {
                    Some(h) => format!("{h}p"),
                    None => "BEST".to_string(),
                };
                let q_open = self.hero_q_open;
                let mut qbtn_clicked = false;
                let mut qbtn_rect = Rect::NOTHING;
                if narrow {
                    // very narrow visible area (e.g. both drawers open on a small window)
                    let field_w = (col_w - 10.0).max(110.0);
                    ui.vertical_centered(|ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        let resp = ui.add_sized(
                            [field_w, 34.0],
                            TextEdit::singleline(&mut self.url_input)
                                .font(theme::mono(13.0))
                                .hint_text("https://www.youtube.com/watch?v=...")
                                .margin(egui::Margin::symmetric(8, 7)),
                        );
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            go = true;
                        }
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if theme::button(ui, "WATCH ->", 92.0, 34.0, true).clicked() {
                                go = true;
                            }
                            let qb = theme::drop_button(ui, &q_label, 80.0, 34.0, q_open, true);
                            qbtn_rect = qb.rect;
                            qbtn_clicked = qb.clicked();
                        });
                    });
                } else {
                    let field_w = (col_w - 8.0 - 104.0 - 8.0 - 96.0).clamp(140.0, 560.0);
                    let total = field_w + 8.0 + 104.0 + 8.0 + 96.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.add_space(((col_w - total) * 0.5).max(0.0));
                        let resp = ui.add_sized(
                            [field_w, 38.0],
                            TextEdit::singleline(&mut self.url_input)
                                .font(theme::mono(14.0))
                                .hint_text("https://www.youtube.com/watch?v=...")
                                .margin(egui::Margin::symmetric(10, 9)),
                        );
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            go = true;
                        }
                        if theme::button(ui, "WATCH ->", 104.0, 38.0, true).clicked() {
                            go = true;
                        }
                        // default quality for newly opened videos
                        let qb = theme::drop_button(ui, &q_label, 96.0, 38.0, q_open, true);
                        qbtn_rect = qb.rect;
                        qbtn_clicked = qb.clicked();
                    });
                }
                if go {
                    self.start_watch(ui.ctx());
                }

                // hero default-quality drop-down (BEST or a resolution cap)
                if qbtn_clicked {
                    self.hero_q_open = !self.hero_q_open;
                }
                if self.hero_q_open && qbtn_rect != Rect::NOTHING {
                    let mut items: Vec<(u32, String)> = vec![(0, "BEST".to_string())];
                    for h in DEFAULT_HEIGHTS {
                        items.push((*h, format!("{h}p")));
                    }
                    let sel = self.default_quality.unwrap_or(0);
                    let menu_w = 96.0_f32;
                    let height = theme::drop_menu_height(items.len());
                    let scr = ui.ctx().screen_rect();
                    let mut pos = egui::pos2(
                        (qbtn_rect.right() - menu_w).max(4.0),
                        qbtn_rect.bottom() + 4.0,
                    );
                    if pos.y + height > scr.bottom() - 4.0 {
                        pos.y = (qbtn_rect.top() - height - 4.0).max(4.0);
                    }
                    let (chosen, mrect) =
                        theme::drop_menu(ui.ctx(), "hero-quality-menu", pos, menu_w, &items, sel);
                    if let Some(v) = chosen {
                        self.default_quality = if v == 0 { None } else { Some(v) };
                        self.hero_q_open = false;
                    } else {
                        let esc = ui.input(|i| i.key_pressed(Key::Escape));
                        let click_out = ui.input(|i| i.pointer.any_click())
                            && ui
                                .input(|i| i.pointer.interact_pos())
                                .map(|p| !mrect.contains(p) && !qbtn_rect.contains(p))
                                .unwrap_or(false);
                        if esc || click_out {
                            self.hero_q_open = false;
                        }
                    }
                }

                if !tight {
                    ui.add_space(12.0);
                    theme::label_plate(
                        ui,
                        "ENTER play   SPACE pause   <-/-> 5 seconds   UP/DOWN volume   F fullscreen",
                        theme::mono(11.0),
                        theme::DIM,
                        plate_w,
                    );
                }

                ui.add_space(10.0);
                // System check strip: green OK badges make it obvious at a glance
                // that everything the app needs is present and working.
                let t = &self.tools;
                let yt_ok = t.ytdlp.is_some();
                let mpv_ok = t.mpv.is_some();
                let ff_ok = t.ffmpeg.is_some();
                let dir_ok = self.save_dir_ok;
                let all_ok = yt_ok && mpv_ok && ff_ok && dir_ok && t.proxy.is_some();
                let missing_any = !t.missing().is_empty();
                let (px, pxc) = match &t.proxy {
                    Some(p) => (crate::proxy::short(p).to_string(), theme::OK),
                    None => ("DIRECT".to_string(), theme::WARN),
                };
                // YT-DLP badge: version + state of the (auto) updater
                let (yt_val, yt_col) = if !yt_ok {
                    (flag(false), theme::ERR)
                } else if self.ytdlp_updating {
                    ("UPDATING".to_string(), theme::WARN)
                } else {
                    match &self.ytdlp_version {
                        Some(v) => (format!("OK {v}"), theme::OK),
                        None => ("OK".to_string(), theme::OK),
                    }
                };
                let items: [(&str, String, Color32); 6] = [
                    (
                        "SYSTEM",
                        if all_ok { "READY".into() } else { "CHECK".into() },
                        if all_ok { theme::OK } else { theme::ERR },
                    ),
                    ("YT-DLP", yt_val, yt_col),
                    ("MPV", flag(mpv_ok), flag_color(mpv_ok)),
                    ("FFMPEG", flag(ff_ok), flag_color(ff_ok)),
                    ("PROXY", px, pxc),
                    ("SAVE DIR", flag(dir_ok), flag_color(dir_ok)),
                ];
                // the small square "refresh" chip right after YT-DLP starts a
                // manual update; it spins while an update is running
                let refresh_clicked = status_plate_btn(
                    ui,
                    &items,
                    plate_w,
                    "YT-DLP",
                    yt_ok,
                    self.ytdlp_updating,
                );
                if refresh_clicked {
                    self.start_ytdlp_update(ui.ctx(), false);
                }

                // transient note (manual update result, warnings, ...)
                if let Some((msg, _)) = &self.toast {
                    ui.add_space(6.0);
                    theme::label_plate(
                        ui,
                        &format!("> {}", truncate_chars(msg, 110)),
                        theme::mono(10.5),
                        theme::DIM,
                        plate_w,
                    );
                }

                if missing_any {
                    ui.add_space(6.0);
                    theme::label_plate(
                        ui,
                        "put mpv.exe and yt-dlp.exe into .\\bin  (or run scripts\\fetch-deps.ps1)",
                        theme::mono(11.0),
                        theme::DIM,
                        plate_w,
                    );
                }
            },
        );

        if !tight {
            self.hero_footer(ui, rect);
        }
    }

    /// Bottom-centre credit block on the main screen, two lines:
    /// `by markusator` and the GitHub link.
    fn hero_footer(&mut self, ui: &mut Ui, rect: Rect) {
        const LINK: &str = "https://github.com/mrksator";
        let font = theme::mono(11.0);
        let pad = Vec2::new(12.0, 6.0);
        let gap = 3.0;
        let p = ui.painter();
        let g_by = p.layout_no_wrap("by markusator".to_string(), font.clone(), theme::DIM);
        let g_plain = p.layout_no_wrap(LINK.to_string(), font.clone(), theme::DIM);
        let text_w = g_by.size().x.max(g_plain.size().x);
        let h1 = g_by.size().y;
        let h2 = g_plain.size().y;
        let plate_w = text_w + pad.x * 2.0;
        let plate_h = h1 + gap + h2 + pad.y * 2.0;
        let plate = Rect::from_min_size(
            egui::pos2(rect.center().x - plate_w * 0.5, rect.bottom() - 12.0 - plate_h),
            Vec2::new(plate_w, plate_h),
        );
        p.rect_filled(plate, 0.0, theme::BG);

        let by_pos = egui::pos2(rect.center().x - g_by.size().x * 0.5, plate.top() + pad.y);
        let link_pos = egui::pos2(
            rect.center().x - g_plain.size().x * 0.5,
            by_pos.y + h1 + gap,
        );
        let link_rect = Rect::from_min_size(link_pos, g_plain.size());
        let resp = ui.interact(
            link_rect.expand2(Vec2::new(4.0, 2.0)),
            ui.id().with("github-link"),
            Sense::click(),
        );
        let hovered = resp.hovered();
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            p.rect_filled(
                Rect::from_min_max(
                    egui::pos2(link_pos.x, link_pos.y + h2 - 1.0),
                    egui::pos2(link_pos.x + g_plain.size().x, link_pos.y + h2 + 1.0),
                ),
                0.0,
                theme::FG,
            );
        }
        p.galley(by_pos, g_by, theme::DIM);
        if hovered {
            let g_link = p.layout_no_wrap(LINK.to_string(), font, theme::FG);
            p.galley(link_pos, g_link, theme::FG);
        } else {
            p.galley(link_pos, g_plain, theme::DIM);
        }
        if resp.clicked() {
            open_url(LINK);
        }
    }

    // ----------------------------------------------------------------- queue ui

    /// Right-hand queue drawer. Drawn as an overlay Area so the background
    /// behind it is not re-laid out; `body_h` is the height of the body area.
    fn queue_panel(&mut self, ui: &mut Ui, body_h: f32) {
        // Opaque drawer surface; also swallows clicks so they never reach the
        // video surface underneath.
        let (rect, _bg) = ui.allocate_exact_size(Vec2::new(QUEUE_W, body_h), Sense::click_and_drag());
        let p = ui.painter();
        p.rect_filled(rect, 0.0, theme::BG);
        p.rect_filled(
            Rect::from_min_max(rect.min, egui::pos2(rect.min.x + 1.0, rect.max.y)),
            0.0,
            theme::LINE,
        );

        // keep the outer 28 pt free for the queue tab (the drawer handle)
        let content = Rect::from_min_max(
            egui::pos2(rect.min.x + 12.0, rect.min.y + 10.0),
            egui::pos2(rect.max.x - 28.0, rect.max.y - 10.0),
        );
        let entries = self.queue_entries();
        let n = entries.len();
        let mut pin_clicked = false;
        let mut close_clicked = false;
        let mut play_clicked = false;

        ui.scope_builder(
            UiBuilder::new()
                .max_rect(content)
                .layout(Layout::top_down(Align::LEFT)),
            |ui| {
                ui.set_width(content.width());
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("QUEUE")
                            .font(theme::mono(14.0))
                            .color(theme::FG),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::chip(ui, "X", 26.0, 24.0, false, true).clicked() {
                            close_clicked = true;
                        }
                        let pin_label = if self.queue_pinned { "PINNED" } else { "PIN" };
                        let pin_w = if self.queue_pinned { 64.0 } else { 44.0 };
                        if theme::chip(ui, pin_label, pin_w, 24.0, self.queue_pinned, true).clicked()
                        {
                            pin_clicked = true;
                        }
                    });
                });
                ui.label(
                    RichText::new(QUEUE_HINT)
                        .font(theme::mono(10.5))
                        .color(theme::DIM),
                );

                let edit_h = (content.height() - 96.0).max(80.0);
                ui.add_sized(
                    [content.width(), edit_h],
                    TextEdit::multiline(&mut self.queue_text)
                        .font(theme::mono(12.0))
                        .hint_text("https://www.youtube.com/watch?v=...\nhttps://youtu.be/...")
                        .margin(egui::Margin::symmetric(8, 8)),
                );

                ui.horizontal(|ui| {
                    let count = format!("{n} {}", if n == 1 { "LINK" } else { "LINKS" });
                    ui.label(
                        RichText::new(count)
                            .font(theme::mono(10.5))
                            .color(theme::DIM),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let label = if self.has_video() { "NEXT" } else { "PLAY" };
                        if theme::button(ui, label, 62.0, 26.0, n > 0 || self.has_video()).clicked()
                        {
                            play_clicked = true;
                        }
                    });
                });
            },
        );

        if pin_clicked {
            self.queue_pinned = !self.queue_pinned;
        }
        if close_clicked {
            self.queue_open = false;
        }
        if play_clicked {
            let ctx = ui.ctx().clone();
            self.queue_play(&ctx);
        }
    }

    // ---------------------------------------------------------------- stats ui

    /// Left-hand "geek stats" drawer: a 1 Hz multi-line bitrate chart plus a
    /// compact list of technical readings and OK / FAILED checks.
    fn stats_panel(&mut self, ui: &mut Ui, scr: &Rect, body_h: f32, has_video: bool) {
        let (rect, _bg) = ui.allocate_exact_size(Vec2::new(STATS_W, body_h), Sense::click_and_drag());
        let p = ui.painter();
        p.rect_filled(rect, 0.0, theme::BG);
        p.rect_filled(
            Rect::from_min_max(egui::pos2(rect.max.x - 1.0, rect.min.y), rect.max),
            0.0,
            theme::LINE,
        );

        // the left tab lives in the outer 28 pt, so content starts right of it
        let content = Rect::from_min_max(
            egui::pos2(rect.min.x + 30.0, rect.min.y + 10.0),
            egui::pos2(rect.max.x - 12.0, rect.max.y - 10.0),
        );

        // snapshot everything the panel needs (keeps the ui closure borrow-free)
        let pb = self
            .mpv
            .as_ref()
            .and_then(|m| m.playback.lock().ok().map(|p| p.clone()))
            .unwrap_or_default();
        let samples = self.stats_samples.clone();
        let yt_ok = self.tools.ytdlp.is_some();
        let mpv_ok = self.tools.mpv.is_some();
        let ff_ok = self.tools.ffmpeg.is_some();
        let proxy = self.tools.proxy.clone();
        let error = self.error.clone();
        let loading = self.phase == Phase::Loading;
        let dl = self
            .dl
            .as_ref()
            .and_then(|d| d.lock().ok().map(|s| s.clone()));
        let queue_n = self.queue_entries().len();
        let queue_pos = self.queue_pos;
        let pinned = self.stats_pinned;

        let mut pin_clicked = false;
        let mut close_clicked = false;

        ui.scope_builder(
            UiBuilder::new()
                .max_rect(content)
                .layout(Layout::top_down(Align::LEFT)),
            |ui| {
                ui.set_width(content.width());
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("STATS")
                            .font(theme::mono(14.0))
                            .color(theme::FG),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::chip(ui, "X", 26.0, 24.0, false, true).clicked() {
                            close_clicked = true;
                        }
                        let pin_label = if pinned { "PINNED" } else { "PIN" };
                        let pin_w = if pinned { 64.0 } else { 44.0 };
                        if theme::chip(ui, pin_label, pin_w, 24.0, pinned, true).clicked() {
                            pin_clicked = true;
                        }
                    });
                });

                let w = content.width();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(w);
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);

                        ui.label(
                            RichText::new("STREAM BITRATE  kbps  -  last 60 s")
                                .font(theme::mono(10.0))
                                .color(theme::DIM),
                        );
                        bitrate_chart(ui, &samples, w, 104.0);

                        let last = samples.back().copied().unwrap_or([0.0; 3]);
                        legend_row(ui, w, "VIDEO BITRATE", &format!("{:.0} kbps", last[0]), theme::C_VIDEO);
                        legend_row(ui, w, "AUDIO BITRATE", &format!("{:.0} kbps", last[1]), theme::C_AUDIO);
                        legend_row(ui, w, "NETWORK SPEED", &format!("{:.0} kbps", last[2]), theme::C_NET);

                        ui.add_space(2.0);
                        ui.label(
                            RichText::new("CHECKS & STREAM INFO")
                                .font(theme::mono(10.0))
                                .color(theme::DIM),
                        );

                        // 1. overall status
                        let (sv, sc) = if !has_video && error.is_some() {
                            ("FAILED", theme::ERR)
                        } else if has_video && !loading {
                            if pb.buffering {
                                ("BUFFERING", theme::WARN)
                            } else {
                                ("OK", theme::OK)
                            }
                        } else if has_video {
                            ("LOADING", theme::WARN)
                        } else {
                            ("IDLE", theme::DIM)
                        };
                        stat_row(ui, w, "STATUS", &[(sv, sc)]);

                        // 2. stream resolution / fps
                        let stream = if pb.loaded && pb.width > 0 {
                            format!("{}x{}  {:.0} fps", pb.width, pb.height, pb.fps)
                        } else {
                            "-".to_string()
                        };
                        stat_row(ui, w, "STREAM", &[(&stream, if pb.loaded { theme::FG } else { theme::DIM })]);

                        // 3. codecs
                        let codecs = if pb.vcodec.is_empty() && pb.acodec.is_empty() {
                            "-".to_string()
                        } else {
                            format!("{} / {}", codec_short(&pb.vcodec), codec_short(&pb.acodec))
                        };
                        stat_row(ui, w, "CODECS", &[(&codecs, if pb.loaded { theme::FG } else { theme::DIM })]);

                        // 4. hardware decoding
                        let hw = pb.hwdec.trim();
                        let (dec, decc) = if hw.is_empty() {
                            ("-".to_string(), theme::DIM)
                        } else if hw.eq_ignore_ascii_case("no") {
                            ("software".to_string(), theme::WARN)
                        } else {
                            (hw.to_string(), theme::OK)
                        };
                        stat_row(ui, w, "DECODE", &[(&dec, decc)]);

                        // 5. cache / buffer
                        let (buf, bufc) = if pb.loaded {
                            (
                                format!("{:.0}%  buffer {:.1} s", pb.cache_pct, pb.cache_dur),
                                if pb.buffering {
                                    theme::ERR
                                } else if pb.cache_pct >= 90.0 {
                                    theme::OK
                                } else {
                                    theme::WARN
                                },
                            )
                        } else {
                            ("-".to_string(), theme::DIM)
                        };
                        stat_row(ui, w, "BUFFER", &[(&buf, bufc)]);

                        // 6. dropped frames
                        let drops = pb.drop_frame + pb.drop_dec;
                        let (dv, dc) = if !pb.loaded {
                            ("-".to_string(), theme::DIM)
                        } else {
                            (
                                format!("{drops} frames"),
                                if drops == 0 {
                                    theme::OK
                                } else if drops < 10 {
                                    theme::WARN
                                } else {
                                    theme::ERR
                                },
                            )
                        };
                        stat_row(ui, w, "DROPPED", &[(dv, dc)]);

                        // 7. current network speed
                        let net = format!("{:.2} Mbps", pb.net_bps * 8.0 / 1_000_000.0);
                        stat_row(ui, w, "NETWORK", &[(&net, if has_video { theme::C_NET } else { theme::DIM })]);

                        // 8. tools check
                        let mut tools_parts: Vec<(String, Color32)> = Vec::new();
                        for (i, (name, ok)) in
                            [("MPV", mpv_ok), ("YT-DLP", yt_ok), ("FFMPEG", ff_ok)]
                                .into_iter()
                                .enumerate()
                        {
                            if i > 0 {
                                tools_parts.push((" ".to_string(), theme::DIM));
                            }
                            tools_parts.push((format!("{name} "), theme::DIM));
                            tools_parts.push((flag(ok).to_string(), flag_color(ok)));
                        }
                        stat_row(ui, w, "TOOLS", &tools_parts);

                        // 9. proxy
                        let (pv, pc) = match &proxy {
                            Some(p) => (crate::proxy::short(p).to_string(), theme::OK),
                            None => ("DIRECT".to_string(), theme::WARN),
                        };
                        stat_row(ui, w, "PROXY", &[(&pv, pc)]);

                        // 10. download
                        let (dlv, dlc) = match &dl {
                            Some(s) if s.running => {
                                let t = match s.stage.as_str() {
                                    "merging" => "MERGING".to_string(),
                                    "post-processing" => "CONVERTING".to_string(),
                                    _ => format!("SAVING {:.0}%", s.pct),
                                };
                                (t, theme::C_NET)
                            }
                            Some(s) if s.error.is_some() => ("FAILED".to_string(), theme::ERR),
                            Some(s) if s.done => ("DONE".to_string(), theme::OK),
                            Some(_) => ("STARTING".to_string(), theme::WARN),
                            None => ("IDLE".to_string(), theme::DIM),
                        };
                        stat_row(ui, w, "DOWNLOAD", &[(&dlv, dlc)]);

                        // 11. queue
                        let qv = if queue_n == 0 {
                            "empty".to_string()
                        } else {
                            match queue_pos {
                                Some(i) if i < queue_n => format!("{queue_n} links  #{}/{}", i + 1, queue_n),
                                _ => format!("{queue_n} links"),
                            }
                        };
                        stat_row(ui, w, "QUEUE", &[(&qv, if queue_n > 0 { theme::FG } else { theme::DIM })]);
                    });
            },
        );

        let _ = scr;
        if pin_clicked {
            self.stats_pinned = !self.stats_pinned;
        }
        if close_clicked {
            self.stats_open = false;
        }
    }

    // ---------------------------------------------------------- save dialog ui

    fn save_modal(&mut self, ctx: &egui::Context) {
        let Some(mut dlg) = self.save_dialog.take() else { return };
        let qualities = self.qualities.clone();
        let has_ffmpeg = self.tools.ffmpeg.is_some();
        let mut action = 0u8; // 0 none, 1 cancel, 2 change dir, 3 save

        egui::Area::new(egui::Id::new("save-dialog"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .movable(false)
            .fade_in(false)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(theme::BG)
                    .stroke(egui::Stroke::new(1.0_f32, theme::LINE))
                    .inner_margin(egui::Margin::same(18))
                    .show(ui, |ui| {
                        ui.set_width(430.0);
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);

                        // header
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("SAVE")
                                    .font(theme::mono(16.0))
                                    .color(theme::FG),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if theme::chip(ui, "X", 26.0, 24.0, false, true).clicked() {
                                    action = 1;
                                }
                            });
                        });

                        // mode tabs
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if theme::chip(
                                ui,
                                "VIDEO + AUDIO",
                                130.0,
                                28.0,
                                dlg.kind == SaveKind::Video,
                                true,
                            )
                            .clicked()
                            {
                                dlg.kind = SaveKind::Video;
                            }
                            if theme::chip(
                                ui,
                                "AUDIO ONLY",
                                112.0,
                                28.0,
                                dlg.kind == SaveKind::Audio,
                                true,
                            )
                            .clicked()
                            {
                                dlg.kind = SaveKind::Audio;
                            }
                        });

                        ui.add_space(4.0);
                        match dlg.kind {
                            SaveKind::Video => {
                                ui.label(
                                    RichText::new("QUALITY")
                                        .font(theme::mono(10.5))
                                        .color(theme::DIM),
                                );
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                                    if theme::chip(ui, "BEST", 64.0, 28.0, dlg.video_q.is_none(), true)
                                        .clicked()
                                    {
                                        dlg.video_q = None;
                                    }
                                    for h in &qualities {
                                        if theme::chip(
                                            ui,
                                            &format!("{h}p"),
                                            64.0,
                                            28.0,
                                            dlg.video_q == Some(*h),
                                            true,
                                        )
                                        .clicked()
                                        {
                                            dlg.video_q = Some(*h);
                                        }
                                    }
                                });
                                if qualities.is_empty() {
                                    ui.label(
                                        RichText::new("formats are still loading - BEST will be used")
                                            .font(theme::mono(10.0))
                                            .color(theme::DIM),
                                    );
                                }
                                if !has_ffmpeg {
                                    ui.label(
                                        RichText::new("ffmpeg not found: only a single ready-made stream can be saved")
                                            .font(theme::mono(10.0))
                                            .color(theme::DIM),
                                    );
                                }
                            }
                            SaveKind::Audio => {
                                ui.label(
                                    RichText::new("AUDIO QUALITY (MP3)")
                                        .font(theme::mono(10.5))
                                        .color(theme::DIM),
                                );
                                if has_ffmpeg {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        for k in ytdlp::AUDIO_BITRATES {
                                            if theme::chip(
                                                ui,
                                                &format!("{k} kbps"),
                                                88.0,
                                                28.0,
                                                dlg.audio_kbps == *k,
                                                true,
                                            )
                                            .clicked()
                                            {
                                                dlg.audio_kbps = *k;
                                            }
                                        }
                                    });
                                } else {
                                    ui.label(
                                        RichText::new("ffmpeg not found: the original audio stream will be saved (no MP3 conversion)")
                                            .font(theme::mono(10.0))
                                            .color(theme::DIM),
                                    );
                                }
                            }
                        }

                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("SAVE TO")
                                .font(theme::mono(10.5))
                                .color(theme::DIM),
                        );
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let w = 430.0 - 96.0 - 8.0;
                            let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 30.0), Sense::hover());
                            let p = ui.painter();
                            p.rect_filled(rect, 0.0, theme::FIELD);
                            theme::border(p, rect, theme::LINE);
                            let shown = truncate_left(&dlg.dir.to_string_lossy(), 44);
                            p.text(
                                egui::pos2(rect.left() + 8.0, rect.center().y),
                                Align2::LEFT_CENTER,
                                shown,
                                theme::mono(11.0),
                                theme::DIM,
                            );
                            if theme::button(ui, "CHANGE...", 88.0, 30.0, true).clicked() {
                                action = 2;
                            }
                        });

                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if theme::button(ui, "SAVE", 84.0, 30.0, true).clicked() {
                                    action = 3;
                                }
                                if theme::button(ui, "CANCEL", 84.0, 30.0, true).clicked() {
                                    action = 1;
                                }
                            });
                        });
                    });
            });

        match action {
            1 => self.save_dialog = None,
            2 => {
                if let Some(d) = pick_folder(&dlg.dir) {
                    dlg.dir = d;
                    self.save_dir_ok = dir_writable(&dlg.dir);
                }
                self.save_dialog = Some(dlg);
                ctx.request_repaint();
            }
            3 => {
                self.save_dialog = Some(dlg);
                self.start_download_from_dialog();
            }
            _ => self.save_dialog = Some(dlg),
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.frame(ctx, frame);
    }
}

// ------------------------------------------------------------------ helpers

fn panel_frame() -> egui::Frame {
    egui::Frame::default().fill(theme::BG)
}

fn flag(ok: bool) -> String {
    if ok { "OK".to_string() } else { "MISSING".to_string() }
}

fn flag_color(ok: bool) -> Color32 {
    if ok { theme::OK } else { theme::ERR }
}

/// Can we create and write into this directory? (Creates it if needed.)
fn dir_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".yt-guest-write-test");
    match std::fs::write(&probe, b"ok") {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Compact codec name from mpv's `video-codec` / `audio-codec` strings.
fn codec_short(s: &str) -> String {
    let t = s.trim();
    if t.is_empty() {
        return "-".to_string();
    }
    // e.g. "vp9 (Hardware Decoder)" -> "vp9", "av1" stays "av1"
    let first = t.split_whitespace().next().unwrap_or(t);
    let first = first.trim_end_matches(',');
    if first.len() > 14 {
        first.chars().take(13).collect::<String>() + "~"
    } else {
        first.to_string()
    }
}

/// One black plate with a row of `NAME value` badges in different colours
/// (the system check strip on the main screen). Items wrap onto new lines at
/// `max_w`. When `show_btn` is true, a small square refresh chip is drawn right
/// after the item named `btn_after`; returns true when that chip was clicked.
fn status_plate_btn(
    ui: &mut Ui,
    items: &[(&str, String, Color32)],
    max_w: f32,
    btn_after: &str,
    show_btn: bool,
    spinning: bool,
) -> bool {
    let font = theme::mono(10.5);
    let pad = Vec2::new(12.0, 6.0);
    let gap = 14.0_f32;
    let icon = 16.0_f32;
    let icon_gap = 5.0_f32;

    struct It {
        name: std::sync::Arc<egui::Galley>,
        val: std::sync::Arc<egui::Galley>,
        color: Color32,
        w: f32,
        btn: bool,
    }

    let mut measured: Vec<It> = Vec::new();
    {
        let p = ui.painter();
        for (name, value, color) in items {
            let g_name = p.layout_no_wrap(format!("{name} "), font.clone(), theme::DIM);
            let g_val = p.layout_no_wrap(value.clone(), font.clone(), *color);
            let btn = show_btn && *name == btn_after;
            let mut w = g_name.size().x + g_val.size().x;
            if btn {
                w += icon_gap + icon;
            }
            measured.push(It {
                name: g_name,
                val: g_val,
                color: *color,
                w,
                btn,
            });
        }
    }

    // greedy wrapping on item boundaries
    let mut lines: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut cw = 0.0_f32;
    for (i, it) in measured.iter().enumerate() {
        let add = if cur.is_empty() { it.w } else { gap + it.w };
        if !cur.is_empty() && cw + add > max_w {
            lines.push(std::mem::take(&mut cur));
            cur.push(i);
            cw = it.w;
        } else {
            cur.push(i);
            cw += add;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }

    let line_h = measured
        .iter()
        .map(|it| it.name.size().y.max(it.val.size().y).max(icon))
        .fold(0.0_f32, f32::max);
    let line_gap = 4.0_f32;
    let mut max_line_w = 0.0_f32;
    for line in &lines {
        let mut w = 0.0_f32;
        for (k, &idx) in line.iter().enumerate() {
            if k > 0 {
                w += gap;
            }
            w += measured[idx].w;
        }
        max_line_w = max_line_w.max(w);
    }
    let plate_w = max_line_w + pad.x * 2.0;
    let plate_h = lines.len() as f32 * line_h
        + lines.len().saturating_sub(1) as f32 * line_gap
        + pad.y * 2.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(plate_w, plate_h), Sense::hover());

    let mut btn_rect = Rect::NOTHING;
    {
        let p = ui.painter();
        p.rect_filled(rect, 0.0, theme::BG);
        theme::border(p, rect, theme::LINE);
        for (li, line) in lines.iter().enumerate() {
            let y = rect.top() + pad.y + li as f32 * (line_h + line_gap);
            let mut x = rect.left() + pad.x;
            for (k, &idx) in line.iter().enumerate() {
                let it = &measured[idx];
                if k > 0 {
                    x += gap;
                }
                let ty = y + (line_h - it.name.size().y) * 0.5;
                p.galley(egui::pos2(x, ty), it.name.clone(), theme::DIM);
                let nx = x + it.name.size().x;
                let vy = y + (line_h - it.val.size().y) * 0.5;
                p.galley(egui::pos2(nx, vy), it.val.clone(), it.color);
                let vend = nx + it.val.size().x;
                if it.btn {
                    btn_rect = Rect::from_min_size(
                        egui::pos2(vend + icon_gap, y + (line_h - icon) * 0.5),
                        Vec2::splat(icon),
                    );
                }
                x += it.w;
            }
        }
    }

    if btn_rect != Rect::NOTHING {
        let resp = ui.interact(btn_rect, ui.id().with("ytdlp-update"), Sense::click());
        let hovered = resp.hovered() && !spinning;
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let p = ui.painter();
        p.rect_filled(
            btn_rect,
            0.0,
            if hovered {
                theme::FG
            } else {
                Color32::from_rgb(15, 15, 15)
            },
        );
        theme::border(p, btn_rect, if hovered { theme::FG } else { theme::LINE });
        let col = if spinning {
            theme::WARN
        } else if hovered {
            theme::BG
        } else {
            theme::FG
        };
        let spin = if spinning {
            ui.input(|i| i.time as f32) * 5.0
        } else {
            0.0
        };
        refresh_icon(p, btn_rect.center(), col, spin);
        if hovered && resp.clicked() {
            return true;
        }
    }
    false
}

/// Two curved arrows forming a "refresh" symbol, optionally rotated by `rot`.
fn refresh_icon(p: &egui::Painter, c: egui::Pos2, color: Color32, rot: f32) {
    let r = 4.1_f32;
    let stroke = egui::Stroke::new(1.3_f32, color);
    let pi = std::f32::consts::PI;
    for k in 0..2 {
        let a0 = rot + k as f32 * pi;
        let a1 = a0 + 2.35_f32;
        let mut pts = Vec::with_capacity(8);
        for i in 0..=7 {
            let a = a0 + (a1 - a0) * i as f32 / 7.0;
            pts.push(egui::pos2(c.x + r * a.cos(), c.y + r * a.sin()));
        }
        let tip = egui::pos2(c.x + r * a1.cos(), c.y + r * a1.sin());
        let tx = -a1.sin();
        let ty = a1.cos();
        let rx = a1.cos();
        let ry = a1.sin();
        let h = 2.6_f32;
        let h1 = egui::pos2(
            tip.x - tx * h + rx * h * 0.6,
            tip.y - ty * h + ry * h * 0.6,
        );
        let h2 = egui::pos2(
            tip.x - tx * h - rx * h * 0.6,
            tip.y - ty * h - ry * h * 0.6,
        );
        p.add(egui::Shape::line(pts, stroke));
        p.line_segment([tip, h1], stroke);
        p.line_segment([tip, h2], stroke);
    }
}

/// One "label  value" line in the stats panel.
fn stat_row<S: AsRef<str>>(ui: &mut Ui, w: f32, label: &str, parts: &[(S, Color32)]) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 19.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(
        Rect::from_min_max(
            egui::pos2(rect.left(), rect.bottom() - 1.0),
            egui::pos2(rect.right(), rect.bottom()),
        ),
        0.0,
        Color32::from_rgb(22, 22, 22),
    );
    let font = theme::mono(10.0);
    let cy = rect.center().y;
    p.text(
        egui::pos2(rect.left(), cy - 1.0),
        Align2::LEFT_CENTER,
        label,
        font.clone(),
        theme::DIM,
    );
    let mut x = rect.left() + 74.0;
    for (txt, color) in parts.iter() {
        let txt = txt.as_ref();
        let g = p.layout_no_wrap(txt.to_string(), font.clone(), *color);
        let gw = g.size().x;
        let gh = g.size().y;
        p.galley(egui::pos2(x, cy - 1.0 - gh * 0.5), g, *color);
        x += gw;
    }
}

/// Legend entry below the chart: coloured sample line, name and current value.
fn legend_row(ui: &mut Ui, w: f32, name: &str, value: &str, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 15.0), Sense::hover());
    let p = ui.painter();
    let cy = rect.center().y;
    p.rect_filled(
        Rect::from_center_size(egui::pos2(rect.left() + 9.0, cy), Vec2::new(18.0, 3.0)),
        0.0,
        color,
    );
    p.text(
        egui::pos2(rect.left() + 25.0, cy),
        Align2::LEFT_CENTER,
        name,
        theme::mono(10.0),
        theme::DIM,
    );
    p.text(
        egui::pos2(rect.right(), cy),
        Align2::RIGHT_CENTER,
        value,
        theme::mono(10.0),
        color,
    );
}

/// Rounds a peak value up to a "nice" axis maximum (1, 1.5, 2, 2.5, 3, 4, 5, 6, 8 * 10^n).
fn nice_scale(v: f32) -> f32 {
    if !v.is_finite() || v <= 1.0 {
        return 1.0;
    }
    let mag = 10f32.powf(v.log10().floor());
    for m in [1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0] {
        if m * mag >= v {
            return m * mag;
        }
    }
    10.0 * mag
}

/// Multi-line bitrate chart (kbps) for the stats panel: three coloured series
/// over the last 60 one-second samples, newest on the right.
fn bitrate_chart(ui: &mut Ui, samples: &VecDeque<[f32; 3]>, w: f32, h: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 0.0, theme::FIELD);
    theme::border(p, rect, theme::LINE);

    let plot = Rect::from_min_max(
        egui::pos2(rect.left() + 40.0, rect.top() + 8.0),
        egui::pos2(rect.right() - 6.0, rect.bottom() - 16.0),
    );
    let peak = samples
        .iter()
        .flat_map(|s| s.iter().copied())
        .fold(0.0f32, f32::max);
    let max = nice_scale(peak.max(200.0));

    // horizontal grid + y labels
    for i in 0..=4 {
        let t = i as f32 / 4.0;
        let y = plot.bottom() - plot.height() * t;
        p.rect_filled(
            Rect::from_min_max(egui::pos2(plot.left(), y), egui::pos2(plot.right(), y + 1.0)),
            0.0,
            Color32::from_rgb(25, 25, 25),
        );
        let val = max * t;
        let txt = if val >= 1000.0 {
            format!("{:.1}k", val / 1000.0)
        } else {
            format!("{:.0}", val)
        };
        p.text(
            egui::pos2(plot.left() - 5.0, y),
            Align2::RIGHT_CENTER,
            txt,
            theme::mono(9.0),
            theme::DIM,
        );
    }
    // vertical grid every 15 s
    for i in 1..4 {
        let x = plot.left() + plot.width() * i as f32 / 4.0;
        p.rect_filled(
            Rect::from_min_max(egui::pos2(x, plot.top()), egui::pos2(x + 1.0, plot.bottom())),
            0.0,
            Color32::from_rgb(23, 23, 23),
        );
    }
    p.text(
        egui::pos2(rect.right() - 6.0, rect.top() + 5.0),
        Align2::RIGHT_TOP,
        "kbps",
        theme::mono(9.0),
        theme::FAINT,
    );
    p.text(
        egui::pos2(plot.left(), rect.bottom() - 3.0),
        Align2::LEFT_BOTTOM,
        "-60s",
        theme::mono(9.0),
        theme::FAINT,
    );
    p.text(
        egui::pos2(rect.right() - 6.0, rect.bottom() - 3.0),
        Align2::RIGHT_BOTTOM,
        "now",
        theme::mono(9.0),
        theme::FAINT,
    );

    let n = samples.len();
    if n == 0 {
        p.text(
            plot.center(),
            Align2::CENTER_CENTER,
            "waiting for stream data...",
            theme::mono(9.5),
            theme::FAINT,
        );
        return;
    }

    let colors = [theme::C_VIDEO, theme::C_AUDIO, theme::C_NET];
    let dx = plot.width() / (STATS_MAX as f32 - 1.0);
    for (si, color) in colors.iter().enumerate() {
        let mut prev: Option<egui::Pos2> = None;
        for (i, s) in samples.iter().enumerate() {
            let x = plot.right() - dx * (n - 1 - i) as f32;
            let v = s[si].clamp(0.0, max);
            let y = plot.bottom() - plot.height() * (v / max);
            let pt = egui::pos2(x, y);
            if let Some(q) = prev {
                p.line_segment([q, pt], egui::Stroke::new(1.6_f32, *color));
            }
            prev = Some(pt);
        }
        if let Some(last) = prev {
            p.circle_filled(last, 2.4, *color);
        }
    }
}

fn window_hwnd(cc: &eframe::CreationContext<'_>) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

fn fmt_time(t: f64) -> String {
    let t = if t.is_finite() && t > 0.0 { t as u64 } else { 0 };
    let (h, m, s) = (t / 3600, (t % 3600) / 60, t % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('~');
        out
    }
}

fn default_download_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("yt-guest")
}

/// Keep the tail of a long string (paths: the folder/file name at the end matters).
fn truncate_left(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max {
        s.to_string()
    } else {
        let keep = max.saturating_sub(3);
        let tail: String = chars[chars.len() - keep..].iter().collect();
        format!("...{tail}")
    }
}

/// Native folder picker for the save destination.
fn pick_folder(start: &Path) -> Option<PathBuf> {
    let mut dlg = rfd::FileDialog::new().set_title("save to folder");
    if start.is_dir() {
        dlg = dlg.set_directory(start);
    }
    dlg.pick_folder()
}

/// Narrow vertical tab on a window edge that opens/closes a drawer. Square
/// chip styling: dark with a border; inverted on hover or while the drawer is open.
fn drawer_tab(ui: &mut Ui, arrow: &str, open: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(18.0, 72.0), Sense::click());
    let hot = resp.hovered() || open;
    let p = ui.painter();
    p.rect_filled(
        rect,
        0.0,
        if hot {
            theme::FG
        } else {
            Color32::from_rgb(15, 15, 15)
        },
    );
    theme::border(p, rect, if hot { theme::FG } else { theme::LINE });
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        arrow,
        theme::mono(13.0),
        if hot { theme::BG } else { theme::FG },
    );
    resp
}

/// Square window-control chip of the custom title bar (icon painted by hand).
fn win_chip(ui: &mut Ui, rect: Rect, kind: &str, id: egui::Id) -> egui::Response {
    let resp = ui.interact(rect, id, Sense::click());
    let hovered = resp.hovered();
    let p = ui.painter();
    p.rect_filled(
        rect,
        0.0,
        if hovered {
            theme::FG
        } else {
            Color32::from_rgb(15, 15, 15)
        },
    );
    theme::border(p, rect, if hovered { theme::FG } else { theme::LINE });
    let fg = if hovered { theme::BG } else { theme::FG };
    let c = rect.center();
    match kind {
        "min" => {
            p.rect_filled(
                Rect::from_center_size(egui::pos2(c.x, c.y + 2.0), Vec2::new(8.0, 1.5)),
                0.0,
                fg,
            );
        }
        "max" => {
            theme::border(p, Rect::from_center_size(c, Vec2::splat(8.0)), fg);
        }
        "restore" => {
            let front = Rect::from_center_size(egui::pos2(c.x - 1.5, c.y + 1.5), Vec2::splat(6.5));
            theme::border(p, front, fg);
            let back = Rect::from_center_size(egui::pos2(c.x + 1.5, c.y - 1.5), Vec2::splat(6.5));
            p.rect_filled(
                Rect::from_min_max(back.min, egui::pos2(back.max.x, back.min.y + 1.0)),
                0.0,
                fg,
            );
            p.rect_filled(
                Rect::from_min_max(egui::pos2(back.max.x - 1.0, back.min.y), back.max),
                0.0,
                fg,
            );
        }
        _ => {
            let s = 3.2;
            p.line_segment(
                [egui::pos2(c.x - s, c.y - s), egui::pos2(c.x + s, c.y + s)],
                egui::Stroke::new(1.4_f32, fg),
            );
            p.line_segment(
                [egui::pos2(c.x - s, c.y + s), egui::pos2(c.x + s, c.y - s)],
                egui::Stroke::new(1.4_f32, fg),
            );
        }
    }
    resp
}

fn open_url(url: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = url;
    }
}

fn open_download(file: Option<&Path>, dir: Option<&Path>) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Some(f) = file {
            if f.exists() {
                let arg = format!("/select,{}", f.display());
                let _ = std::process::Command::new("explorer")
                    .arg(arg)
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn();
                return;
            }
        }
        if let Some(d) = dir {
            let _ = std::process::Command::new("explorer")
                .arg(d)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (file, dir);
    }
}

/// Horizontal volume slider (0..100). Returns the new integer percentage while
/// clicked or dragged; the caller pushes it to mpv.
fn volume_slider(ui: &mut Ui, vol: &mut f64, w: f32, enabled: bool) -> Option<f64> {
    let sense = if enabled {
        Sense::click_and_drag()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 26.0), sense);
    let p = ui.painter();
    let cy = rect.center().y;

    let frac = (*vol / 100.0).clamp(0.0, 1.0) as f32;
    let x = rect.left() + rect.width() * frac;
    let hot = enabled && (resp.hovered() || resp.dragged());

    p.rect_filled(
        Rect::from_min_max(
            egui::pos2(rect.left(), cy - 1.0),
            egui::pos2(rect.right(), cy + 1.0),
        ),
        0.0,
        theme::LINE,
    );
    p.rect_filled(
        Rect::from_min_max(
            egui::pos2(rect.left(), cy - 2.0),
            egui::pos2(x, cy + 2.0),
        ),
        0.0,
        if enabled { theme::FG } else { theme::FAINT },
    );
    p.rect_filled(
        Rect::from_center_size(
            egui::pos2(x, cy),
            if hot {
                Vec2::new(8.0, 8.0)
            } else {
                Vec2::new(6.0, 6.0)
            },
        ),
        0.0,
        if hot {
            theme::FG
        } else if enabled {
            theme::FG
        } else {
            theme::FAINT
        },
    );

    if enabled && (resp.dragged() || resp.clicked()) {
        if let Some(pos) = resp.interact_pointer_pos() {
            let f = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64;
            let nv = (f * 100.0).round();
            if (nv - *vol).abs() >= 0.5 {
                *vol = nv;
                return Some(nv);
            }
        }
    }
    None
}

fn seek_bar(ui: &mut Ui, time: f64, dur: f64, w: f32) -> Option<f64> {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 26.0), Sense::click_and_drag());
    let p = ui.painter();
    let cy = rect.center().y;

    let track = Rect::from_min_max(
        egui::pos2(rect.left(), cy - 1.0),
        egui::pos2(rect.right(), cy + 1.0),
    );
    p.rect_filled(track, 0.0, theme::LINE);

    let frac = if dur > 0.0 {
        (time / dur).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let x = rect.left() + rect.width() * frac;

    p.rect_filled(
        Rect::from_min_max(
            egui::pos2(rect.left(), cy - 2.0),
            egui::pos2(x, cy + 2.0),
        ),
        0.0,
        theme::FG,
    );
    p.rect_filled(
        Rect::from_center_size(egui::pos2(x, cy), Vec2::new(4.0, 14.0)),
        0.0,
        theme::FG,
    );

    if dur > 0.0 && (resp.dragged() || resp.clicked()) {
        if let Some(pos) = resp.interact_pointer_pos() {
            let f = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64;
            return Some(f * dur);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2, RawInput};

    fn pass(
        ctx: &egui::Context,
        events: Vec<Event>,
        vol: &mut f64,
        enabled: bool,
        rect_out: &std::cell::Cell<Rect>,
    ) -> Option<f64> {
        let mut out = None;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 120.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    let p = ui.next_widget_position();
                    rect_out.set(Rect::from_min_size(p, Vec2::new(60.0, 26.0)));
                    out = volume_slider(ui, vol, 60.0, enabled);
                });
        });
        out
    }

    fn btn(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        }
    }

    #[test]
    fn volume_slider_click_drag_and_disable() {
        let ctx = egui::Context::default();
        let rect = std::cell::Cell::new(Rect::NOTHING);
        let mut vol = 100.0f64;

        // first pass registers the widget
        assert_eq!(pass(&ctx, vec![], &mut vol, true, &rect), None);
        let r = rect.get();
        let y = r.center().y;
        let at = |frac: f32| Pos2::new(r.left() + r.width() * frac, y);

        // simple click at 25 %
        let p = at(0.25);
        assert_eq!(pass(&ctx, vec![Event::PointerMoved(p)], &mut vol, true, &rect), None);
        assert_eq!(pass(&ctx, vec![btn(p, true)], &mut vol, true, &rect), None);
        assert_eq!(pass(&ctx, vec![btn(p, false)], &mut vol, true, &rect), Some(25.0));
        assert_eq!(vol, 25.0);

        // press at 40 % and drag to 80 %: the value follows the pointer
        let p0 = at(0.40);
        let mid = at(0.60);
        let p1 = at(0.80);
        assert_eq!(pass(&ctx, vec![Event::PointerMoved(p0)], &mut vol, true, &rect), None);
        let _ = pass(&ctx, vec![btn(p0, true)], &mut vol, true, &rect);
        assert_eq!(pass(&ctx, vec![Event::PointerMoved(mid)], &mut vol, true, &rect), Some(60.0));
        assert_eq!(pass(&ctx, vec![Event::PointerMoved(p1)], &mut vol, true, &rect), Some(80.0));
        assert_eq!(vol, 80.0);
        // releasing after a drag does not fire another change
        assert_eq!(pass(&ctx, vec![btn(p1, false)], &mut vol, true, &rect), None);
        assert_eq!(vol, 80.0);

        // disabled slider ignores pointer input
        let p = at(0.10);
        let _ = pass(&ctx, vec![Event::PointerMoved(p)], &mut vol, false, &rect);
        let _ = pass(&ctx, vec![btn(p, true)], &mut vol, false, &rect);
        assert_eq!(pass(&ctx, vec![btn(p, false)], &mut vol, false, &rect), None);
        assert_eq!(vol, 80.0);
    }

    #[test]
    fn chart_scale_and_helpers() {
        assert_eq!(nice_scale(260.0), 300.0);
        assert_eq!(nice_scale(5661.5), 6000.0);
        assert_eq!(nice_scale(12000.0), 15000.0);
        assert_eq!(codec_short("vp9 (Hardware Decoder)"), "vp9");
        assert_eq!(codec_short(""), "-");
        assert_eq!(truncate_left("abcdefghij", 8), "...fghij");
        assert_eq!(truncate_left("short", 8), "short");
    }

    #[test]
    fn combo_popup_is_detected_by_any_popup_open() {
        // The video child window is hidden while `any_popup_open()` is true, so
        // an open quality dropdown is drawn on top of the video area.
        let ctx = egui::Context::default();
        let rect = std::cell::Cell::new(Rect::NOTHING);
        let run = |events: Vec<Event>, ctx: &egui::Context| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 160.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        let mut q: Option<u32> = None;
                        let resp = egui::ComboBox::from_id_salt("quality")
                            .width(76.0)
                            .selected_text("AUTO")
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut q, None, "AUTO");
                                ui.selectable_value(&mut q, Some(720), "720p");
                            });
                        rect.set(resp.response.rect);
                    });
            });
        };

        run(vec![], &ctx);
        assert!(!ctx.memory(|m| m.any_popup_open()));
        let c = rect.get().center();
        let _ = run(vec![Event::PointerMoved(c)], &ctx);
        let _ = run(vec![btn(c, true)], &ctx);
        let _ = run(vec![btn(c, false)], &ctx);
        assert!(ctx.memory(|m| m.any_popup_open()));

        // clicking far away closes the dropdown again
        let far = Pos2::new(10.0, 150.0);
        let _ = run(vec![Event::PointerMoved(far)], &ctx);
        let _ = run(vec![btn(far, true)], &ctx);
        let _ = run(vec![btn(far, false)], &ctx);
        assert!(!ctx.memory(|m| m.any_popup_open()));
    }
}
