use lumen_catalog::{Error, Kind, List, Tmdb};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn serve(reply: fn(&str) -> (u16, &'static str)) -> Tmdb {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buffer = [0; 4096];
            let size = socket.read(&mut buffer).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buffer[..size]).into_owned();
            let (status, body) = reply(request.split(' ').nth(1).unwrap_or_default());
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all((head + body).as_bytes()).await;
        }
    });
    Tmdb::with_base(&base, "klic", true)
}

#[tokio::test]
async fn details_prefer_czech_and_fall_back_to_english() {
    let tmdb = serve(|path| {
        assert!(path.starts_with("/movie/7?language=cs-CZ&") && path.ends_with("&api_key=klic"), "{path}");
        (200, r#"{"id":7,"title":"Noc","overview":"","release_date":"1968-10-04","vote_average":7.64,"runtime":96,
            "backdrop_path":"/b.jpg","poster_path":null,"genres":[{"name":"Horor"}],
            "external_ids":{"imdb_id":"tt0063350"},
            "credits":{"cast":[{"name":"Duane Jones"}],"crew":[{"job":"Writer","name":"X"},{"job":"Director","name":"George A. Romero"}]},
            "images":{"logos":[{"iso_639_1":"en","file_path":"/en.png"},{"iso_639_1":"cs","file_path":"/cs.svg"},{"iso_639_1":"cs","file_path":"/cs.png"}]},
            "translations":{"translations":[{"iso_639_1":"en","data":{"overview":"English text"}}]}}"#)
    })
    .await;
    let details = tmdb.details(Kind::Movie, 7).await.unwrap();
    assert_eq!(details.imdb.as_deref(), Some("tt0063350"));
    assert_eq!(details.item.overview, "English text");
    assert_eq!(
        (
            details.item.year.as_str(),
            details.item.rating.as_str(),
            details.runtime
        ),
        ("1968", "7.6", 96)
    );
    assert_eq!(details.logo, "https://image.tmdb.org/t/p/w500/cs.png");
    assert_eq!(details.directors, ["George A. Romero"]);
    assert_eq!(details.item.poster, "");
}

#[tokio::test]
async fn tile_logo_prefers_the_app_language() {
    let tmdb = serve(|_| (200, r#"{"logos":[{"iso_639_1":null,"file_path":"/x.png"},{"iso_639_1":"en","file_path":"/en.png"}]}"#)).await;
    let logo = tmdb.title_logo(Kind::Series, 7).await.unwrap();
    assert_eq!(logo, "https://image.tmdb.org/t/p/w500/en.png");
    let tmdb = serve(|_| (200, r#"{"logos":[]}"#)).await;
    assert_eq!(tmdb.title_logo(Kind::Movie, 7).await.unwrap(), "");
}

#[tokio::test]
async fn lists_skip_little_known_foreign_titles() {
    let tmdb = serve(|_| {
        (
            200,
            r#"{"results":[
        {"id":1,"title":"A","original_language":"en","vote_count":3},
        {"id":2,"title":"B","original_language":"tr","vote_count":80},
        {"id":3,"title":"C","original_language":"ko","vote_count":18000},
        {"id":4,"title":"D","original_language":"cs","vote_count":1}]}"#,
        )
    })
    .await;
    let ids =
        |items: Vec<lumen_catalog::Item>| items.iter().map(|item| item.id).collect::<Vec<_>>();
    assert_eq!(
        ids(tmdb.list(Kind::Movie, List::Popular, 1).await.unwrap()),
        [1, 3, 4]
    );
    assert_eq!(
        ids(tmdb.genre(Kind::Movie, 18, 1).await.unwrap()),
        [1, 3, 4]
    );
}

#[tokio::test]
async fn search_skips_people() {
    let tmdb = serve(|_| (200, r#"{"results":[{"id":1,"media_type":"person","name":"A"},{"id":2,"media_type":"tv","name":"B","first_air_date":""}]}"#)).await;
    let found = tmdb.search("Pelíšky & spol").await.unwrap();
    assert_eq!(found.len(), 1);
    assert!(found[0].series && found[0].year.is_empty() && found[0].rating.is_empty());
}

#[tokio::test]
async fn a_bad_key_is_named() {
    let tmdb = serve(|_| (401, "{}")).await;
    assert_eq!(
        tmdb.list(Kind::Movie, List::Popular, 1).await.unwrap_err(),
        Error::Key
    );
}

#[tokio::test]
async fn knows_when_the_next_episode_airs() {
    let tmdb = serve(|path| {
        (200, if path.contains("/season/") {
            r#"{"episodes":[{"episode_number":1,"name":"A","air_date":"2026-12-25"},{"episode_number":2,"name":"B","air_date":null}]}"#
        } else {
            r#"{"id":5,"name":"S","next_episode_to_air":{"season_number":1,"episode_number":2,"air_date":"2027-01-01"}}"#
        })
    })
    .await;
    let upcoming = tmdb
        .details(Kind::Series, 5)
        .await
        .unwrap()
        .upcoming
        .unwrap();
    assert_eq!(
        (upcoming.season, upcoming.number, upcoming.date.as_str()),
        (1, 2, "2027-01-01")
    );
    let episodes = tmdb.season(5, 1).await.unwrap();
    assert_eq!(episodes[0].date, "2026-12-25");
    assert_eq!(episodes[1].date, "");
}

#[tokio::test]
async fn catalog_has_no_talk_shows() {
    let tmdb = serve(|path| {
        (200, if path.starts_with("/genre/") {
            r#"{"genres":[{"id":35,"name":"Komedie"},{"id":10767,"name":"Talk"},{"id":10763,"name":"News"}]}"#
        } else {
            r#"{"results":[{"id":1,"name":"A","genre_ids":[35]},{"id":2,"name":"B","genre_ids":[35,10767]},{"id":3,"name":"C","genre_ids":[10763]}]}"#
        })
    })
    .await;
    for list in [List::Popular, List::Trending, List::TopRated] {
        let found = tmdb.list(Kind::Series, list, 1).await.unwrap();
        assert_eq!(found.len(), 1);
    }
    assert_eq!(tmdb.genres(Kind::Series).await.unwrap().len(), 1);
}
