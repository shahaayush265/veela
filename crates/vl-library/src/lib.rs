//! SQLite WAL + FTS5 instant media library, folder indexer, smart playlists,
//! resume positions, bookmarks, and per-file playback memory.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

/// Errors produced by the SQLite media index.
#[derive(Debug, Error)]
pub enum LibraryError {
    #[error("sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Indexed library row surfaced inside the virtualized drawer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryEntry {
    pub id: i64,
    pub path: String,
    pub title: String,
    pub folder: String,
    pub ext: String,
    pub duration_us: Option<i64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub file_size: u64,
    pub last_played_unix: i64,
    pub play_count: u32,
}

/// Saved per-file playback state restored automatically on reopen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackMemory {
    pub path: String,
    pub resume_us: i64,
    pub primary_sub: Option<String>,
    pub secondary_sub: Option<String>,
    pub sub_delay_ms: i64,
    pub speed: f64,
}

/// Predefined dynamic smart-playlist filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmartPlaylist {
    All,
    RecentlyPlayed,
    ContinueWatching,
    HighRes4k,
    AudioOnly,
}

/// Timestamped bookmark inside a media file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: i64,
    pub path: String,
    pub position_us: i64,
    pub label: String,
}

const SCHEMA_SQL: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS media_items (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    folder TEXT NOT NULL,
    ext TEXT NOT NULL,
    duration_us INTEGER,
    width INTEGER,
    height INTEGER,
    video_codec TEXT,
    audio_codec TEXT,
    file_size INTEGER NOT NULL DEFAULT 0,
    mtime_unix INTEGER NOT NULL DEFAULT 0,
    last_played_unix INTEGER NOT NULL DEFAULT 0,
    play_count INTEGER NOT NULL DEFAULT 0
);

CREATE VIRTUAL TABLE IF NOT EXISTS media_fts USING fts5(
    title,
    path,
    video_codec,
    audio_codec,
    content='media_items',
    content_rowid='id'
);

CREATE TRIGGER IF NOT EXISTS media_ai AFTER INSERT ON media_items BEGIN
    INSERT INTO media_fts(rowid, title, path, video_codec, audio_codec)
    VALUES (new.id, new.title, new.path, coalesce(new.video_codec, ''), coalesce(new.audio_codec, ''));
END;

CREATE TRIGGER IF NOT EXISTS media_ad AFTER DELETE ON media_items BEGIN
    INSERT INTO media_fts(media_fts, rowid, title, path, video_codec, audio_codec)
    VALUES ('delete', old.id, old.title, old.path, coalesce(old.video_codec, ''), coalesce(old.audio_codec, ''));
END;

CREATE TRIGGER IF NOT EXISTS media_au AFTER UPDATE ON media_items BEGIN
    INSERT INTO media_fts(media_fts, rowid, title, path, video_codec, audio_codec)
    VALUES ('delete', old.id, old.title, old.path, coalesce(old.video_codec, ''), coalesce(old.audio_codec, ''));
    INSERT INTO media_fts(rowid, title, path, video_codec, audio_codec)
    VALUES (new.id, new.title, new.path, coalesce(new.video_codec, ''), coalesce(new.audio_codec, ''));
END;

CREATE TABLE IF NOT EXISTS playback_memory (
    path TEXT PRIMARY KEY,
    resume_us INTEGER NOT NULL DEFAULT 0,
    primary_sub TEXT,
    secondary_sub TEXT,
    sub_delay_ms INTEGER NOT NULL DEFAULT 0,
    speed REAL NOT NULL DEFAULT 1.0,
    updated_unix INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS bookmarks (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL,
    position_us INTEGER NOT NULL,
    label TEXT NOT NULL,
    created_unix INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_media_last_played ON media_items(last_played_unix DESC);
CREATE INDEX IF NOT EXISTS idx_media_folder ON media_items(folder);
"#;

/// Returns true if `path` has a recognized video, audio, or playable media-archive extension.
pub fn is_media_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mkv"
            | "mp4"
            | "mov"
            | "avi"
            | "webm"
            | "flv"
            | "ts"
            | "m2ts"
            | "m4v"
            | "wmv"
            | "ogv"
            | "mp3"
            | "flac"
            | "wav"
            | "opus"
            | "ogg"
            | "m4a"
            | "aac"
            | "ape"
            | "wma"
            | "zip"
            | "tar"
    )
}

/// Returns true if `ext` (lowercase, no dot) belongs to audio-only formats.
pub fn is_audio_ext(ext: &str) -> bool {
    matches!(
        ext,
        "mp3" | "flac" | "wav" | "opus" | "ogg" | "m4a" | "aac" | "ape" | "wma"
    )
}

/// Persistent SQLite WAL + FTS5 library handle.
#[derive(Debug)]
pub struct MediaLibrary {
    conn: Connection,
}

