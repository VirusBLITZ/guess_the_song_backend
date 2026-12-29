use std::{
    collections::BTreeMap,
    io,
    path::Path,
    process::{Command, Stdio},
    sync::RwLock,
    thread,
};

use once_cell::sync::Lazy;
use rand::seq::SliceRandom;
use serde::Deserialize;

use crate::model::{
    search_result::SearchResult,
    song::{GettingSongError, Song},
};

pub const SONGS_DIR: &str = "songs_cache";
const MAX_SUGGESTIONS: usize = 6;
/// how many songs get added at once from a channel or playlist
const SONGS_PER_COLLECTION: usize = 5;
/// the songs from a channel or playlist are picked from its top n
const COLLECTION_POOL_SIZE: usize = 30;
/// youtube intermittently answers downloads with a 403, trying again resolves it
const DOWNLOAD_ATTEMPTS: usize = 2;

/// The fields of a yt-dlp entry that we ask for in [`ENTRY_TEMPLATE`]
#[derive(Deserialize)]
struct Entry {
    id: String,
    title: Option<String>,
    channel: Option<String>,
    uploader: Option<String>,
    /// set instead of `channel` for the videos of a channel
    playlist_channel: Option<String>,
    view_count: Option<u64>,
    ie_key: Option<String>,
}

const ENTRY_TEMPLATE: &str = "%(.{id,title,channel,uploader,playlist_channel,view_count,ie_key})j";

impl Entry {
    fn into_song(self) -> Option<Song> {
        Some(Song {
            id: self.id,
            title: self.title?,
            artist: self
                .channel
                .or(self.uploader)
                .or(self.playlist_channel)
                .unwrap_or_default(),
        })
    }
}

#[derive(Debug, PartialEq)]
enum SourceKind {
    Video,
    Channel,
    Playlist,
}

impl SourceKind {
    /// Ids come from the clients and end up in urls and file paths, so
    /// anything that doesn't look like a youtube id is rejected.
    fn from_id(id: &str) -> Option<Self> {
        if !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
        match id {
            _ if id.len() == 11 => Some(Self::Video),
            _ if id.starts_with("UC") => Some(Self::Channel),
            _ if id.starts_with("PL") => Some(Self::Playlist),
            _ => None,
        }
    }
}

fn yt_dlp() -> Command {
    let mut command = Command::new("yt-dlp");
    command
        .args(["--ignore-config", "--no-warnings", "--socket-timeout", "10"])
        .stdin(Stdio::null());
    command
}

