//! Společný stav aplikace a napojení rozhraní na jednotlivé části.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use lumen_addons::Client;
use lumen_catalog::{Kind, Tmdb};
use lumen_store::{Store, Title};
use slint::{ComponentHandle, Global, SharedString, Timer, TimerMode, Weak};
use tokio::runtime::Handle;
use tokio::sync::Semaphore;

use crate::addons::Installed;
use crate::browse::Browse;
use crate::detail::Detail;
use crate::images::Images;
use crate::playback::Playback;
use crate::{App, Main, Page, T};

/// Titul tak, jak ho dal katalog, než se otevře jeho stránka.
#[derive(Clone, Default)]
pub struct Entry {
    pub title: Title,
    pub overview: String,
    pub facts: String,
    pub logo: String,
}

pub struct Lumen {
    pub ui: Weak<Main>,
    runtime: Handle,
    pub store: RefCell<Store>,
    pub client: Client,
    pub tmdb: RefCell<Option<Tmdb>>,
    pub images: Rc<Images>,
    pub addons: RefCell<Vec<Installed>>,
    pub entries: RefCell<HashMap<String, Entry>>,
    /// Zjištěné adresy log podle klíče titulu; prázdná = titul logo nemá.
    pub logos: RefCell<HashMap<String, String>>,
    /// Na loga se ptá jen pár dotazů najednou, ať mají přednost řady a detail.
    pub logo_slots: Arc<Semaphore>,
    pub browse: Browse,
    pub detail: RefCell<Detail>,
    pub playback: RefCell<Playback>,
    pub czech: Cell<bool>,
    pages: RefCell<Vec<Page>>,
    toast: Timer,
    pub resize: Timer,
    pub update: RefCell<Option<crate::update::Update>>,
    pub discord: tokio::sync::watch::Sender<Option<serde_json::Value>>,
}

impl Lumen {
    pub fn new(ui: &Main, runtime: Handle) -> Result<Rc<Self>, Box<dyn std::error::Error>> {
        let folder = data_folder();
        std::fs::create_dir_all(&folder)?;
        let store = Store::open(&folder.join("lumen.db"))?;
        let czech = store.setting("language")?.as_deref() != Some("en");
        let detail = Detail::new(&store);
        let (discord, wanted) = tokio::sync::watch::channel(None);
        runtime.spawn(crate::discord::run(wanted));
        Ok(Rc::new(Self {
            ui: ui.as_weak(),
            images: Rc::new(Images::new(runtime.clone())),
            runtime,
            store: RefCell::new(store),
            client: Client::default(),
            tmdb: RefCell::default(),
            addons: RefCell::default(),
            entries: RefCell::default(),
            logos: RefCell::default(),
            logo_slots: Arc::new(Semaphore::new(6)),
            browse: Browse::default(),
            detail: RefCell::new(detail),
            playback: RefCell::new(Playback::new(folder.join("hdr-pending.txt"))),
            czech: Cell::new(czech),
            pages: RefCell::default(),
            toast: Timer::default(),
            resize: Timer::default(),
            update: RefCell::default(),
            discord,
        }))
    }

    pub fn start(self: &Rc<Self>) {
        self.load_look();
        let discord = self.saved(self.store.borrow().setting("discord")).flatten();
        self.app(|app| app.set_discord(discord.as_deref() == Some("1")));
        self.resize_now();
        self.load_addons();
        self.apply_language();
        self.refresh_library();
        self.check_update(false);
    }

    /// Spustí práci mimo vlákno rozhraní a počká na výsledek, aniž by rozhraní stálo.
    pub async fn background<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Option<T> {
        self.runtime.spawn(work).await.ok()
    }

    pub fn start_background<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> tokio::task::JoinHandle<T> {
        self.runtime.spawn(work)
    }

    /// Spustí postup, který smí měnit rozhraní.
    pub fn spawn(self: &Rc<Self>, work: impl AsyncFnOnce(Rc<Self>) + 'static) {
        let lumen = self.clone();
        slint::spawn_local(async move { work(lumen).await }).expect("běží smyčka rozhraní");
    }

    /// Zavolá `f` se stavem rozhraní; po zavření okna nedělá nic.
    pub fn app<R: Default>(&self, f: impl FnOnce(App) -> R) -> R {
        self.ui
            .upgrade()
            .map(|ui| f(ui.global::<App>()))
            .unwrap_or_default()
    }

    pub fn t<'a>(&self, czech: &'a str, english: &'a str) -> &'a str {
        if self.czech.get() { czech } else { english }
    }

    pub fn toast(self: &Rc<Self>, text: &str, bad: bool) {
        self.app(|app| {
            app.set_toast(text.into());
            app.set_toast_bad(bad);
            app.set_toast_on(true);
        });
        let lumen = Rc::downgrade(self);
        self.toast
            .start(TimerMode::SingleShot, Duration::from_secs(6), move || {
                if let Some(lumen) = lumen.upgrade() {
                    lumen.app(|app| app.set_toast_on(false));
                }
            });
    }

