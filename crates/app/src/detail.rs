//! Stránka titulu: popis, díly a zdroje z addonů.

use std::collections::HashSet;
use std::rc::Rc;

use lumen_addons::{Error, Meta, Source, Stream};
use lumen_catalog::{Details, Kind, Upcoming};
use lumen_prefs::Prefs;
use lumen_store::{Store, Title};
use slint::{ModelRc, SharedString};

use crate::browse::{choice, facts, model, patch};
use crate::lumen::{Entry, Lumen};
use crate::playback::{Release, Request};
use crate::{Episode, Page, SourceRow};

#[derive(Default)]
pub struct Detail {
    /// Zvýší se s každým otevřeným titulem; odpovědi pro starší se zahodí.
    turn: u64,
    /// Totéž pro hledání zdrojů, které začíná znovu i s každým dílem.
    search: u64,
    pub entry: Entry,
    seasons: Seasons,
    season: u64,
    episodes: Vec<Part>,
    /// ID filmu nebo dílu, pro který se hledají zdroje.
    video: String,
    label: String,
    streams: Vec<(String, Stream)>,
    problems: Vec<String>,
    waiting: usize,
    prefs: Prefs,
    watched: HashSet<String>,
    /// Díl, u kterého se posledně skončilo.
    resume: String,
    /// Hned po výběru filmu nebo dílu se pustí stejný zdroj jako posledně.
    continuing: bool,
    /// Číslo přehrávání, které čeká na zdroj dalšího dílu, a co hrálo předtím.
    autoplay: Option<(u64, Release)>,
}

#[derive(Default)]
enum Seasons {
    #[default]
    None,
    /// Díly se dočítají po sezónách. `base` je začátek ID dílu.
    Tmdb {
        id: u64,
        base: String,
        numbers: Vec<u64>,
    },
    Addon(Vec<Part>),
}

#[derive(Clone, Default)]
pub struct Part {
    pub id: String,
    season: u64,
    number: u64,
    name: String,
    overview: String,
    pub image: String,
    /// Den vydání, prázdný = neznámý.
    date: String,
}

impl Part {
    pub fn label(&self) -> String {
        format!("S{} E{} · {}", self.season, self.number, self.name)
    }

    /// Díl bez data se bere jako vydaný, u starších seriálů data chybí.
    fn is_out(&self, today: &str) -> bool {
        self.date.as_str() <= today
    }
}

/// Díl po `video`, pokud už vyšel. Ze speciálů se do sezón nepřechází.
fn next_part(parts: &[Part], video: &str, today: &str) -> Option<Part> {
    let index = parts.iter().position(|part| part.id == video)?;
    let season = parts[index].season;
    parts[index + 1..]
        .iter()
        .find(|part| part.season == season || season != 0)
        .filter(|part| part.is_out(today))
        .cloned()
}

/// Nejbližší díl, který teprve vyjde. Speciály se nepočítají.
fn first_upcoming(parts: &[Part], today: &str) -> Option<Upcoming> {
    parts
        .iter()
        .filter(|part| part.season != 0 && part.date.as_str() >= today)
        .min_by(|a, b| a.date.cmp(&b.date))
        .map(|part| Upcoming {
            season: part.season,
            number: part.number,
            date: part.date.clone(),
        })
}

/// Zdroj jako posledně: tentýž, jinak stejné vydání, stejný doplněk a kvalita, nebo první v pořadí.
/// Dokud se hledá, bere se jen tentýž nebo stejné vydání.
fn pick(streams: &[(String, Stream)], prefs: &Prefs, last: &Release, done: bool) -> Option<usize> {
    let texts: Vec<_> = streams.iter().map(|(_, stream)| stream.text()).collect();
    let rank = |index: &usize| {
        let (addon, stream) = &streams[*index];
        if *addon != last.addon {
            3
        } else if texts[*index] == last.text {
            0
        } else if !last.group.is_empty() && stream.group() == last.group {
            1
        } else if lumen_prefs::detect_quality(&texts[*index]) == last.quality {
            2
        } else {
            3
        }
    };
    lumen_prefs::apply(&texts, prefs)
        .0
        .into_iter()
        .filter(|index| matches!(streams[*index].1.source(), Source::Direct { .. }))
        .min_by_key(rank)
        .filter(|index| done || rank(index) <= 1)
}

