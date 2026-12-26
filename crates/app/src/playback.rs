//! Přehrávání: spouští mpv, předává stav ovládání a pamatuje si pozici.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use lumen_addons::Subtitle;
use lumen_player::{Event, Media, Player, Track, TrackKind};
use lumen_store::{Progress, Title};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Timer, TimerMode};

use crate::browse::{choice, patch};
use crate::detail::Part;
use crate::discord;
use crate::lumen::Lumen;
use crate::prefer;
use crate::{Choice, Page};

const POLL: Duration = Duration::from_millis(100);
const SAVE_EVERY: Duration = Duration::from_secs(10);
/// Kratší koukání se neukládá, aby se seznam neplnil omylem spuštěnými tituly.
const WORTH_SAVING: f64 = 30.0;
/// Kolik sekund před koncem se nabídne další díl.
const OFFER_NEXT: f64 = 60.0;

/// Co přehrát a pod čím si pamatovat pozici. Video bez `title.id` se nepamatuje.
#[derive(Clone, Default)]
pub struct Request {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub title: Title,
    pub video: String,
    pub label: String,
    /// Nabídnuté titulky a název doplňku, ze kterého jsou.
    pub subtitles: Vec<(String, Subtitle)>,
    pub release: Release,
}

/// Odkud zdroj je a co si k němu uživatel vybral. Podle toho se pustí další díl i pokračování.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Release {
    pub addon: String,
    pub group: String,
    pub quality: Option<u16>,
    pub text: String,
    pub audio: Option<Picked>,
    pub subtitle: Option<Subtitles>,
}

/// Číslo stopy platí jen pro stejný zdroj, jinde se hledá podle jazyka.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Picked {
    id: Option<i64>,
    lang: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Subtitles {
    Off,
    Track(Picked),
    Offered { name: String, lang: String },
}

impl Release {
    /// Převezme výběr zvuku a titulků z posledního přehrávání téhož titulu.
    fn inherit(&mut self, last: Self) {
        let same = last.addon == self.addon && last.text == self.text;
        let fit = |picked: Picked| Picked {
            id: picked.id.filter(|_| same),
            ..picked
        };
        self.audio = last.audio.map(fit);
        self.subtitle = last.subtitle.map(|subtitle| match subtitle {
            Subtitles::Track(picked) => Subtitles::Track(fit(picked)),
            other => other,
        });
    }
}

pub struct Playback {
    // Pořadí je důležité: mpv musí skončit dřív než okno, do kterého kreslí.
    player: Option<Player>,
    #[cfg(windows)]
    window: Option<lumen_player::VideoWindow>,
    #[cfg(windows)]
    hdr: lumen_player::HdrSwitch,
    current: Option<Request>,
    /// Díl, který se ke konci nabídne.
    next: Option<Part>,
    next_hidden: bool,
    /// Do načtení nového videa ještě můžou dobíhat zprávy o předchozím.
    loaded: bool,
    /// Titulky z doplňku už jsou vybrané, samy se nemění.
    subtitles_done: bool,
    shown: Option<discord::Shown>,
    pub turn: u64,
    position: f64,
    duration: f64,
    saved: Instant,
    tracks: Vec<Track>,
    hdr_video: bool,
    timer: Timer,
}

impl Playback {
    #[cfg_attr(not(windows), expect(unused_variables, reason = "HDR umí jen Windows"))]
    pub fn new(hdr_marker: PathBuf) -> Self {
        Self {
            player: None,
            #[cfg(windows)]
            window: None,
            #[cfg(windows)]
            hdr: lumen_player::HdrSwitch::new(hdr_marker),
            current: None,
            next: None,
            next_hidden: false,
            loaded: false,
            subtitles_done: false,
            shown: None,
            turn: 0,
            position: 0.0,
            duration: 0.0,
            saved: Instant::now(),
            tracks: Vec::new(),
            hdr_video: false,
            timer: Timer::default(),
        }
    }
}

fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