    /// Chyba při ukládání nesmí shodit aplikaci, ale uživatel se o ní dozví.
    pub fn saved<T>(self: &Rc<Self>, result: Result<T, lumen_store::Error>) -> Option<T> {
        result
            .map_err(|_| {
                self.toast(
                    self.t(
                        "Data aplikace nejdou uložit nebo přečíst.",
                        "App data cannot be saved or read.",
                    ),
                    true,
                )
            })
            .ok()
    }

    pub fn go(self: &Rc<Self>, page: Page) {
        self.pages.borrow_mut().clear();
        self.app(|app| app.set_page(page));
        self.resize_now();
        match page {
            Page::Home => self.open_stage(),
            Page::Library => self.refresh_library(),
            Page::Discover => self.open_discover(),
            // Hned se dá psát.
            Page::Search => {
                if let Some(ui) = self.ui.upgrade() {
                    ui.invoke_focus_search();
                }
            }
            _ => {}
        }
    }

    /// Otevře stránku, ze které se dá vrátit zpět.
    pub fn push(&self, page: Page) {
        self.app(|app| {
            if app.get_page() != page {
                self.pages.borrow_mut().push(app.get_page());
                app.set_page(page);
            }
        });
        self.resize_now();
    }

    pub fn back(self: &Rc<Self>) {
        let page = self.pages.borrow_mut().pop().unwrap_or(Page::Home);
        self.app(|app| app.set_page(page));
        self.resize_now();
        self.focus_detail();
        self.open_stage();
        self.refresh_library();
    }

    /// Na stránce titulu má fungovat Escape hned, bez klikání.
    pub fn focus_detail(&self) {
        if let Some(ui) = self.ui.upgrade()
            && ui.global::<App>().get_page() == Page::Detail
        {
            ui.invoke_focus_detail();
        }
    }

    /// Když nabídka dorazila při otevřeném detailu, jeviště na ni ještě čeká.
    fn open_stage(&self) {
        if self.app(|app| app.get_page() == Page::Home) {
            self.first_hero();
        }
    }

    fn apply_language(self: &Rc<Self>) {
        if let Some(ui) = self.ui.upgrade() {
            T::get(&ui).set_cs(self.czech.get());
        }
        // Vydaná aplikace má klíč v sobě. Dřív uložený poslouží jen sestavení bez něj.
        let key = option_env!("LUMEN_TMDB_KEY")
            .filter(|key| !key.is_empty())
            .map(str::to_owned)
            .or_else(|| self.saved(self.store.borrow().setting("tmdb")).flatten())
            .filter(|key| !key.is_empty());
        *self.tmdb.borrow_mut() = key.map(|key| tmdb(&key, self.czech.get()));
        self.logos.borrow_mut().clear();
        self.show_filters();
        self.show_languages();
        self.show_subtitle_look();
        self.reload_catalogs();
    }

    pub fn connect(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let app = ui.global::<App>();

        // Volání z rozhraní drží stav jen slabě, jinak by se navzájem nikdy neuvolnily.
        macro_rules! on {
            ($event:ident, |$lumen:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                app.$event(move |$($arg),*| {
                    if let Some($lumen) = weak.upgrade() {
                        $body;
                    }
                });
            }};
        }