impl Detail {
    pub fn new(store: &Store) -> Self {
        let defaults = Prefs::default();
        let qualities = store.setting("qualities").ok().flatten();
        let prefs = Prefs {
            czech_only: store.setting("czech_only").ok().flatten().as_deref() == Some("1"),
            qualities: qualities
                .map(|list| {
                    list.split(',')
                        .filter_map(|quality| quality.parse().ok())
                        .collect()
                })
                .unwrap_or(defaults.qualities),
        };
        Self {
            prefs,
            ..Default::default()
        }
    }
}

enum Found {
    Tmdb(Kind, u64, Box<Details>),
    Addon(Box<Meta>),
    Nothing,
}

impl Lumen {
    /// Z řady Pokračovat ve sledování se rovnou hraje dál.
    pub fn resume(self: &Rc<Self>, key: &str) {
        self.open(key);
        self.detail.borrow_mut().continuing = true;
    }

    pub fn open(self: &Rc<Self>, key: &str) {
        let Some(entry) = self.entries.borrow().get(key).cloned() else {
            return;
        };
        let turn = {
            let mut detail = self.detail.borrow_mut();
            let (turn, search, prefs) = (detail.turn + 1, detail.search + 1, detail.prefs.clone());
            *detail = Detail {
                turn,
                search,
                prefs,
                entry: entry.clone(),
                ..Default::default()
            };
            turn
        };
        self.app(|app| {
            app.set_title(self.hero(entry.clone()));
            app.set_has_logo(false);
            app.set_genres_text(SharedString::new());
            app.set_cast_text(SharedString::new());
            app.set_directors_text(SharedString::new());
            app.set_upcoming(SharedString::new());
            app.set_season_watched(false);
            app.set_title_watched(false);
            app.set_seasons(ModelRc::default());
            app.set_episodes(ModelRc::default());
            app.set_title_loading(true);
        });
        self.show_in_library();
        self.show_sources();
        // Obrázek z plakátu nebo jeviště se ukáže hned, velký se doplní.
        self.stage_entry(entry.clone(), None);
        self.push(Page::Detail);
        self.focus_detail();

        self.spawn(async move |lumen| {
            let found = lumen.find_title(&entry.title).await;
            if lumen.detail.borrow().turn != turn {
                return;
            }
            lumen.app(|app| app.set_title_loading(false));
            match found {
                Found::Tmdb(kind, id, details) => lumen.show_details(kind, id, *details),
                Found::Addon(meta) => lumen.show_meta(*meta),
                Found::Nothing if entry.title.kind == "series" => {
                    lumen.toast(
                        lumen.t(
                            "Díly se nepodařilo načíst.",
                            "Episodes could not be loaded.",
                        ),
                        true,
                    );
                }
                Found::Nothing => lumen.choose_video(entry.title.id.clone(), String::new()),
            }
        });
    }

    /// Popis z TMDB, a když ho nemá, z prvního addonu, který titul zná.
    async fn find_title(&self, title: &Title) -> Found {
        let tmdb = self.tmdb.borrow().clone();
        if let (Some(tmdb), Some(kind)) = (tmdb, Kind::parse(&title.kind)) {
            let id = title.id.clone();
            let work = async move {
                let (kind, id) = match id.strip_prefix("tmdb:") {
                    Some(id) => (kind, id.parse().ok()?),
                    None if id.starts_with("tt") => tmdb.find(&id).await.ok()??,
                    None => return None,
                };
                Some((kind, id, tmdb.details(kind, id).await.ok()?))
            };
            if let Some((kind, id, details)) = self.background(work).await.flatten() {
                return Found::Tmdb(kind, id, Box::new(details));
            }
        }
        for addon in self.addons_for("meta", &title.kind, &title.id) {
            let (client, kind, id) = (self.client.clone(), title.kind.clone(), title.id.clone());
            let work = async move { client.meta(&addon.url, &kind, &id).await };
            if let Some(Ok(meta)) = self.background(work).await {
                return Found::Addon(Box::new(meta));
            }
        }
        Found::Nothing
    }

