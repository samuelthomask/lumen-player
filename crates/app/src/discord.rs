//! Aktivita „Sleduje“ v Discordu. Mluví jen s Discordem na tomhle počítači, stejně jako první Lumen.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lumen_store::Title;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::watch;
use tokio::time::timeout;

/// Aplikace „Lumen“ na discord.com/developers, není to tajný údaj.
const CLIENT: &str = "1563610052621901894";
const ANSWER: Duration = Duration::from_secs(3);
const RETRY: Duration = Duration::from_secs(15);

const HELLO: u32 = 0;
const FRAME: u32 = 1;

/// Co Discord právě ukazuje, ať se neposílá znovu totéž.
pub struct Shown {
    turn: u64,
    paused: bool,
    /// Při přehrávání čas, kdy by video začalo od nuly, při pauze pozice.
    mark: i64,
    position: i64,
    duration: i64,
}

impl Shown {
    pub fn new(turn: u64, paused: bool, position: f64, duration: f64) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |now| now.as_secs() as i64);
        let (position, duration) = (position.max(0.0) as i64, duration.max(0.0) as i64);
        Self {
            turn,
            paused,
            mark: if paused { position } else { now - position },
            position,
            duration,
        }
    }

    pub fn same(&self, other: &Self) -> bool {
        self.turn == other.turn
            && self.paused == other.paused
            && self.duration == other.duration
            && (self.mark - other.mark).abs() <= 5
    }
}

fn clock(seconds: i64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// Discord bere texty od 2 do 128 bajtů.
fn text(text: &str) -> String {
    if text.len() > 128 {
        return format!("{}...", &text[..text.floor_char_boundary(125)]);
    }
    if text.len() < 2 {
        return format!("{text}  ");
    }
    text.into()
}

pub fn activity(title: &Title, label: &str, shown: &Shown) -> Value {
    let name = if label.is_empty() {
        title.name.clone()
    } else {
        format!("{} - {label}", title.name)
    };
    let picture = [&title.poster, &title.background]
        .into_iter()
        .find(|url| url.starts_with("https://") && url.len() <= 256)
        .map_or("lumen", String::as_str);
    let mut activity = json!({
        "type": 3,
        "details": text(&name),
        "state": "Watching",
        "assets": { "large_image": picture, "large_text": text(&name) },
    });
    if shown.paused {
        activity["state"] = if shown.duration > 0 {
            format!(
                "Paused at {} / {}",
                clock(shown.position),
                clock(shown.duration)
            )
            .into()
        } else {
            "Paused".into()
        };
    } else {
        activity["timestamps"] = json!({ "start": shown.mark });
        if shown.duration > 0 {
            activity["timestamps"]["end"] = (shown.mark + shown.duration).into();
        }
    }
    activity
}

/// Posílá Discordu poslední přání. Když neběží, zkouší to znovu, dokud je co ukazovat.
pub async fn run(mut wanted: watch::Receiver<Option<Value>>) {
    let mut pipe = None;
    loop {
        let activity = wanted.borrow_and_update().clone();
        if pipe.is_none() && activity.is_some() {
            pipe = connect().await;
        }
        if let Some(open) = &mut pipe {
            let message = json!({
                "cmd": "SET_ACTIVITY",
                "args": { "pid": std::process::id(), "activity": activity },
                "nonce": "lumen",
            });
            if talk(open, FRAME, &message).await.is_none() {
                pipe = None;
            }
        }
        let changed = if pipe.is_none() && activity.is_some() {
            timeout(RETRY, wanted.changed()).await.unwrap_or(Ok(()))
        } else {
            wanted.changed().await
        };
        if changed.is_err() {
            return;
        }
    }
}

#[cfg(windows)]
async fn connect() -> Option<tokio::net::windows::named_pipe::NamedPipeClient> {
    use tokio::net::windows::named_pipe::ClientOptions;
    for index in 0..10 {
        let Ok(mut pipe) = ClientOptions::new().open(format!(r"\\.\pipe\discord-ipc-{index}"))
        else {
            continue;
        };
        let hello = json!({ "v": 1, "client_id": CLIENT });
        if let Some(answer) = talk(&mut pipe, HELLO, &hello).await
            && answer["evt"] == "READY"
        {
            return Some(pipe);
        }
    }
    None
}

#[cfg(not(windows))]
async fn connect() -> Option<tokio::io::DuplexStream> {
    let _ = (CLIENT, HELLO);
    None
}

/// Pošle zprávu a přečte odpověď: druh, délka a JSON.
async fn talk(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    kind: u32,
    message: &Value,
) -> Option<Value> {
    let work = async {
        let body = message.to_string().into_bytes();
        let mut frame = kind.to_le_bytes().to_vec();
        frame.extend((body.len() as u32).to_le_bytes());
        frame.extend(body);
        pipe.write_all(&frame).await.ok()?;
        let (kind, size) = (pipe.read_u32_le().await.ok()?, pipe.read_u32_le().await.ok()?);
        if kind != FRAME || size > 1 << 20 {
            return None;
        }
        let mut body = vec![0; size as usize];
        pipe.read_exact(&mut body).await.ok()?;
        serde_json::from_slice(&body).ok()
    };
    timeout(ANSWER, work).await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_what_is_playing() {
        let title = Title {
            name: "Seriál".into(),
            poster: "https://image.tmdb.org/a.jpg".into(),
            ..Default::default()
        };
        let playing = Shown::new(1, false, 60.0, 3600.0);
        let shown = activity(&title, "S1 E2 · Díl", &playing);
        assert_eq!(shown["details"], "Seriál - S1 E2 · Díl");
        assert_eq!(shown["state"], "Watching");
        assert_eq!(shown["assets"]["large_image"], title.poster);
        let time = &shown["timestamps"];
        assert_eq!(
            time["end"].as_i64().unwrap() - time["start"].as_i64().unwrap(),
            3600
        );

        let paused = Shown::new(1, true, 65.0, 3725.0);
        let shown = activity(&Title::default(), "", &paused);
        assert_eq!(shown["state"], "Paused at 01:05 / 01:02:05");
        assert_eq!(shown["assets"]["large_image"], "lumen");
        assert!(shown.get("timestamps").is_none());
        assert!(!playing.same(&paused));
        assert!(playing.same(&Shown::new(1, false, 62.0, 3600.0)));
        assert!(!playing.same(&Shown::new(1, false, 600.0, 3600.0)));
    }

    #[test]
    fn texts_fit_the_limits() {
        assert_eq!(text("A"), "A  ");
        let long = text(&"ž".repeat(100));
        assert!(long.len() <= 128 && long.ends_with("ž..."));
    }

    #[tokio::test]
    async fn frames_carry_kind_and_length() {
        let (mut ours, mut discord) = tokio::io::duplex(1024);
        let answer = async {
            assert_eq!(discord.read_u32_le().await.unwrap(), FRAME);
            let size = discord.read_u32_le().await.unwrap();
            let mut body = vec![0; size as usize];
            discord.read_exact(&mut body).await.unwrap();
            assert_eq!(body, br#"{"a":1}"#);
            discord.write_u32_le(FRAME).await.unwrap();
            discord.write_u32_le(2).await.unwrap();
            discord.write_all(b"{}").await.unwrap();
        };
        let message = json!({ "a": 1 });
        let (reply, ()) = tokio::join!(talk(&mut ours, FRAME, &message), answer);
        assert_eq!(reply, Some(json!({})));
    }
}