        on!(on_go, |lumen, page| lumen.go(page));
        on!(on_back, |lumen| lumen.back());
        on!(on_open, |lumen, key| lumen.open(&key));
        on!(on_resume, |lumen, key| lumen.resume(&key));
        on!(on_set_audio_language, |lumen, id| lumen
            .set_language("audio_language", &id));
        on!(on_set_subtitle_language, |lumen, id| lumen
            .set_language("subtitle_language", &id));
        on!(on_set_subtitle_color, |lumen, id| lumen
            .set_subtitle_look("subtitle_color", &id));
        on!(on_set_subtitle_light, |lumen, id| lumen
            .set_subtitle_look("subtitle_light", &id));
        on!(on_stop_watching, |lumen, key| lumen.stop_watching(&key));
        on!(on_peek, |lumen, tile, on| lumen.peek(tile, on));
        on!(on_show_hero, |lumen, index| lumen.show_hero(index));
        on!(on_next_hero, |lumen| lumen.next_hero());
        on!(on_search, |lumen, text| lumen.search(&text));
        on!(on_choose_kind, |lumen, id| lumen.choose_kind(&id));
        on!(on_choose_catalog, |lumen, id| lumen.choose_catalog(&id));
        on!(on_choose_genre, |lumen, id| lumen.choose_genre(&id));
        on!(on_more, |lumen| lumen.load_found(true));
        on!(on_toggle_library, |lumen| lumen.toggle_library());
        on!(on_choose_season, |lumen, id| lumen.choose_season(&id));
        on!(on_toggle_watched, |lumen, id| lumen.toggle_watched(&id));
        on!(on_toggle_season_watched, |lumen| lumen
            .toggle_season_watched());
        on!(on_play_next, |lumen| lumen.play_next());
        on!(on_hide_next, |lumen| lumen.hide_next());
        on!(on_set_discord, |lumen, on| lumen.set_discord(on));
        on!(on_choose_episode, |lumen, id| lumen.choose_episode(&id));
        on!(on_toggle_filter, |lumen, id| lumen.toggle_filter(&id));
        on!(on_play, |lumen, index| lumen.play_source(index));
        on!(on_open_file, |lumen| lumen.open_file());
        on!(on_add_addons, |lumen, text| lumen.add_addons(&text));
        on!(on_enable_addon, |lumen, id, on| lumen.enable_addon(id, on));
        on!(on_move_addon, |lumen, id, up| lumen.move_addon(id, up));
        on!(on_remove_addon, |lumen, id| lumen.remove_addon(id));
        on!(on_configure_addon, |lumen, id| lumen.configure_addon(id));
        on!(on_toggle_pause, |lumen| lumen.toggle_pause());
        on!(on_seek, |lumen, position| lumen.seek(f64::from(position)));
        on!(on_skip, |lumen, seconds| lumen.skip(f64::from(seconds)));
        on!(on_set_volume, |lumen, volume| lumen.set_volume(volume));
        on!(on_toggle_mute, |lumen| lumen.toggle_mute());
        on!(on_toggle_info, |lumen| lumen.toggle_info());
        on!(on_choose_audio, |lumen, id| lumen.choose_audio(&id));
        on!(on_choose_subtitles, |lumen, id| lumen.choose_subtitles(&id));
        on!(on_subtitles_from_file, |lumen| lumen.subtitles_from_file());
        on!(on_toggle_fullscreen, |lumen| lumen.toggle_fullscreen());
        on!(on_set_look, |lumen, name, value| lumen
            .set_look(&name, value));
        on!(on_reset_look, |lumen| lumen.reset_look());
        on!(on_show_cursor, |lumen, on| lumen.show_cursor(on));
        on!(on_drag_window, |lumen| lumen.drag_window());
        on!(on_minimize_window, |lumen| lumen.minimize_window());
        on!(on_maximize_window, |lumen| lumen.maximize_window());
        on!(on_close_window, |lumen| {
            if let Some(ui) = lumen.ui.upgrade() {
                let _ = ui.hide();
            }
        });
        on!(on_check_update, |lumen| lumen.check_update(true));
        on!(on_install_update, |lumen| lumen.install_update());
        on!(on_hide_update, |lumen| lumen.hide_update());
        on!(on_stop, |lumen| lumen.leave_player());
        on!(on_set_czech, |lumen, czech| {
            lumen.czech.set(czech);
            lumen.saved(
                lumen
                    .store
                    .borrow()
                    .set_setting("language", if czech { "cs" } else { "en" }),
            );
            lumen.apply_language();
        });
    }

    /// Zapamatuje si titul a vrátí klíč, pod kterým ho rozhraní otevře.
    pub fn remember(&self, mut entry: Entry) -> SharedString {
        let key = format!("{}|{}", entry.title.kind, entry.title.id);
        let mut entries = self.entries.borrow_mut();
        // Knihovna logo neukládá, vezme si ho od titulu z katalogu.
        if let Some(known) = entries.get(&key).filter(|_| entry.logo.is_empty()) {
            entry.logo = known.logo.clone();
        }
        entries.insert(key.clone(), entry);
        key.into()
    }

    pub fn kind_name(&self, kind: &str) -> String {
        match Kind::parse(kind) {
            Some(Kind::Movie) => self.t("Filmy", "Movies").into(),
            Some(Kind::Series) => self.t("Seriály", "Series").into(),
            None => {
                let mut letters = kind.chars();
                letters
                    .next()
                    .map(|first| first.to_uppercase().chain(letters).collect())
                    .unwrap_or_default()
            }
        }
    }
}

fn data_folder() -> PathBuf {
    if let Some(folder) = std::env::var_os("LUMEN_DATA") {
        return folder.into();
    }
    std::env::var_os("LOCALAPPDATA")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join("LumenRust")
}

fn tmdb(key: &str, czech: bool) -> Tmdb {
    // Vývojové sestavení se dá namířit na místní testovací server.
    #[cfg(debug_assertions)]
    if let Ok(base) = std::env::var("LUMEN_TMDB_URL") {
        return Tmdb::with_base(&base, key, czech);
    }
    Tmdb::new(key, czech)
}