    fn show_details(self: &Rc<Self>, kind: Kind, id: u64, details: Details) {
        let mut entry = self.entry_from_item(&details.item);
        // Addony i knihovna znají titul pod IMDb ID.
        if let Some(imdb) = &details.imdb {
            entry.title.id.clone_from(imdb);
        }
        let runtime = if details.runtime > 0 {
            format!("{} min", details.runtime)
        } else {
            String::new()
        };
        let rating = if details.item.rating.is_empty() {
            String::new()
        } else {
            format!("TMDB {}", details.item.rating)
        };
        entry.facts = facts(&[&details.item.year, &runtime, &rating]);
        self.show_entry(
            &entry,
            &details.genres,
            &details.cast,
            &details.directors,
            &details.logo,
        );

        self.show_upcoming(details.upcoming);

        let base = entry.title.id.clone();
        match kind {
            Kind::Movie => self.choose_video(base, String::new()),
            Kind::Series => self.show_seasons(Seasons::Tmdb {
                id,
                base,
                numbers: details.seasons,
            }),
        }
    }

    fn show_meta(self: &Rc<Self>, meta: Meta) {
        let (genres, cast, directors) = (
            meta.genres.clone(),
            meta.cast.clone(),
            meta.director.clone(),
        );
        let (logo, videos) = (meta.logo.clone(), meta.videos.clone());
        let kind = self.detail.borrow().entry.title.kind.clone();
        let entry = self.entry_from_meta(meta, &kind);
        self.show_entry(&entry, &genres, &cast, &directors, &logo);

        if videos.is_empty() || kind == "movie" {
            return self.choose_video(entry.title.id, String::new());
        }
        let mut parts: Vec<_> = videos
            .into_iter()
            .map(|video| Part {
                id: video.id,
                season: video.season.into(),
                number: video.episode.into(),
                name: video.title,
                overview: video.overview,
                image: video.thumbnail,
                date: video.released.chars().take(10).collect(),
            })
            .collect();
        parts.sort_by_key(|part| (part.season, part.number));
        self.show_upcoming(first_upcoming(&parts, &self.today()));
        self.show_seasons(Seasons::Addon(parts));
    }

    fn show_entry(
        self: &Rc<Self>,
        entry: &Entry,
        genres: &[String],
        cast: &[String],
        directors: &[String],
        logo: &str,
    ) {
        let (turn, same_background) = {
            let mut detail = self.detail.borrow_mut();
            let same = detail.entry.title.background == entry.title.background;
            detail.entry = entry.clone();
            (detail.turn, same)
        };
        self.app(|app| {
            app.set_title(self.hero(entry.clone()));
            app.set_genres_text(genres.join(", ").into());
            app.set_cast_text(cast.join(", ").into());
            app.set_directors_text(directors.join(", ").into());
        });
        self.show_in_library();
        self.load_watched();
        if !same_background {
            self.stage_entry(entry.clone(), None);
        }
        if !logo.is_empty() {
            let logo = logo.to_owned();
            self.spawn(async move |lumen| {
                if let Some(image) = lumen.images.large(&logo).await
                    && lumen.detail.borrow().turn == turn
                {
                    lumen.app(|app| {
                        app.set_logo(image);
                        app.set_has_logo(true);
                    });
                }
            });
        }
    }

    // ---------- Knihovna ----------

    fn show_in_library(self: &Rc<Self>) {
        let title = self.detail.borrow().entry.title.clone();
        let known = self
            .saved(self.store.borrow().in_library(&title.kind, &title.id))
            .unwrap_or(false);
        self.app(|app| app.set_in_library(known));
    }

    pub fn toggle_library(self: &Rc<Self>) {
        let title = self.detail.borrow().entry.title.clone();
        let result = {
            let store = self.store.borrow();
            if self.app(|app| app.get_in_library()) {
                store.remove_from_library(&title.kind, &title.id)
            } else {
                store.add_to_library(&title)
            }
        };
        self.saved(result);
        self.show_in_library();
    }

    // ---------- Zhlédnuto a data vydání ----------

    fn today(self: &Rc<Self>) -> String {
        self.saved(self.store.borrow().today()).unwrap_or_default()
    }

    fn date_text(&self, date: &str) -> String {
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let mut parts = date.split('-').map(|part| part.parse::<usize>().unwrap_or(0));
        let (Some(year), Some(month), Some(day)) = (parts.next(), parts.next(), parts.next())
        else {
            return date.into();
        };
        if self.czech.get() {
            return format!("{day}. {month}. {year}");
        }
        let month = MONTHS.get(month.wrapping_sub(1)).unwrap_or(&"");
        format!("{month} {day}, {year}")
    }

