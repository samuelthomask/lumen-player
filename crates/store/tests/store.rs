use lumen_store::{Progress, Store, Title};

fn film(id: &str) -> Title {
    Title {
        kind: "movie".into(),
        id: id.into(),
        name: format!("Film {id}"),
        ..Default::default()
    }
}

fn names(store: &Store) -> Vec<String> {
    store
        .addons()
        .unwrap()
        .into_iter()
        .map(|addon| addon.manifest)
        .collect()
}

#[test]
fn a_new_install_has_no_addons() {
    assert!(Store::in_memory().unwrap().addons().unwrap().is_empty());
}

#[test]
fn addons_keep_order_and_do_not_repeat() {
    let mut store = Store::in_memory().unwrap();
    for name in ["a", "b", "c"] {
        store
            .save_addon(&format!("https://{name}/manifest.json"), name)
            .unwrap();
    }
    store.save_addon("https://b/manifest.json", "b2").unwrap();
    assert_eq!(names(&store), ["a", "b2", "c"]);
    let id = store.addons().unwrap()[2].id;
    store.move_addon(id, true).unwrap();
    assert_eq!(names(&store), ["a", "c", "b2"]);
    store.move_addon(id, true).unwrap();
    store.move_addon(id, true).unwrap();
    assert_eq!(names(&store), ["c", "a", "b2"]);
    store.enable_addon(id, false).unwrap();
    assert!(!store.addons().unwrap()[0].enabled);
    store.remove_addon(id).unwrap();
    assert_eq!(names(&store), ["a", "b2"]);
}

#[test]
fn everything_survives_a_restart_and_keys_are_not_readable() {
    let path = std::env::temp_dir().join(format!("lumen-store-{}.db", std::process::id()));
    {
        let store = Store::open(&path).unwrap();
        store
            .save_addon("https://x/tajny-klic/manifest.json", "{}")
            .unwrap();
        store.set_setting("tmdb", "jiny-klic").unwrap();
        store.add_to_library(&film("tt1")).unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(
        store.addons().unwrap()[0].url,
        "https://x/tajny-klic/manifest.json"
    );
    assert_eq!(store.setting("tmdb").unwrap().as_deref(), Some("jiny-klic"));
    assert!(store.in_library("movie", "tt1").unwrap());
    drop(store);
    if cfg!(windows) {
        let file = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
        assert!(!file.contains("tajny-klic") && !file.contains("jiny-klic"));
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn remembers_where_you_stopped() {
    let store = Store::in_memory().unwrap();
    let mut progress = Progress {
        title: film("tt1"),
        video: "tt1:1:2".into(),
        label: "S1 E2".into(),
        position: 60.0,
        duration: 100.0,
    };
    store.save_progress(&progress).unwrap();
    assert_eq!(
        store.in_progress().unwrap(),
        std::slice::from_ref(&progress)
    );
    assert_eq!(store.position("movie", "tt1", "tt1:1:2").unwrap(), 60.0);
    assert_eq!(store.position("movie", "tt1", "tt1:1:3").unwrap(), 0.0);
    store.clear_progress("movie", "tt1").unwrap();
    assert!(store.in_progress().unwrap().is_empty());
    assert_eq!(store.position("movie", "tt1", "tt1:1:2").unwrap(), 0.0);
    store.save_progress(&progress).unwrap();
    progress.position = 96.0;
    store.save_progress(&progress).unwrap();
    assert!(store.in_progress().unwrap().is_empty());
}

#[test]
fn watched_episodes_can_be_marked_and_unmarked() {
    let mut store = Store::in_memory().unwrap();
    let progress = Progress {
        title: film("tt1"),
        video: "tt1:1:2".into(),
        position: 60.0,
        duration: 100.0,
        ..Default::default()
    };
    assert!(!store.save_progress(&progress).unwrap());
    let videos = ["tt1:1:1".to_owned(), "tt1:1:2".to_owned()];
    store.set_watched("movie", "tt1", &videos, true).unwrap();
    store.set_watched("movie", "tt1", &videos, true).unwrap();
    assert_eq!(store.watched("movie", "tt1").unwrap().len(), 2);
    assert!(store.watched("movie", "tt2").unwrap().is_empty());
    assert!(store.in_progress().unwrap().is_empty());

    store
        .set_watched("movie", "tt1", &videos[..1], false)
        .unwrap();
    let left = store.watched("movie", "tt1").unwrap();
    assert!(left.len() == 1 && left.contains("tt1:1:2"));

    let finished = Progress {
        position: 96.0,
        ..progress
    };
    assert!(store.save_progress(&finished).unwrap());
    assert_eq!(store.today().unwrap().len(), 10);
}

#[test]
fn started_series_stay_until_removed() {
    let store = Store::in_memory().unwrap();
    store.add_started(&film("tt1")).unwrap();
    store.add_started(&film("tt2")).unwrap();
    store.add_started(&film("tt1")).unwrap();
    let ids: Vec<_> = store.started().unwrap();
    assert_eq!(ids, [film("tt1"), film("tt2")]);
    store.remove_started("movie", "tt1").unwrap();
    assert_eq!(store.started().unwrap(), [film("tt2")]);
}

#[test]
fn remembers_the_last_source() {
    let store = Store::in_memory().unwrap();
    assert_eq!(store.source("movie", "tt1").unwrap(), None);
    store.save_source("movie", "tt1", "a").unwrap();
    store.save_source("movie", "tt1", "b").unwrap();
    assert_eq!(store.source("movie", "tt1").unwrap().as_deref(), Some("b"));
}