impl Lumen {
    pub fn play(self: &Rc<Self>, mut request: Request) {
        if let Some(last) = self.last_release(&request.title) {
            request.release.inherit(last);
        }
        self.save_release(&request);
        if let Err(problem) = self.start_player(&request) {
            self.stop_playing();
            return self.toast(&problem, true);
        }
        let turn = {
            let mut playback = self.playback.borrow_mut();
            playback.current = Some(request.clone());
            playback.next = None;
            playback.next_hidden = false;
            playback.loaded = false;
            playback.subtitles_done = false;
            playback.turn += 1;
            playback.position = 0.0;
            playback.duration = 0.0;
            playback.saved = Instant::now();
            playback.tracks.clear();
            playback.hdr_video = false;
            playback.turn
        };
        self.app(|app| {
            app.set_playing_name(request.title.name.as_str().into());
            app.set_playing_note(request.label.as_str().into());
            app.set_playing_info("".into());
            app.set_buffering(true);
            app.set_next_on(false);
            app.set_paused(false);
            app.set_position(0.0);
            app.set_duration(0.0);
            app.set_position_text(clock(0.0).into());
            app.set_duration_text("".into());
        });
        self.show_tracks();
        self.push(Page::Player);
        if let Some(ui) = self.ui.upgrade() {
            ui.invoke_focus_player();
        }
        #[cfg(windows)]
        lumen_player::keep_display_on(true);

        let lumen = Rc::downgrade(self);
        self.playback
            .borrow()
            .timer
            .start(TimerMode::Repeated, POLL, move || {
                if let Some(lumen) = lumen.upgrade() {
                    lumen.poll_player();
                }
            });
        self.load_subtitles(turn, &request);
        self.load_next(turn, request.video);
    }

    // ---------- Další díl ----------

    fn load_next(self: &Rc<Self>, turn: u64, video: String) {
        if video.is_empty() {
            return;
        }
        self.spawn(async move |lumen| {
            let Some(next) = lumen.find_next(&video).await else {
                return;
            };
            if lumen.playback.borrow().turn != turn {
                return;
            }
            let (label, image) = (next.label(), next.image.clone());
            lumen.playback.borrow_mut().next = Some(next);
            lumen.app(|app| {
                app.set_next_name(label.into());
                app.set_next_loaded(false);
            });
            if !image.is_empty()
                && let Some(image) = lumen.images.tile(&image).await
                && lumen.playback.borrow().turn == turn
            {
                lumen.app(|app| {
                    app.set_next_image(image);
                    app.set_next_loaded(true);
                });
            }
        });
    }

    fn offer_next(&self) {
        let on = {
            let playback = self.playback.borrow();
            playback.next.is_some()
                && !playback.next_hidden
                && playback.duration > 0.0
                && playback.duration - playback.position <= OFFER_NEXT
        };
        self.app(|app| app.set_next_on(on));
    }

    pub fn hide_next(&self) {
        self.playback.borrow_mut().next_hidden = true;
        self.offer_next();
    }

    /// Přejde na další díl a zůstane na celé obrazovce.
    pub fn play_next(self: &Rc<Self>) {
        let (current, next, turn) = {
            let mut playback = self.playback.borrow_mut();
            let Some(next) = playback.next.take() else {
                return;
            };
            let Some(current) = playback.current.take() else {
                return;
            };
            playback.timer.stop();
            playback.turn += 1;
            if let Some(player) = &playback.player {
                player.stop();
            }
            (current, next, playback.turn)
        };
        self.finish(&current, Some(&next));
        self.app(|app| {
            app.set_next_on(false);
            app.set_buffering(true);
            app.set_playing_note(next.label().into());
            app.set_position(0.0);
            app.set_duration(0.0);
            app.set_position_text(clock(0.0).into());
            app.set_duration_text("".into());
        });
        self.load_watched();
        self.select_part(&next);
        self.autoplay(turn, current.release);
    }

    /// Dokoukané je zhlédnuté a v rozkoukaných ho vystřídá další díl.
    fn finish(self: &Rc<Self>, current: &Request, next: Option<&Part>) {
        let title = &current.title;
        if title.id.is_empty() {
            return;
        }
        let video = std::slice::from_ref(&current.video);
        let result = self
            .store
            .borrow_mut()
            .set_watched(&title.kind, &title.id, video, true);
        self.saved(result);
        if let Some(next) = next {
            self.saved(self.store.borrow().save_progress(&Progress {
                title: title.clone(),
                video: next.id.clone(),
                label: next.label(),
                position: 0.0,
                duration: 0.0,
            }));
        }
    }