    fn show_upcoming(self: &Rc<Self>, upcoming: Option<Upcoming>) {
        let today = self.today();
        let text = upcoming
            .filter(|next| next.date >= today)
            .map(|next| {
                let when = if next.date == today {
                    self.t("dnes", "today").to_owned()
                } else {
                    self.date_text(&next.date)
                };
                format!(
                    "{}: {when} (S{} E{})",
                    self.t("Další díl vyjde", "Next episode airs"),
                    next.season,
                    next.number
                )
            })
            .unwrap_or_default();
        self.app(|app| app.set_upcoming(text.into()));
    }

    pub fn load_watched(self: &Rc<Self>) {
        let title = self.detail.borrow().entry.title.clone();
        let watched = self
            .saved(self.store.borrow().watched(&title.kind, &title.id))
            .unwrap_or_default();
        self.detail.borrow_mut().watched = watched;
        self.show_episodes();
        if self.is_finished() {
            self.saved(self.store.borrow().remove_started(&title.kind, &title.id));
        }
    }

    /// Poslední sezóna je zhlédnutá a žádný další díl není ohlášený.
    fn is_finished(&self) -> bool {
        let detail = self.detail.borrow();
        let last = match &detail.seasons {
            Seasons::None => None,
            Seasons::Tmdb { numbers, .. } => numbers.iter().max().copied(),
            Seasons::Addon(parts) => parts.iter().map(|part| part.season).max(),
        };
        last == Some(detail.season)
            && self.app(|app| app.get_season_watched() && app.get_upcoming().is_empty())
    }

    /// Přepne díl; prázdné `id` je film, který je právě otevřený.
    pub fn toggle_watched(self: &Rc<Self>, id: &str) {
        let (video, on) = {
            let detail = self.detail.borrow();
            let video = if id.is_empty() { &detail.video } else { id };
            (video.to_owned(), !detail.watched.contains(video))
        };
        if !video.is_empty() {
            self.set_watched(&[video], on);
        }
    }

    /// Celá sezóna najednou. Díly, které ještě nevyšly, se vynechají.
    pub fn toggle_season_watched(self: &Rc<Self>) {
        let today = self.today();
        let videos: Vec<_> = {
            let detail = self.detail.borrow();
            let out = detail.episodes.iter().filter(|part| part.is_out(&today));
            out.map(|part| part.id.clone()).collect()
        };
        let on = !self.app(|app| app.get_season_watched());
        self.set_watched(&videos, on);
    }

    fn set_watched(self: &Rc<Self>, videos: &[String], on: bool) {
        let title = self.detail.borrow().entry.title.clone();
        let result = self
            .store
            .borrow_mut()
            .set_watched(&title.kind, &title.id, videos, on);
        self.saved(result);
        if title.kind == "series" {
            let store = self.store.borrow();
            let none = store
                .watched(&title.kind, &title.id)
                .is_ok_and(|watched| watched.is_empty());
            self.saved(if none {
                store.remove_started(&title.kind, &title.id)
            } else {
                store.add_started(&title)
            });
        }
        self.load_watched();
    }

    // ---------- Díly ----------

    fn show_seasons(self: &Rc<Self>, seasons: Seasons) {
        let mut numbers = match &seasons {
            Seasons::None => Vec::new(),
            Seasons::Tmdb { numbers, .. } => numbers.clone(),
            Seasons::Addon(parts) => parts.iter().map(|part| part.season).collect(),
        };
        numbers.sort_unstable();
        numbers.dedup();
        // Speciály (sezóna 0) patří na konec.
        numbers.sort_by_key(|number| *number == 0);

        let title = self.detail.borrow().entry.title.clone();
        let watching = self
            .saved(self.store.borrow().in_progress())
            .unwrap_or_default();
        let last = watching
            .into_iter()
            .find(|entry| entry.title.id == title.id && entry.title.kind == title.kind);
        let resume = last.map(|entry| entry.video).unwrap_or_default();
        let last_season = match &seasons {
            Seasons::Addon(parts) => parts
                .iter()
                .find(|part| part.id == resume)
                .map(|part| part.season),
            _ => season_of(&resume),
        };
        // Kdo má díly zhlédnuté, ale nic rozkoukaného, pokračuje tam, kde přestal.
        let last_season = last_season.or_else(|| {
            let detail = self.detail.borrow();
            let watched = detail.watched.iter();
            watched.filter_map(|video| season_of(video)).max()
        });
        let season = last_season
            .filter(|season| numbers.contains(season))
            .or(numbers.first().copied());

        {
            let mut detail = self.detail.borrow_mut();
            detail.seasons = seasons;
            detail.resume = resume;
        }
        let names = numbers.iter().map(|number| {
            let name = match number {
                0 => self.t("Speciály", "Specials").to_owned(),
                number => format!("{} {number}", self.t("Sezóna", "Season")),
            };
            choice(number.to_string(), name, Some(*number) == season)
        });
        self.app(|app| app.set_seasons(model(names.collect())));
        if let Some(season) = season {
            self.choose_season(&season.to_string());
        }
    }

