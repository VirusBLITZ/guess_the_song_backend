#[derive(Debug)]
#[allow(dead_code)] // the contents are only shown through Debug
pub enum GettingSongError {
    InvalidId,
    NoSongsFound,
    YtDlpNotRunnable(std::io::Error),
    YtDlpFailed(String),
    DownloadFailed(std::io::Error),
}

#[derive(Clone, Debug)]
pub struct Song {
    pub id: String,
    pub title: String,
    pub artist: String,
}

impl PartialEq for Song {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