    fn start_player(self: &Rc<Self>, request: &Request) -> Result<(), String> {
        let Request { title, video, .. } = request;
        let start = self
            .saved(self.store.borrow().position(&title.kind, &title.id, video))
            .unwrap_or(0.0);
        let mut playback = self.playback.borrow_mut();
        let failed = |error: lumen_player::PlayerError| {
            format!("{}: {error}", self.t("Přehrávač", "Player"))
        };

        #[cfg(windows)]
        if playback.window.is_none() {
            let window = self
                .window_handle()
                .and_then(lumen_player::VideoWindow::attach);
            playback.window = Some(window.ok_or(self.t(
                "Okno pro video se nepodařilo vytvořit.",
                "The video window could not be created.",
            ))?);
        }
        if playback.player.is_none() {
            #[cfg(windows)]
            let window = playback.window.as_ref().map(lumen_player::VideoWindow::id);
            #[cfg(not(windows))]
            let window = None;
            let player = Player::new(window).map_err(failed)?;
            playback.player = Some(player);
        }
        #[cfg(windows)]
        if let Some(window) = &playback.window {
            window.show();
        }
        let player = playback.player.as_ref().ok_or("")?;
        let volume = self.app(|app| app.get_volume());
        let _ = player.set_f64("volume", f64::from(volume));
        let _ = player.set_str("sub-color", &self.subtitle_color());
        self.choose_tracks(player, &request.release);
        player
            .load(&Media {
                url: request.url.clone(),
                headers: request.headers.clone(),
                start,
            })
            .map_err(failed)
    }

    /// Nastaví mpv, jaký zvuk a titulky má u nového videa vybrat samo.
    fn choose_tracks(self: &Rc<Self>, player: &Player, release: &Release) {
        let codes = |lang: &str, usual: &str| {
            let langs = [lang, usual];
            let langs: Vec<_> = langs.into_iter().filter(|lang| !lang.is_empty()).collect();
            langs.join(",")
        };
        let (audio, subtitles) = self.languages();
        let picked = release.audio.clone().unwrap_or_default();
        let _ = player.set_str("alang", &codes(&picked.lang, prefer::audio(&audio)));
        let id = picked.id.map_or("auto".into(), |id| id.to_string());
        let _ = player.set_str("aid", &id);

        let usual = prefer::subtitles(&subtitles);
        let (id, lang) = match &release.subtitle {
            Some(Subtitles::Off | Subtitles::Offered { .. }) => ("no".into(), ""),
            Some(Subtitles::Track(picked)) => (
                picked.id.map_or("auto".into(), |id| id.to_string()),
                picked.lang.as_str(),
            ),
            None if subtitles == prefer::OFF => ("no".into(), ""),
            None => ("auto".into(), ""),
        };
        let _ = player.set_str("slang", &codes(lang, usual));
        let _ = player.set_str("sid", &id);
    }

    // ---------- Naposledy vybraný zdroj, zvuk a titulky ----------

    pub fn last_release(self: &Rc<Self>, title: &Title) -> Option<Release> {
        if title.id.is_empty() {
            return None;
        }
        let saved = self.store.borrow().source(&title.kind, &title.id);
        serde_json::from_str(&self.saved(saved)??).ok()
    }

    fn save_release(self: &Rc<Self>, request: &Request) {
        let (title, release) = (&request.title, &request.release);
        if title.id.is_empty() {
            return;
        }
        if let Ok(json) = serde_json::to_string(release) {
            let result = self
                .store
                .borrow()
                .save_source(&title.kind, &title.id, &json);
            self.saved(result);
        }
    }

    fn remember_choice(self: &Rc<Self>, change: impl FnOnce(&mut Release)) {
        let request = {
            let mut playback = self.playback.borrow_mut();
            let Some(current) = &mut playback.current else {
                return;
            };
            change(&mut current.release);
            current.clone()
        };
        self.save_release(&request);
    }