    pub fn choose_season(self: &Rc<Self>, id: &str) {
        let Ok(season) = id.parse::<u64>() else {
            return;
        };
        self.app(|app| {
            use slint::Model;
            let seasons = app
                .get_seasons()
                .iter()
                .map(|entry| crate::Choice {
                    on: entry.id == id,
                    ..entry
                })
                .collect();
            app.set_seasons(patch(app.get_seasons(), seasons));
            app.set_episodes(ModelRc::default());
        });
        let (turn, remote) = {
            let mut detail = self.detail.borrow_mut();
            detail.season = season;
            match &detail.seasons {
                Seasons::None => return,
                Seasons::Tmdb { id, base, .. } => (detail.turn, Some((*id, base.clone()))),
                Seasons::Addon(parts) => {
                    detail.episodes = parts
                        .iter()
                        .filter(|part| part.season == season)
                        .cloned()
                        .collect();
                    (detail.turn, None)
                }
            }
        };
        let Some((id, base)) = remote else {
            return self.season_ready();
        };
        self.spawn(async move |lumen| {
            let result = lumen.season_parts(id, &base, season).await;
            {
                let mut detail = lumen.detail.borrow_mut();
                // Mezitím mohl uživatel otevřít jiný titul nebo jinou sezónu.
                if detail.turn != turn || detail.season != season {
                    return;
                }
                let Some(episodes) = result else {
                    drop(detail);
                    return lumen.toast(
                        lumen.t(
                            "Díly se nepodařilo načíst.",
                            "Episodes could not be loaded.",
                        ),
                        true,
                    );
                };
                detail.episodes = episodes;
            }
            lumen.season_ready();
        });
    }

    /// Díly jedné sezóny z TMDB. `base` je začátek jejich ID.
    async fn season_parts(&self, id: u64, base: &str, season: u64) -> Option<Vec<Part>> {
        let tmdb = self.tmdb.borrow().clone()?;
        let episodes = self
            .background(async move { tmdb.season(id, season).await })
            .await?
            .ok()?;
        let part = |episode: lumen_catalog::Episode| Part {
            id: format!("{base}:{season}:{}", episode.number),
            season,
            number: episode.number,
            name: episode.name,
            overview: episode.overview,
            image: episode.image,
            date: episode.date,
        };
        Some(episodes.into_iter().map(part).collect())
    }

    /// Najde díl po tom, který se právě přehrává, i když je až v další sezóně.
    pub async fn find_next(self: &Rc<Self>, video: &str) -> Option<Part> {
        let (mut parts, remote) = {
            let detail = self.detail.borrow();
            match &detail.seasons {
                Seasons::None => return None,
                Seasons::Addon(parts) => (parts.clone(), None),
                Seasons::Tmdb { id, base, numbers } => {
                    let season = season_of(video)?;
                    let later = numbers.iter().filter(|number| **number > season).min();
                    let later = later.copied().filter(|_| season != 0);
                    let known = detail.episodes.iter().any(|part| part.id == video);
                    let parts = known.then(|| detail.episodes.clone()).unwrap_or_default();
                    (parts, Some((*id, base.clone(), season, later)))
                }
            }
        };
        if let Some((id, base, season, later)) = remote {
            if parts.is_empty() {
                parts = self.season_parts(id, &base, season).await?;
            }
            if let Some(later) = later
                && parts.last().is_some_and(|part| part.id == video)
            {
                parts.extend(self.season_parts(id, &base, later).await?);
            }
        }
        next_part(&parts, video, &self.today())
    }

    /// Vybere na stránce seriálu další díl, i když je v jiné sezóně.
    pub fn select_part(self: &Rc<Self>, part: &Part) {
        self.choose_video(part.id.clone(), part.label());
        if self.detail.borrow().season != part.season {
            self.choose_season(&part.season.to_string());
        }
    }