impl MediaLibrary {
    /// Opens or initializes the library database at `db_path`.
    pub fn open(db_path: &Path) -> Result<Self, LibraryError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self { conn })
    }

    /// Creates an in-memory database (ideal for tests).
    pub fn open_in_memory() -> Result<Self, LibraryError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self { conn })
    }

    /// Default database location (`$XDG_DATA_HOME/veela/library.db`,
    /// `$HOME/.local/share/veela/library.db`, or `%LOCALAPPDATA%\veela\library.db` / `%USERPROFILE%`).
    pub fn default_db_path() -> Option<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("veela").join("library.db"));
        }
        #[cfg(target_os = "windows")]
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(local).join("veela").join("library.db"));
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(home).join(".local/share/veela/library.db"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(local).join("veela").join("library.db"));
        }
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".local/share/veela/library.db"))
    }

    /// Recursively indexes media files inside `root` in a single batched transaction.
    pub fn index_folder(&mut self, root: &Path) -> Result<usize, LibraryError> {
        let mut files = Vec::new();
        collect_media_files(root, &mut files);
        let tx = self.conn.transaction()?;
        let mut count = 0usize;
        for path in files {
            let meta = std::fs::metadata(&path).ok();
            let file_size = meta.as_ref().map(|m| m.len() as i64).unwrap_or(0);
            let mtime = meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let title = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Media")
                .to_string();
            let folder = path
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            let path_str = path.to_string_lossy().into_owned();

            tx.execute(
                "INSERT INTO media_items(path, title, folder, ext, file_size, mtime_unix)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(path) DO UPDATE SET
                   title = excluded.title,
                   folder = excluded.folder,
                   ext = excluded.ext,
                   file_size = excluded.file_size,
                   mtime_unix = excluded.mtime_unix",
                params![path_str, title, folder, ext, file_size, mtime],
            )?;
            count += 1;
        }
        tx.commit()?;
        Ok(count)
    }

    /// Upserts enriched metadata after a file is probed or played.
    #[allow(clippy::too_many_arguments)]
    pub fn record_probe(
        &mut self,
        path: &Path,
        title: &str,
        duration_us: Option<i64>,
        width: Option<u32>,
        height: Option<u32>,
        video_codec: Option<&str>,
        audio_codec: Option<&str>,
    ) -> Result<(), LibraryError> {
        let now = now_unix();
        let path_str = path.to_string_lossy().into_owned();
        let folder = path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let file_size = std::fs::metadata(path).map(|m| m.len() as i64).unwrap_or(0);
        self.conn.execute(
            "INSERT INTO media_items(
                path, title, folder, ext, duration_us, width, height,
                video_codec, audio_codec, file_size, last_played_unix, play_count
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1)
             ON CONFLICT(path) DO UPDATE SET
                title = excluded.title,
                duration_us = excluded.duration_us,
                width = excluded.width,
                height = excluded.height,
                video_codec = excluded.video_codec,
                audio_codec = excluded.audio_codec,
                last_played_unix = excluded.last_played_unix,
                play_count = media_items.play_count + 1",
            params![
                path_str,
                title,
                folder,
                ext,
                duration_us,
                width.map(i64::from),
                height.map(i64::from),
                video_codec,
                audio_codec,
                file_size,
                now
            ],
        )?;
        Ok(())
    }

    /// Instant SQLite FTS5 prefix search across title, path, video codec, and audio codec.
    pub fn search_fts(&self, query: &str, limit: usize) -> Result<Vec<LibraryEntry>, LibraryError> {
        let fts_query = build_fts_query(query);
        if fts_query.is_empty() {
            return self.list_playlist(SmartPlaylist::All, limit);
        }
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.path, m.title, m.folder, m.ext, m.duration_us, m.width, m.height,
                    m.video_codec, m.audio_codec, m.file_size, m.last_played_unix, m.play_count
             FROM media_fts f
             JOIN media_items m ON m.id = f.rowid
             WHERE media_fts MATCH ?1
             ORDER BY bm25(media_fts), m.last_played_unix DESC
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![fts_query, limit as i64], map_entry)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Queries a dynamic smart playlist.
    pub fn list_playlist(
        &self,
        playlist: SmartPlaylist,
        limit: usize,
    ) -> Result<Vec<LibraryEntry>, LibraryError> {
        let sql = match playlist {
            SmartPlaylist::All => {
                "SELECT id, path, title, folder, ext, duration_us, width, height,
                        video_codec, audio_codec, file_size, last_played_unix, play_count
                 FROM media_items ORDER BY title COLLATE NOCASE ASC LIMIT ?1"
            }
            SmartPlaylist::RecentlyPlayed => {
                "SELECT id, path, title, folder, ext, duration_us, width, height,
                        video_codec, audio_codec, file_size, last_played_unix, play_count
                 FROM media_items WHERE last_played_unix > 0
                 ORDER BY last_played_unix DESC LIMIT ?1"
            }
            SmartPlaylist::ContinueWatching => {
                "SELECT m.id, m.path, m.title, m.folder, m.ext, m.duration_us, m.width, m.height,
                        m.video_codec, m.audio_codec, m.file_size, m.last_played_unix, m.play_count
                 FROM media_items m
                 JOIN playback_memory p ON p.path = m.path
                 WHERE p.resume_us > 5000000
                   AND (m.duration_us IS NULL OR p.resume_us < (m.duration_us * 97 / 100))
                 ORDER BY p.updated_unix DESC LIMIT ?1"
            }
            SmartPlaylist::HighRes4k => {
                "SELECT id, path, title, folder, ext, duration_us, width, height,
                        video_codec, audio_codec, file_size, last_played_unix, play_count
                 FROM media_items WHERE coalesce(width, 0) >= 3840 OR coalesce(height, 0) >= 2160
                 ORDER BY title COLLATE NOCASE ASC LIMIT ?1"
            }
            SmartPlaylist::AudioOnly => {
                "SELECT id, path, title, folder, ext, duration_us, width, height,
                        video_codec, audio_codec, file_size, last_played_unix, play_count
                 FROM media_items
                 WHERE ext IN ('mp3','flac','wav','opus','ogg','m4a','aac','ape','wma')
                 ORDER BY title COLLATE NOCASE ASC LIMIT ?1"
            }
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt
            .query_map(params![limit as i64], map_entry)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Saves per-file resume timestamp, subtitle paths, subtitle delay, and speed.
    pub fn save_memory(&self, mem: &PlaybackMemory) -> Result<(), LibraryError> {
        self.conn.execute(
            "INSERT INTO playback_memory(path, resume_us, primary_sub, secondary_sub, sub_delay_ms, speed, updated_unix)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(path) DO UPDATE SET
               resume_us = excluded.resume_us,
               primary_sub = excluded.primary_sub,
               secondary_sub = excluded.secondary_sub,
               sub_delay_ms = excluded.sub_delay_ms,
               speed = excluded.speed,
               updated_unix = excluded.updated_unix",
            params![
                mem.path,
                mem.resume_us.max(0),
                mem.primary_sub,
                mem.secondary_sub,
                mem.sub_delay_ms,
                mem.speed,
                now_unix(),
            ],
        )?;
        Ok(())
    }

    /// Loads saved per-file resume & subtitle memory if present.
    pub fn load_memory(&self, path: &str) -> Result<Option<PlaybackMemory>, LibraryError> {
        self.conn
            .query_row(
                "SELECT path, resume_us, primary_sub, secondary_sub, sub_delay_ms, speed
                 FROM playback_memory WHERE path = ?1",
                params![path],
                |row| {
                    Ok(PlaybackMemory {
                        path: row.get(0)?,
                        resume_us: row.get(1)?,
                        primary_sub: row.get(2)?,
                        secondary_sub: row.get(3)?,
                        sub_delay_ms: row.get(4)?,
                        speed: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    /// Lists recently played media files (most recent first).
    pub fn list_recent(&self, limit: usize) -> Result<Vec<LibraryEntry>, LibraryError> {
        self.list_playlist(SmartPlaylist::RecentlyPlayed, limit)
    }

    /// Clears recent playback history timestamps without deleting indexed library entries.
    pub fn clear_recent(&self) -> Result<(), LibraryError> {
        self.conn.execute(
            "UPDATE media_items SET last_played_unix = 0, play_count = 0",
            [],
        )?;
        Ok(())
    }

    /// Adds a timestamped bookmark.
    pub fn add_bookmark(
        &self,
        path: &str,
        position_us: i64,
        label: &str,
    ) -> Result<(), LibraryError> {
        self.conn.execute(
            "INSERT INTO bookmarks(path, position_us, label, created_unix) VALUES (?1, ?2, ?3, ?4)",
            params![path, position_us.max(0), label, now_unix()],
        )?;
        Ok(())
    }

    /// Lists bookmarks saved for `path` ordered by timestamp ascending.
    pub fn list_bookmarks(&self, path: &str) -> Result<Vec<Bookmark>, LibraryError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, position_us, label FROM bookmarks WHERE path = ?1 ORDER BY position_us ASC",
        )?;
        let rows = stmt
            .query_map(params![path], |row| {
                Ok(Bookmark {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    position_us: row.get(2)?,
                    label: row.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Deletes a bookmark by ID.
    pub fn delete_bookmark(&self, id: i64) -> Result<(), LibraryError> {
        self.conn
            .execute("DELETE FROM bookmarks WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Total number of indexed media entries.
    pub fn count(&self) -> Result<usize, LibraryError> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM media_items", [], |r| r.get(0))?;
        Ok(n.max(0) as usize)
    }

    /// Seeds `n` synthetic media rows in a single transaction for FTS5 scale benchmarking.
    pub fn seed_synthetic_entries(&mut self, n: usize) -> Result<usize, LibraryError> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO media_items(path, title, folder, ext, duration_us, width, height, video_codec, audio_codec, file_size)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            for i in 0..n {
                let (title, vcodec, w, h) = if i % 2_000 == 42 {
                    ("Interstellar 4K Remux", "hevc", 3840_i64, 2160_i64)
                } else {
                    ("Episode Archive Clip", "h264", 1920_i64, 1080_i64)
                };
                stmt.execute(params![
                    format!("/media/batch_{}/item_{i}.mkv", i / 1000),
                    format!("{title} {i}"),
                    format!("/media/batch_{}", i / 1000),
                    "mkv",
                    3_600_000_000_i64,
                    w,
                    h,
                    vcodec,
                    "opus",
                    100_000_000_i64,
                ])?;
            }
        }
        tx.commit()?;
        Ok(n)
    }
}

fn map_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<LibraryEntry> {
    Ok(LibraryEntry {
        id: row.get(0)?,
        path: row.get(1)?,
        title: row.get(2)?,
        folder: row.get(3)?,
        ext: row.get(4)?,
        duration_us: row.get(5)?,
        width: row.get::<_, Option<i64>>(6)?.map(|v| v as u32),
        height: row.get::<_, Option<i64>>(7)?.map(|v| v as u32),
        video_codec: row.get(8)?,
        audio_codec: row.get(9)?,
        file_size: row.get::<_, i64>(10)?.max(0) as u64,
        last_played_unix: row.get(11)?,
        play_count: row.get::<_, i64>(12)?.max(0) as u32,
    })
}

fn build_fts_query(raw: &str) -> String {
    raw.split_whitespace()
        .filter_map(|tok| {
            let cleaned: String = tok
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if cleaned.is_empty() {
                None
            } else {
                Some(format!("\"{cleaned}\"*"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn collect_media_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let hidden = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'));
        if hidden {
            continue;
        }
        if path.is_dir() {
            collect_media_files(&path, out);
        } else if path.is_file() && is_media_extension(&path) {
            out.push(path);
        }
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{MediaLibrary, PlaybackMemory, SmartPlaylist};
    use std::path::Path;

    #[test]
    fn fts5_search_and_resume_memory_work_end_to_end() {
        let mut lib = MediaLibrary::open_in_memory().unwrap();
        lib.record_probe(
            Path::new("/movies/Interstellar_4K_HDR.mkv"),
            "Interstellar 4K HDR",
            Some(10_140_000_000),
            Some(3840),
            Some(2160),
            Some("hevc"),
            Some("truehd"),
        )
        .unwrap();
        lib.record_probe(
            Path::new("/music/Nils_Frahm.flac"),
            "Nils Frahm",
            Some(240_000_000),
            None,
            None,
            None,
            Some("flac"),
        )
        .unwrap();

        let hits = lib.search_fts("inter hev", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Interstellar 4K HDR");

        assert_eq!(
            lib.list_playlist(SmartPlaylist::HighRes4k, 10)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            lib.list_playlist(SmartPlaylist::AudioOnly, 10)
                .unwrap()
                .len(),
            1
        );

        lib.save_memory(&PlaybackMemory {
            path: "/movies/Interstellar_4K_HDR.mkv".into(),
            resume_us: 120_000_000,
            primary_sub: Some("/movies/Interstellar.srt".into()),
            secondary_sub: None,
            sub_delay_ms: -50,
            speed: 1.25,
        })
        .unwrap();

        let mem = lib
            .load_memory("/movies/Interstellar_4K_HDR.mkv")
            .unwrap()
            .unwrap();
        assert_eq!(mem.resume_us, 120_000_000);
        assert_eq!(mem.sub_delay_ms, -50);
        assert_eq!(
            lib.list_playlist(SmartPlaylist::ContinueWatching, 10)
                .unwrap()
                .len(),
            1
        );

        lib.add_bookmark(
            "/movies/Interstellar_4K_HDR.mkv",
            90_000_000,
            "Docking scene",
        )
        .unwrap();
        let bms = lib
            .list_bookmarks("/movies/Interstellar_4K_HDR.mkv")
            .unwrap();
        assert_eq!(bms.len(), 1);
        assert_eq!(bms[0].label, "Docking scene");
        lib.delete_bookmark(bms[0].id).unwrap();
        assert!(
            lib.list_bookmarks("/movies/Interstellar_4K_HDR.mkv")
                .unwrap()
                .is_empty()
        );

        assert_eq!(lib.list_recent(10).unwrap().len(), 2);
        lib.clear_recent().unwrap();
        assert!(lib.list_recent(10).unwrap().is_empty());
    }
}