    #[cfg(windows)]
    fn window_handle(&self) -> Option<isize> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = self.ui.upgrade()?.window().window_handle();
        match handle.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(window) => Some(window.hwnd.get()),
            _ => None,
        }
    }

    pub fn play_link(self: &Rc<Self>, url: &str) {
        // Název souboru z adresy bez parametrů, ve kterých může být token.
        let name = url
            .split(['?', '#'])
            .next()
            .and_then(|path| path.rsplit('/').next())
            .unwrap_or_default();
        let title = Title {
            name: name.into(),
            ..Default::default()
        };
        self.play(Request {
            url: url.into(),
            title,
            ..Default::default()
        });
    }

    pub fn open_file(self: &Rc<Self>) {
        self.spawn(async move |lumen| {
            let videos = [
                "mkv", "mp4", "m4v", "avi", "mov", "webm", "ts", "m2ts", "wmv",
            ];
            let dialog = rfd::AsyncFileDialog::new().add_filter("Video", &videos);
            let Some(file) = lumen.background(dialog.pick_file()).await.flatten() else {
                return;
            };
            let title = Title {
                name: file.file_name(),
                ..Default::default()
            };
            let url = file.path().to_string_lossy().into_owned();
            lumen.play(Request {
                url,
                title,
                ..Default::default()
            });
        });
    }

    fn poll_player(self: &Rc<Self>) {
        let events = match &self.playback.borrow().player {
            Some(player) => player.poll(),
            None => return,
        };
        for event in events {
            if self.playback.borrow().current.is_none() {
                return;
            }
            match event {
                Event::Loaded => {
                    self.playback.borrow_mut().loaded = true;
                    self.app(|app| app.set_buffering(false));
                    self.offer_subtitles();
                }
                Event::Position(_) | Event::Ended if !self.playback.borrow().loaded => {}
                Event::Buffering(on) => self.app(|app| app.set_buffering(on)),
                Event::Paused(on) => {
                    self.app(|app| app.set_paused(on));
                    #[cfg(windows)]
                    lumen_player::keep_display_on(!on);
                }
                Event::Duration(duration) => {
                    self.playback.borrow_mut().duration = duration;
                    self.app(|app| {
                        app.set_duration(duration as f32);
                        app.set_duration_text(clock(duration).into());
                    });
                }
                Event::Position(position) => {
                    self.playback.borrow_mut().position = position;
                    self.app(|app| {
                        app.set_position(position as f32);
                        app.set_position_text(clock(position).into());
                    });
                }
                Event::Tracks(tracks) => {
                    self.playback.borrow_mut().tracks = tracks;
                    self.show_tracks();
                    self.offer_subtitles();
                }
                Event::Hdr(on) => {
                    self.playback.borrow_mut().hdr_video = on;
                    self.update_hdr();
                }
                Event::SubtitlesFailed => {
                    self.toast(
                        self.t(
                            "Titulky se nepodařilo načíst.",
                            "Subtitles could not be loaded.",
                        ),
                        true,
                    );
                }
                Event::Ended => {
                    let (current, next) = {
                        let mut playback = self.playback.borrow_mut();
                        // Dohrané video už mezi rozkoukané nepatří.
                        playback.position = 0.0;
                        (playback.current.clone(), playback.next.take())
                    };
                    self.leave_player();
                    if let Some(current) = current {
                        self.finish(&current, next.as_ref());
                        self.refresh_library();
                        self.load_watched();
                    }
                    if let Some(next) = next {
                        self.select_part(&next);
                    }
                }
                Event::Failed(reason) => {
                    self.leave_player();
                    self.toast(
                        &format!(
                            "{}: {reason}",
                            self.t("Video nejde přehrát", "The video cannot be played")
                        ),
                        true,
                    );
                }
            }
        }
        self.offer_next();
        self.update_discord();
        if self.app(|app| !app.get_playing_info().is_empty()) {
            self.show_info();
        }
        if self.playback.borrow().saved.elapsed() >= SAVE_EVERY {
            self.save_position();
        }
    }

    fn save_position(self: &Rc<Self>) {
        let progress = {
            let mut playback = self.playback.borrow_mut();
            playback.saved = Instant::now();
            let Some(current) = &playback.current else {
                return;
            };
            if current.title.id.is_empty() || playback.position < WORTH_SAVING {
                return;
            }
            Progress {
                title: current.title.clone(),
                video: current.video.clone(),
                label: current.label.clone(),
                position: playback.position,
                duration: playback.duration,
            }
        };
        if progress.title.kind == "series" {
            self.saved(self.store.borrow().add_started(&progress.title));
        }
        let result = self.store.borrow().save_progress(&progress);
        if self.saved(result) == Some(true) {
            let (current, next) = {
                let playback = self.playback.borrow();
                (playback.current.clone(), playback.next.clone())
            };
            if let Some(current) = current {
                self.finish(&current, next.as_ref());
            }
        }
    }

    // ---------- Discord ----------

    pub fn set_discord(self: &Rc<Self>, on: bool) {
        self.saved(
            self.store
                .borrow()
                .set_setting("discord", if on { "1" } else { "0" }),
        );
        self.app(|app| app.set_discord(on));
        self.clear_discord();
    }

    fn clear_discord(&self) {
        self.playback.borrow_mut().shown = None;
        self.discord.send_replace(None);
    }

    /// Pošle Discordu, co se hraje, ale jen když se něco opravdu změnilo.
    fn update_discord(&self) {
        let (on, paused) = self.app(|app| (app.get_discord(), app.get_paused()));
        let mut playback = self.playback.borrow_mut();
        let playback = &mut *playback;
        let Some(current) = &playback.current else {
            return;
        };
        // Názvy vlastních souborů nikomu nic říkat nemají.
        if !on || !playback.loaded || current.title.id.is_empty() {
            return;
        }
        let shown = discord::Shown::new(
            playback.turn,
            paused,
            playback.position,
            playback.duration,
        );
        if playback.shown.as_ref().is_some_and(|last| last.same(&shown)) {
            return;
        }
        let activity = discord::activity(&current.title, &current.label, &shown);
        playback.shown = Some(shown);
        self.discord.send_replace(Some(activity));
    }

    /// Zastaví video, uloží pozici a vrátí obrazovku do původního stavu.
    pub fn stop_playing(self: &Rc<Self>) {
        self.save_position();
        {
            let mut playback = self.playback.borrow_mut();
            playback.timer.stop();
            playback.current = None;
            playback.next = None;
            playback.turn += 1;
            playback.hdr_video = false;
            if let Some(player) = &playback.player {
                player.stop();
            }
            #[cfg(windows)]
            {
                playback.hdr.restore();
                if let Some(window) = &playback.window {
                    window.hide();
                }
                lumen_player::keep_display_on(false);
            }
        }
        self.clear_discord();
        self.app(|app| app.set_next_on(false));
        if self.app(|app| app.get_fullscreen()) {
            self.toggle_fullscreen();
        }
    }

    pub fn leave_player(self: &Rc<Self>) {
        self.stop_playing();
        self.back();
        self.load_watched();
    }

    // ---------- Ovládání ----------

    pub fn with_player(&self, f: impl FnOnce(&Player)) {
        if let Some(player) = &self.playback.borrow().player {
            f(player);
        }
    }

    pub fn toggle_pause(&self) {
        let paused = self.app(|app| app.get_paused());
        self.with_player(|player| drop(player.set_flag("pause", !paused)));
    }

    pub fn seek(&self, position: f64) {
        self.with_player(|player| player.seek(position));
    }

    pub fn skip(&self, seconds: f64) {
        let target = {
            let playback = self.playback.borrow();
            (playback.position + seconds).clamp(0.0, playback.duration.max(0.0))
        };
        self.seek(target);
    }

    pub fn set_volume(&self, volume: f32) {
        self.app(|app| {
            app.set_volume(volume);
            app.set_muted(false);
        });
        self.with_player(|player| {
            let _ = player.set_flag("mute", false);
            let _ = player.set_f64("volume", f64::from(volume));
        });
    }

    pub fn toggle_mute(&self) {
        let muted = !self.app(|app| app.get_muted());
        self.app(|app| app.set_muted(muted));
        self.with_player(|player| drop(player.set_flag("mute", muted)));
    }

    pub fn toggle_info(&self) {
        if self.app(|app| app.get_playing_info().is_empty()) {
            self.show_info();
        } else {
            self.app(|app| app.set_playing_info("".into()));
        }
    }

    /// Technický stav obrazu pro hledání chyb. Záměrně bez adresy videa.
    fn show_info(&self) {
        let mut lines = Vec::new();
        self.with_player(|player| {
            let get = |name| player.get(name).unwrap_or_else(|| "–".into());
            lines = vec![
                format!(
                    "Video: {} {}×{}",
                    get("video-codec"),
                    get("video-params/w"),
                    get("video-params/h")
                ),
                format!(
                    "HDR: {} → {}",
                    get("video-params/gamma"),
                    get("video-target-params/gamma")
                ),
                format!(
                    "Výstup: {} / {} ({})",
                    get("current-vo"),
                    get("current-gpu-context"),
                    get("vo-configured")
                ),
                format!("Dekodér: {}", get("hwdec-current")),
                format!(
                    "Displej: {} Hz, zahozeno {}",
                    get("display-fps"),
                    get("frame-drop-count")
                ),
            ];
        });
        if let Some(ui) = self.ui.upgrade() {
            let (size, scale) = (ui.window().size(), ui.window().scale_factor());
            lines.push(format!(
                "Okno: {}×{}, měřítko {scale:.2}",
                size.width, size.height
            ));
        }
        self.app(|app| app.set_playing_info(lines.join("\n").into()));
    }

    pub fn toggle_fullscreen(&self) {
        let on = !self.app(|app| app.get_fullscreen());
        self.app(|app| app.set_fullscreen(on));
        if let Some(ui) = self.ui.upgrade() {
            ui.window().set_fullscreen(on);
        }
        self.update_hdr();
    }

    fn update_hdr(&self) {
        #[cfg(windows)]
        if let Some(window) = self.window_handle() {
            let fullscreen = self.app(|app| app.get_fullscreen());
            let mut playback = self.playback.borrow_mut();
            let hdr_video = playback.hdr_video;
            playback.hdr.update(window, fullscreen, hdr_video);
        }
    }

    // ---------- Zvuk a titulky ----------

    /// Když video nemá titulky ve zvoleném jazyce, vezme je z doplňku.
    fn offer_subtitles(self: &Rc<Self>) {
        let (_, wanted) = self.languages();
        let found = {
            let playback = self.playback.borrow();
            let Some(current) = &playback.current else {
                return;
            };
            if playback.subtitles_done || !playback.loaded {
                return;
            }
            let codes = prefer::subtitles(&wanted);
            // Komu hraje zvuk v tomhle jazyce, ten titulky nepotřebuje.
            let known = |track: &Track| track.selected && prefer::matches(codes, &track.lang);
            match &current.release.subtitle {
                Some(Subtitles::Offered { name, lang }) => {
                    let offers = current.subtitles.iter().enumerate();
                    offers
                        .filter(|(_, (_, subtitle))| subtitle.lang == *lang)
                        .map(|(index, _)| index)
                        .find(|index| offer_name(&current.subtitles, *index) == *name)
                }
                Some(_) => None,
                None if wanted == prefer::OFF || playback.tracks.iter().any(known) => None,
                None => codes.split(',').find_map(|code| {
                    let mut offers = current.subtitles.iter();
                    offers.position(|(_, subtitle)| prefer::matches(code, &subtitle.lang))
                }),
            }
        };
        if let Some(index) = found {
            self.playback.borrow_mut().subtitles_done = true;
            self.add_offered(index);
        }
    }

    fn add_offered(&self, index: usize) {
        let playback = self.playback.borrow();
        let Some(current) = &playback.current else {
            return;
        };
        if let (Some(player), Some((_, subtitle))) =
            (&playback.player, current.subtitles.get(index))
        {
            let name = offer_name(&current.subtitles, index);
            let _ = player.add_subtitles(&subtitle.url, &name, &subtitle.lang);
        }
    }

    /// Titulky z addonů se jen nabídnou; stáhnou se, až je uživatel vybere.
    fn load_subtitles(self: &Rc<Self>, turn: u64, request: &Request) {
        let kind = request.title.kind.clone();
        for addon in self.addons_for("subtitles", &kind, &request.video) {
            let (kind, video) = (kind.clone(), request.video.clone());
            self.spawn(async move |lumen| {
                let client = lumen.client.clone();
                let found = lumen
                    .background(async move { client.subtitles(&addon.url, &kind, &video).await })
                    .await;
                let Some(Ok(found)) = found else { return };
                {
                    let mut playback = lumen.playback.borrow_mut();
                    if playback.turn != turn {
                        return;
                    }
                    if let Some(current) = &mut playback.current {
                        let name = &addon.manifest.name;
                        let found = found.into_iter();
                        current
                            .subtitles
                            .extend(found.map(|subtitle| (name.clone(), subtitle)));
                    }
                }
                lumen.show_tracks();
                lumen.offer_subtitles();
            });
        }
    }

    fn show_tracks(&self) {
        let playback = self.playback.borrow();
        let tracks = |kind| {
            playback
                .tracks
                .iter()
                .filter(move |track| track.kind == kind)
        };
        let audio: Vec<_> = tracks(TrackKind::Audio)
            .map(|track| choice(track.id.to_string(), self.track_name(track), track.selected))
            .collect();

        let none = !tracks(TrackKind::Subtitle).any(|track| track.selected);
        let mut subtitles: Vec<Choice> = vec![choice("off", self.t("Vypnuto", "Off"), none)];
        subtitles.extend(tracks(TrackKind::Subtitle).map(|track| {
            choice(
                format!("t{}", track.id),
                self.track_name(track),
                track.selected,
            )
        }));
        let offers = playback
            .current
            .as_ref()
            .map_or(&[][..], |current| &current.subtitles);
        // Titulky, které už mpv načetlo, jsou v nabídce jako stopa.
        let loaded = |index, lang: &str| {
            let name = offer_name(offers, index);
            tracks(TrackKind::Subtitle).any(|track| track.title == name && track.lang == lang)
        };
        let mut offered: Vec<_> = offers
            .iter()
            .enumerate()
            .filter(|(index, (_, subtitle))| !loaded(*index, &subtitle.lang))
            .collect();
        // Čeština a slovenština první, zbytek podle jazyka.
        offered.sort_by_key(|(_, (_, subtitle))| {
            let rank = match subtitle.lang.to_lowercase().as_str() {
                "cs" | "cze" | "ces" => 0,
                "sk" | "slo" | "slk" => 1,
                _ => 2,
            };
            (rank, subtitle.lang.clone())
        });
        subtitles.extend(offered.into_iter().map(|(index, (_, subtitle))| {
            let language = if subtitle.lang.is_empty() {
                self.t("Titulky", "Subtitles").into()
            } else {
                self.language(&subtitle.lang)
            };
            let name = offer_name(offers, index);
            choice(format!("e{index}"), format!("{language} · {name}"), false)
        }));
        self.app(|app| {
            app.set_audio_tracks(patch(app.get_audio_tracks(), audio));
            app.set_subtitle_tracks(patch(app.get_subtitle_tracks(), subtitles));
        });
    }

    fn language(&self, code: &str) -> String {
        match code.to_lowercase().as_str() {
            "cs" | "cze" | "ces" => self.t("Čeština", "Czech").into(),
            "sk" | "slo" | "slk" => self.t("Slovenština", "Slovak").into(),
            "en" | "eng" => self.t("Angličtina", "English").into(),
            "ja" | "jpn" => self.t("Japonština", "Japanese").into(),
            _ => code.into(),
        }
    }

    fn track_name(&self, track: &Track) -> String {
        match (track.lang.as_str(), track.title.as_str()) {
            ("", "") => format!("{} {}", self.t("Stopa", "Track"), track.id),
            (lang, "") => self.language(lang),
            ("", title) => title.into(),
            (lang, title) => format!("{} · {title}", self.language(lang)),
        }
    }

    fn player_property(&self, name: &str) -> Option<String> {
        self.playback.borrow().player.as_ref()?.get(name)
    }

    fn picked(&self, kind: TrackKind, id: i64) -> Picked {
        let playback = self.playback.borrow();
        let mut tracks = playback.tracks.iter();
        let track = tracks.find(|track| track.kind == kind && track.id == id);
        Picked {
            id: Some(id),
            lang: track.map(|track| track.lang.clone()).unwrap_or_default(),
        }
    }

    pub fn choose_audio(self: &Rc<Self>, id: &str) {
        let Ok(id) = id.parse() else { return };
        self.with_player(|player| player.select(TrackKind::Audio, Some(id)));
        if self.player_property("seekable").as_deref() == Some("no") {
            self.toast(
                self.t(
                    "V tomhle zdroji zvuk naskočí až za minutu nebo dvě. Rychlejší je zvolit jiný zdroj.",
                    "This source needs a minute or two to switch audio. Another source will be faster.",
                ),
                false,
            );
        }
        let picked = self.picked(TrackKind::Audio, id);
        self.remember_choice(|release| release.audio = Some(picked));
    }

    pub fn choose_subtitles(self: &Rc<Self>, id: &str) {
        self.playback.borrow_mut().subtitles_done = true;
        if let Some(index) = id
            .strip_prefix('e')
            .and_then(|index| index.parse::<usize>().ok())
        {
            self.add_offered(index);
            let offers = {
                let playback = self.playback.borrow();
                let current = playback.current.as_ref();
                current.map(|current| current.subtitles.clone())
            };
            if let Some((_, subtitle)) = offers.as_ref().and_then(|offers| offers.get(index)) {
                let (name, lang) = (
                    offer_name(offers.as_deref().unwrap_or_default(), index),
                    subtitle.lang.clone(),
                );
                self.remember_choice(|release| {
                    release.subtitle = Some(Subtitles::Offered { name, lang });
                });
            }
            return;
        }
        let track = id.strip_prefix('t').and_then(|id| id.parse().ok());
        self.with_player(|player| player.select(TrackKind::Subtitle, track));
        let subtitle = self.picked_subtitle(track);
        self.remember_choice(|release| release.subtitle = Some(subtitle));
    }

    fn picked_subtitle(&self, track: Option<i64>) -> Subtitles {
        let Some(id) = track else {
            return Subtitles::Off;
        };
        let playback = self.playback.borrow();
        let offers = playback
            .current
            .as_ref()
            .map_or(&[][..], |current| &current.subtitles);
        let mut tracks = playback.tracks.iter();
        let track = tracks.find(|track| track.kind == TrackKind::Subtitle && track.id == id);
        // Už načtené titulky z doplňku jsou stopa jen do konce přehrávání.
        let offered = track.filter(|track| {
            (0..offers.len()).any(|index| {
                offers[index].1.lang == track.lang && offer_name(offers, index) == track.title
            })
        });
        match offered {
            Some(track) => Subtitles::Offered {
                name: track.title.clone(),
                lang: track.lang.clone(),
            },
            None => Subtitles::Track(self.picked(TrackKind::Subtitle, id)),
        }
    }

    pub fn subtitles_from_file(self: &Rc<Self>) {
        let turn = self.playback.borrow().turn;
        self.spawn(async move |lumen| {
            let dialog = rfd::AsyncFileDialog::new()
                .add_filter("Titulky", &["srt", "vtt", "ass", "ssa", "sub"]);
            let Some(file) = lumen.background(dialog.pick_file()).await.flatten() else {
                return;
            };
            if lumen.playback.borrow().turn == turn {
                let path = file.path().to_string_lossy().into_owned();
                lumen
                    .with_player(|player| drop(player.add_subtitles(&path, &file.file_name(), "")));
            }
        });
    }
}