    /// Až se najde zdroj vybraného dílu, rovnou se pustí.
    pub fn autoplay(self: &Rc<Self>, turn: u64, last: Release) {
        self.detail.borrow_mut().autoplay = Some((turn, last));
        self.try_autoplay();
    }

    fn try_autoplay(self: &Rc<Self>) {
        let (found, done) = {
            let mut detail = self.detail.borrow_mut();
            let Some((turn, last)) = &detail.autoplay else {
                return;
            };
            // Uživatel mezitím přehrávač zavřel nebo odešel jinam.
            let here = self.app(|app| matches!(app.get_page(), Page::Detail | Page::Player));
            if !here || *turn != self.playback.borrow().turn {
                detail.autoplay = None;
                return;
            }
            let done = detail.waiting == 0;
            let found = pick(&detail.streams, &detail.prefs, last, done);
            if found.is_some() || done {
                detail.autoplay = None;
            }
            (found, done)
        };
        if let Some(index) = found {
            self.play_source(index as i32);
        } else if done {
            if self.app(|app| app.get_page()) == Page::Player {
                self.leave_player();
            }
            self.toast(
                self.t(
                    "Nenašel se zdroj, který jde přehrát.",
                    "No playable source was found.",
                ),
                true,
            );
        }
    }

    /// Ukáže díly a poprvé rovnou vybere rozkoukaný, jinak první nezhlédnutý.
    fn season_ready(self: &Rc<Self>) {
        self.show_episodes();
        let today = self.today();
        // TMDB nejbližší díl u titulu občas neuvádí, i když ho v sezóně má.
        if self.app(|app| app.get_upcoming().is_empty()) {
            let upcoming = first_upcoming(&self.detail.borrow().episodes, &today);
            self.show_upcoming(upcoming);
        }
        let first = {
            let detail = self.detail.borrow();
            if !detail.video.is_empty() {
                return;
            }
            let mut parts = detail.episodes.iter();
            let resumed = parts.clone().find(|part| part.id == detail.resume);
            resumed
                .or_else(|| {
                    parts.find(|part| part.is_out(&today) && !detail.watched.contains(&part.id))
                })
                .or(detail.episodes.first())
                .map(|part| part.id.clone())
        };
        if let Some(id) = first {
            self.choose_episode(&id);
        }
    }

    fn show_episodes(self: &Rc<Self>) {
        let today = self.today();
        let detail = self.detail.borrow();
        let mut out = detail
            .episodes
            .iter()
            .filter(|part| part.is_out(&today))
            .peekable();
        let season_watched =
            out.peek().is_some() && out.all(|part| detail.watched.contains(&part.id));
        let rows = detail.episodes.iter().map(|part| Episode {
            id: part.id.as_str().into(),
            title: format!("{}. {}", part.number, part.name).into(),
            overview: part.overview.replace('\n', " ").into(),
            current: part.id == detail.video,
            watched: detail.watched.contains(&part.id),
            airs: if part.is_out(&today) {
                SharedString::new()
            } else {
                format!(
                    "{} {}",
                    self.t("Vyjde", "Airs"),
                    self.date_text(&part.date)
                )
                .into()
            },
        });
        self.app(|app| {
            app.set_episodes(patch(app.get_episodes(), rows.collect()));
            app.set_season_watched(season_watched);
            app.set_title_watched(detail.watched.contains(&detail.video));
        });
    }

    pub fn choose_episode(self: &Rc<Self>, id: &str) {
        let label = {
            let detail = self.detail.borrow();
            let Some(part) = detail.episodes.iter().find(|part| part.id == id) else {
                return;
            };
            part.label()
        };
        self.choose_video(id.to_owned(), label);
    }

    // ---------- Zdroje ----------