/// Logs the yt-dlp version, nothing works without it
pub fn check_yt_dlp() {
    match Command::new("yt-dlp").arg("--version").output() {
        Ok(out) if out.status.success() => println!(
            "[MUSIC] using yt-dlp {}",
            String::from_utf8_lossy(&out.stdout).trim()
        ),
        Ok(out) => eprintln!(
            "[MUSIC] yt-dlp is not working: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Err(err) => eprintln!("[MUSIC] could not run yt-dlp, is it installed? {}", err),
    }
}

/// Get the metadata of up to `limit` entries behind a url without downloading them
fn fetch_entries(url: &str, limit: usize) -> Result<Vec<Entry>, GettingSongError> {
    let output = yt_dlp()
        .args(["--flat-playlist", "--skip-download", "--playlist-end"])
        .arg(limit.to_string())
        .args(["--print", ENTRY_TEMPLATE, "--", url])
        .output()
        .map_err(GettingSongError::YtDlpNotRunnable)?;

    let entries = parse_entries(&String::from_utf8_lossy(&output.stdout));
    if entries.is_empty() && !output.status.success() {
        return Err(GettingSongError::YtDlpFailed(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    Ok(entries)
}

fn parse_entries(output: &str) -> Vec<Entry> {
    output
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn encode_query(query: &str) -> String {
    query
        .bytes()
        .map(|b| match b {
            b' ' => "+".to_owned(),
            _ if b.is_ascii_alphanumeric() => (b as char).to_string(),
            _ => format!("%{:02X}", b),
        })
        .collect()
}

static QUERY_CACHE: Lazy<RwLock<BTreeMap<String, Vec<SearchResult>>>> =
    Lazy::new(|| RwLock::new(BTreeMap::new()));
static ID_METADATA_CACHE: Lazy<RwLock<BTreeMap<String, Song>>> =
    Lazy::new(|| RwLock::new(BTreeMap::new()));

pub fn get_suggestions(query: &str) -> Result<Vec<SearchResult>, GettingSongError> {
    let query = query.trim_matches('"');
    if let Some(items) = QUERY_CACHE.read().unwrap().get(query) {
        return Ok(items.clone());
    }

    let url = format!(
        "https://www.youtube.com/results?search_query={}",
        encode_query(query)
    );
    // some results are of a kind that can't be added, so request a few more
    let (results, songs) = to_suggestions(fetch_entries(&url, MAX_SUGGESTIONS * 2)?);
    if results.is_empty() {
        return Ok(results);
    }

    ID_METADATA_CACHE
        .write()
        .unwrap()
        .extend(songs.into_iter().map(|song| (song.id.clone(), song)));
    QUERY_CACHE
        .write()
        .unwrap()
        .insert(query.to_owned(), results.clone());

    Ok(results)
}

/// Returns the suggestions and the metadata of the videos among them
fn to_suggestions(entries: Vec<Entry>) -> (Vec<SearchResult>, Vec<Song>) {
    let mut results = vec![];
    let mut songs = vec![];
    for entry in entries {
        if results.len() == MAX_SUGGESTIONS {
            break;
        }
        let is_video = entry.ie_key.as_deref() == Some("Youtube");
        let type_ = match SourceKind::from_id(&entry.id) {
            Some(SourceKind::Video) if is_video => "video",
            Some(SourceKind::Channel) => "channel",
            Some(SourceKind::Playlist) => "playlist",
            _ => continue, // e.g. auto generated mixes
        };
        let Some(song) = entry.into_song() else {
            continue;
        };
        results.push(SearchResult {
            name: song.title.clone(),
            id: song.id.clone(),
            r#type: type_.to_owned(),
        });
        if is_video {
            songs.push(song);
        }
    }
    (results, songs)
}

fn get_metadata(id: &str) -> Result<Song, GettingSongError> {
    if let Some(song) = ID_METADATA_CACHE.read().unwrap().get(id) {
        return Ok(song.clone());
    }

    let song = fetch_entries(&format!("https://www.youtube.com/watch?v={}", id), 1)?
        .into_iter()
        .find_map(Entry::into_song)
        .ok_or(GettingSongError::NoSongsFound)?;
    ID_METADATA_CACHE
        .write()
        .unwrap()
        .insert(id.to_owned(), song.clone());
    Ok(song)
}

fn get_channel_songs(id: &str) -> Result<Vec<Song>, GettingSongError> {
    let url = format!("https://www.youtube.com/channel/{}/videos", id);
    // yt-dlp only lists the newest videos first, so look for the popular ones ourselves
    let mut entries = fetch_entries(&url, 100)?;
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.view_count));
    Ok(entries
        .into_iter()
        .filter_map(Entry::into_song)
        .take(COLLECTION_POOL_SIZE)
        .collect())
}

fn get_playlist_songs(id: &str) -> Result<Vec<Song>, GettingSongError> {
    let url = format!("https://www.youtube.com/playlist?list={}", id);
    Ok(fetch_entries(&url, COLLECTION_POOL_SIZE)?
        .into_iter()
        .filter_map(Entry::into_song)
        .collect())
}

/// Download a few random songs out of the given ones
fn download_some(mut songs: Vec<Song>) -> Result<Vec<Song>, GettingSongError> {
    songs.shuffle(&mut rand::thread_rng());
    let target = songs.len().min(SONGS_PER_COLLECTION);
    let replacements = songs.split_off(target);

    let downloads: Vec<_> = songs
        .into_iter()
        .map(|song| thread::spawn(move || download_song(&song.id).map(|_| song)))
        .collect();
    let mut downloaded: Vec<Song> = downloads
        .into_iter()
        .filter_map(|download| download.join().ok()?.ok())
        .collect();

    // make up for the ones that failed
    for song in replacements.into_iter().take(SONGS_PER_COLLECTION) {
        if downloaded.len() == target {
            break;
        }
        if download_song(&song.id).is_ok() {
            downloaded.push(song);
        }
    }

    if downloaded.is_empty() {
        return Err(GettingSongError::NoSongsFound);
    }
    Ok(downloaded)
}

/// Ensure that the audio for the video id is in the songs cache
fn download_song(id: &str) -> Result<(), GettingSongError> {
    let songs_dir = Path::new(SONGS_DIR);
    let song_path = songs_dir.join(id);

    for _ in 0..DOWNLOAD_ATTEMPTS {
        if song_path.exists() {
            return Ok(());
        }
        let status = yt_dlp()
            .current_dir(songs_dir)
            .args([
                "--quiet",
                "-f",
                // prefer a lower quality over skipping the song because of its size
                "bestaudio[acodec=opus][filesize<6000K]/bestaudio[acodec=opus]",
                "--max-filesize",
                "6000k",
                "-o",
                "%(id)s",
                "--",
            ])
            .arg(format!("https://www.youtube.com/watch?v={}", id))
            .status()
            .map_err(GettingSongError::YtDlpNotRunnable)?;
        if status.success() {
            break;
        }
        eprintln!("[MUSIC] yt-dlp download of {} failed: {}", id, status);
    }

    // yt-dlp also succeeds when it skips a file that is too large
    if !song_path.exists() {
        return Err(GettingSongError::DownloadFailed(io::Error::new(
            io::ErrorKind::NotFound,
            "file not found",
        )));
    }
    println!("[MUSIC] downloaded {}", id);
    Ok(())
}

#[derive(Debug)]
pub enum OneOrMoreSongs {
    One(Song),
    More(Vec<Song>),
}

pub fn get_one_or_more_songs_from_id(id: &str) -> Result<OneOrMoreSongs, GettingSongError> {
    match SourceKind::from_id(id).ok_or(GettingSongError::InvalidId)? {
        SourceKind::Video => {
            let song = get_metadata(id)?;
            download_song(id)?;
            Ok(OneOrMoreSongs::One(song))
        }
        SourceKind::Channel => Ok(OneOrMoreSongs::More(download_some(get_channel_songs(id)?)?)),
        SourceKind::Playlist => Ok(OneOrMoreSongs::More(download_some(get_playlist_songs(
            id,
        )?)?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_the_kind_of_an_id() {
        let kind = SourceKind::from_id;
        assert_eq!(kind("dQw4w9WgXcQ"), Some(SourceKind::Video));
        assert_eq!(kind("-K6vbk0Rwek"), Some(SourceKind::Video));
        // a video id may start like a playlist id
        assert_eq!(kind("PLw4w9WgXcQ"), Some(SourceKind::Video));
        assert_eq!(kind("UC_kRDKYrUlrbtrSiyu5Tflg"), Some(SourceKind::Channel));
        assert_eq!(kind("PLCD0445C57F2B7F41"), Some(SourceKind::Playlist));
    }

    #[test]
    fn rejects_everything_that_is_not_an_id() {
        for id in [
            "",
            "x",
            "ü",
            "../main.rs",
            "../../a.txt",
            "http://a.bc",
            "PL/../../etc/passwd",
            "https://example.com/video",
            "RDdQw4w9WgXcQ",
        ] {
            assert_eq!(SourceKind::from_id(id), None, "{id}");
        }
    }

    #[test]
    fn encodes_queries() {
        assert_eq!(encode_query("daft punk"), "daft+punk");
        assert_eq!(encode_query("a&b=c#ü"), "a%26b%3Dc%23%C3%BC");
    }

    #[test]
    fn converts_search_results() {
        let entries = parse_entries(
            r#"{"id": "UCuAXFkgsw1L7xaCfnd5JJOw", "title": "Rick Astley", "channel": "Rick Astley", "ie_key": "YoutubeTab"}
{"id": "RDm1k3Cpke4yU", "title": "Mix - Rick Astley", "ie_key": "YoutubeTab"}
not json
{"id": "dQw4w9WgXcQ", "title": "Never Gonna Give You Up", "channel": "Rick Astley", "ie_key": "Youtube", "view_count": 1}"#,
        );
        let (results, songs) = to_suggestions(entries);
        assert_eq!(
            serde_json::to_string(&results).unwrap(),
            r#"[{"name":"Rick Astley","id":"UCuAXFkgsw1L7xaCfnd5JJOw","type":"channel"},{"name":"Never Gonna Give You Up","id":"dQw4w9WgXcQ","type":"video"}]"#
        );
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].artist, "Rick Astley");
    }

    #[test]
    fn uses_the_channel_name_for_channel_videos() {
        let mut entries = parse_entries(
            r#"{"id": "4uPCwfHYAlk", "title": "Hold Me In Your Arms", "playlist_channel": "Rick Astley"}"#,
        );
        let song = entries.remove(0).into_song().unwrap();
        assert_eq!(song.artist, "Rick Astley");
    }
}