/// Název doplňku; když má v jednom jazyce víc titulků, dostanou od druhých číslo.
fn offer_name(offers: &[(String, Subtitle)], index: usize) -> String {
    let (name, subtitle) = &offers[index];
    let before = offers[..index]
        .iter()
        .filter(|(other, entry)| other == name && entry.lang == subtitle.lang)
        .count();
    if before == 0 {
        name.clone()
    } else {
        format!("{name} {}", before + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitles_carry_the_addon_name() {
        let offer = |addon: &str, lang: &str| {
            let subtitle = serde_json::json!({"url": "https://a.cz", "lang": lang});
            (addon.to_owned(), serde_json::from_value(subtitle).unwrap())
        };
        let offers = [
            offer("Premium", "cze"),
            offer("Premium", "eng"),
            offer("Premium", "cze"),
            offer("Jiné", "cze"),
        ];
        let names: Vec<_> = (0..4).map(|index| offer_name(&offers, index)).collect();
        assert_eq!(names, ["Premium", "Premium", "Premium 2", "Jiné"]);
    }

    #[test]
    fn track_numbers_stay_only_with_the_same_source() {
        let last = Release {
            addon: "A".into(),
            text: "film".into(),
            audio: Some(Picked {
                id: Some(2),
                lang: "cze".into(),
            }),
            ..Default::default()
        };
        let json = serde_json::to_string(&last).unwrap();
        for (text, id) in [("film", Some(2)), ("jiný", None)] {
            let mut now = Release {
                addon: "A".into(),
                text: text.into(),
                ..Default::default()
            };
            now.inherit(serde_json::from_str(&json).unwrap());
            let audio = now.audio.unwrap();
            assert_eq!((audio.id, audio.lang.as_str()), (id, "cze"));
        }
    }

    #[test]
    fn formats_time() {
        assert_eq!(clock(5.9), "0:05");
        assert_eq!(clock(605.0), "10:05");
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(clock(-1.0), "0:00");
    }
}