    fn choose_video(self: &Rc<Self>, video: String, label: String) {
        let kind = self.detail.borrow().entry.title.kind.clone();
        let addons = self.addons_for("stream", &kind, &video);
        let search = {
            let mut detail = self.detail.borrow_mut();
            detail.search += 1;
            detail.streams.clear();
            detail.problems.clear();
            detail.waiting = addons.len();
            detail.autoplay = None;
            detail.label = label;
            detail.video.clone_from(&video);
            detail.search
        };
        self.show_episodes();
        self.show_sources();
        for addon in addons {
            let (kind, video) = (kind.clone(), video.clone());
            self.spawn(async move |lumen| {
                let (client, url) = (lumen.client.clone(), addon.url.clone());
                let result = lumen
                    .background(async move { client.streams(&url, &kind, &video).await })
                    .await;
                {
                    let mut detail = lumen.detail.borrow_mut();
                    if detail.search != search {
                        return;
                    }
                    detail.waiting -= 1;
                    let name = addon.manifest.name;
                    match result.unwrap_or(Err(Error::Offline)) {
                        Ok(streams) => detail
                            .streams
                            .extend(streams.into_iter().map(|stream| (name.clone(), stream))),
                        Err(error) => detail
                            .problems
                            .push(format!("{name}: {}", lumen.addon_error(error))),
                    }
                }
                lumen.show_sources();
                lumen.try_autoplay();
            });
        }
        if std::mem::take(&mut self.detail.borrow_mut().continuing) {
            let title = self.detail.borrow().entry.title.clone();
            if let Some(last) = self.last_release(&title) {
                self.toast(
                    self.t(
                        "Pouštím, kde se skončilo…",
                        "Picking up where you left off…",
                    ),
                    false,
                );
                let turn = self.playback.borrow().turn;
                self.autoplay(turn, last);
            }
        }
    }

    fn show_sources(&self) {
        let detail = self.detail.borrow();
        let texts: Vec<_> = detail
            .streams
            .iter()
            .map(|(_, stream)| stream.text())
            .collect();
        let (order, hidden) = lumen_prefs::apply(&texts, &detail.prefs);
        let rows: Vec<_> = order
            .into_iter()
            .map(|index| {
                let (addon, stream) = &detail.streams[index];
                let source = stream.source();
                let quality = match lumen_prefs::detect_quality(&texts[index]) {
                    Some(2160) => "4K".to_owned(),
                    Some(quality) => format!("{quality}p"),
                    None => "–".to_owned(),
                };
                SourceRow {
                    index: index as i32,
                    name: stream.name.replace('\n', " ").into(),
                    details: stream.details().into(),
                    addon: addon.as_str().into(),
                    quality: quality.into(),
                    playable: matches!(source, Source::Direct { .. }),
                    browser: matches!(source, Source::Browser(_)),
                }
            })
            .collect();

        let done = detail.waiting == 0 && !detail.video.is_empty();
        let mut notes = Vec::new();
        if done && detail.streams.is_empty() && detail.problems.is_empty() {
            let asked = self
                .addons_for("stream", &detail.entry.title.kind, &detail.video)
                .len();
            notes.push(if asked == 0 {
                self.t(
                    "Žádný tvůj doplněk zdroje pro tento titul nenabízí.",
                    "None of your addons offers sources for this title.",
                )
                .into()
            } else {
                self.t(
                    "Doplňky k tomuto titulu nic nemají.",
                    "Your addons have nothing for this title.",
                )
                .to_owned()
            });
        }
        if hidden > 0 {
            notes.push(format!(
                "{}: {hidden}",
                self.t("Skryto filtrem", "Hidden by the filter")
            ));
        }
        notes.extend(detail.problems.iter().cloned());
        self.app(|app| {
            app.set_sources(patch(app.get_sources(), rows));
            app.set_sources_note(notes.join("\n").into());
            app.set_sources_loading(detail.waiting > 0);
        });
    }

    pub fn show_filters(&self) {
        let prefs = &self.detail.borrow().prefs;
        let on = |quality| prefs.qualities.contains(&quality);
        let filters = vec![
            choice("2160", "4K", on(2160)),
            choice("1080", "Full HD", on(1080)),
            choice("0", self.t("Nižší", "Lower"), on(0)),
            choice("cz", self.t("Jen CZ", "Czech only"), prefs.czech_only),
        ];
        self.app(|app| app.set_filters(patch(app.get_filters(), filters)));
    }

    pub fn toggle_filter(self: &Rc<Self>, id: &str) {
        let (qualities, czech_only) = {
            let prefs = &mut self.detail.borrow_mut().prefs;
            match id.parse::<u16>() {
                Ok(quality) if prefs.qualities.contains(&quality) => {
                    prefs.qualities.retain(|entry| *entry != quality)
                }
                Ok(quality) => prefs.qualities.push(quality),
                Err(_) => prefs.czech_only = !prefs.czech_only,
            }
            let qualities: Vec<_> = prefs.qualities.iter().map(u16::to_string).collect();
            (qualities.join(","), prefs.czech_only)
        };
        self.saved(self.store.borrow().set_setting("qualities", &qualities));
        self.saved(
            self.store
                .borrow()
                .set_setting("czech_only", if czech_only { "1" } else { "0" }),
        );
        self.show_filters();
        self.show_sources();
    }

    pub fn play_source(self: &Rc<Self>, index: i32) {
        let request = {
            let detail = self.detail.borrow();
            let Some((addon, stream)) = detail.streams.get(index as usize) else {
                return;
            };
            match stream.source() {
                Source::Direct { url, headers } => Ok(Request {
                    url,
                    headers,
                    title: detail.entry.title.clone(),
                    video: detail.video.clone(),
                    label: detail.label.clone(),
                    subtitles: stream
                        .subtitles
                        .iter()
                        .map(|subtitle| (addon.clone(), subtitle.clone()))
                        .collect(),
                    release: Release {
                        addon: addon.clone(),
                        group: stream.group().to_owned(),
                        quality: lumen_prefs::detect_quality(&stream.text()),
                        text: stream.text(),
                        ..Default::default()
                    },
                }),
                other => Err(other),
            }
        };
        match request {
            Ok(request) => self.play(request),
            Err(Source::Browser(url)) => self.open_browser(&url),
            Err(_) => self.toast(
                self.t(
                    "Tenhle zdroj nemá přímý odkaz, takže nejde přehrát.",
                    "This source has no direct link, so it cannot be played.",
                ),
                true,
            ),
        }
    }
}

/// Číslo sezóny z ID dílu, jako je `tt0944947:1:2`.
fn season_of(video: &str) -> Option<u64> {
    video.rsplit(':').nth(1)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(season: u64, number: u64, date: &str) -> Part {
        Part {
            id: format!("tt1:{season}:{number}"),
            season,
            number,
            date: date.into(),
            ..Default::default()
        }
    }

    #[test]
    fn next_episode_crosses_seasons_but_waits_for_release() {
        let parts = [
            part(0, 1, ""),
            part(1, 1, "2026-12-01"),
            part(1, 2, ""),
            part(2, 1, "2026-12-26"),
            part(2, 2, "2027-01-02"),
        ];
        let next = |video| next_part(&parts, video, "2026-12-26").map(|part| part.id);
        assert_eq!(next("tt1:1:1").as_deref(), Some("tt1:1:2"));
        assert_eq!(next("tt1:1:2").as_deref(), Some("tt1:2:1"));
        assert_eq!(next("tt1:2:1"), None);
        assert_eq!(next("tt1:2:2"), None);
        assert_eq!(next("tt1:0:1"), None);
        assert_eq!(next("jiny"), None);
        let upcoming = first_upcoming(&parts, "2026-12-27").unwrap();
        assert_eq!((upcoming.season, upcoming.number), (2, 2));
        assert!(first_upcoming(&parts, "2027-01-03").is_none());
        assert_eq!(season_of("tt1:3:7"), Some(3));
        assert_eq!(season_of("tt1"), None);
    }

    #[test]
    fn next_episode_keeps_the_same_release() {
        let stream = |addon: &str, name: &str, group: &str| {
            let stream = serde_json::json!({"name": name, "url": "https://a.cz/v",
                "behaviorHints": {"bingeGroup": group}});
            (addon.to_owned(), serde_json::from_value(stream).unwrap())
        };
        let mut streams = vec![
            stream("B", "2160p", "x"),
            stream("A", "1080p", ""),
            stream("A", "2160p", "x"),
        ];
        let prefs = Prefs::default();
        let last = |group: &str| Release {
            addon: "A".into(),
            group: group.into(),
            quality: Some(1080),
            ..Default::default()
        };
        assert_eq!(pick(&streams, &prefs, &last("x"), false), Some(2));
        assert_eq!(pick(&streams, &prefs, &last(""), false), None);
        assert_eq!(pick(&streams, &prefs, &last(""), true), Some(1));
        // Stejný zdroj jako posledně má přednost i před stejným vydáním.
        let same = Release {
            text: streams[1].1.text(),
            ..last("x")
        };
        assert_eq!(pick(&streams, &prefs, &same, false), Some(1));
        streams.truncate(1);
        assert_eq!(pick(&streams, &prefs, &last("x"), true), Some(0));
        assert_eq!(pick(&[], &prefs, &last("x"), true), None);
    }
}
