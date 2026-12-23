//! Zero-dependency virtual seekable archive reader for `.tar` and uncompressed (stored) `.zip`
//! media archives — streams movies directly without extracting to disk.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use thiserror::Error;

/// Errors returned when inspecting or streaming an archive entry.
#[derive(Debug, Error)]
pub enum ArchiveError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("unsupported archive format or compression: {0}")]
    Unsupported(String),
    #[error("entry '{0}' not found in archive")]
    NotFound(String),
}

/// Playable entry discovered inside a `.zip` or `.tar` archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntryInfo {
    pub inner_path: String,
    pub data_offset: u64,
    pub size: u64,
    /// True when bytes are stored verbatim (enables O(1) instant seeking).
    pub seekable_stored: bool,
}

/// Bounded zero-extraction `Read + Seek` slice over a stored `.zip` or `.tar` entry.
#[derive(Debug)]
pub struct ArchiveSliceReader {
    file: File,
    base_offset: u64,
    size: u64,
    pos: u64,
}

impl ArchiveSliceReader {
    /// Opens `inner_path` inside `archive_path` for direct O(1) streaming without extraction.
    pub fn open(archive_path: &Path, inner_path: &str) -> Result<Self, ArchiveError> {
        let entries = list_entries(archive_path)?;
        let entry = entries
            .into_iter()
            .find(|e| e.inner_path == inner_path)
            .ok_or_else(|| ArchiveError::NotFound(inner_path.to_string()))?;
        if !entry.seekable_stored {
            return Err(ArchiveError::Unsupported(format!(
                "entry '{inner_path}' uses compressed zip storage (store mode -0 enables O(1) streaming)"
            )));
        }
        let mut file = File::open(archive_path)?;
        file.seek(SeekFrom::Start(entry.data_offset))?;
        Ok(Self {
            file,
            base_offset: entry.data_offset,
            size: entry.size,
            pos: 0,
        })
    }

    /// Total length in bytes of this virtual media file.
    pub fn len(&self) -> u64 {
        self.size
    }

    /// Returns true if the entry is empty.
    pub fn is_empty(&self) -> bool {
        self.size == 0
    }
}

impl Read for ArchiveSliceReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.size.saturating_sub(self.pos);
        if remaining == 0 {
            return Ok(0);
        }
        let max_len = (buf.len() as u64).min(remaining) as usize;
        let n = self.file.read(&mut buf[..max_len])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for ArchiveSliceReader {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let target: i128 = match style {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(off) => self.size as i128 + off as i128,
            SeekFrom::Current(off) => self.pos as i128 + off as i128,
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start of archive entry",
            ));
        }
        let clamped = (target as u64).min(self.size);
        self.file
            .seek(SeekFrom::Start(self.base_offset + clamped))?;
        self.pos = clamped;
        Ok(self.pos)
    }
}

/// Returns true if `path` is a supported archive container (`.tar` or `.zip`).
pub fn is_archive_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "zip" | "tar"))
}

/// Lists all entries inside a `.tar` or `.zip` archive.
pub fn list_entries(archive_path: &Path) -> Result<Vec<ArchiveEntryInfo>, ArchiveError> {
    let ext = archive_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "tar" => list_tar_entries(archive_path),
        "zip" => list_zip_entries(archive_path),
        _ => Err(ArchiveError::Unsupported(format!(
            "unsupported archive extension '.{ext}'"
        ))),
    }
}

/// Lists only playable audio/video entries inside a `.tar` or `.zip` archive.
pub fn list_media_entries(archive_path: &Path) -> Result<Vec<ArchiveEntryInfo>, ArchiveError> {
    Ok(list_entries(archive_path)?
        .into_iter()
        .filter(|e| {
            let p = Path::new(&e.inner_path);
            p.extension().and_then(|x| x.to_str()).is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "mkv"
                        | "mp4"
                        | "mov"
                        | "avi"
                        | "webm"
                        | "mp3"
                        | "flac"
                        | "wav"
                        | "opus"
                        | "ogg"
                        | "m4a"
                )
            })
        })
        .collect())
}

fn list_tar_entries(path: &Path) -> Result<Vec<ArchiveEntryInfo>, ArchiveError> {
    let mut file = File::open(path)?;
    let mut header = [0_u8; 512];
    let mut offset = 0_u64;
    let mut out = Vec::new();

    loop {
        if file.read_exact(&mut header).is_err() {
            break;
        }
        if header.iter().all(|&b| b == 0) {
            break;
        }
        let name = read_cstr(&header[0..100]);
        let size = parse_octal(&header[124..136]).unwrap_or(0);
        let typeflag = header[156];
        let data_offset = offset + 512;
        if typeflag == b'0' || typeflag == 0 {
            out.push(ArchiveEntryInfo {
                inner_path: name,
                data_offset,
                size,
                seekable_stored: true,
            });
        }
        let padded = size.div_ceil(512) * 512;
        offset = data_offset + padded;
        file.seek(SeekFrom::Start(offset))?;
    }
    Ok(out)
}

fn list_zip_entries(path: &Path) -> Result<Vec<ArchiveEntryInfo>, ArchiveError> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let tail_len = file_len.min(65_557);
    file.seek(SeekFrom::Start(file_len - tail_len))?;
    let mut tail = vec![0_u8; tail_len as usize];
    file.read_exact(&mut tail)?;

    let eocd_sig = [0x50_u8, 0x4b, 0x05, 0x06];
    let eocd_pos = tail
        .windows(4)
        .rposition(|w| w == eocd_sig)
        .ok_or_else(|| ArchiveError::Unsupported("missing zip EOCD signature".into()))?;
    if eocd_pos + 22 > tail.len() {
        return Err(ArchiveError::Unsupported("truncated zip EOCD".into()));
    }
    let cd_entries = u16::from_le_bytes([tail[eocd_pos + 10], tail[eocd_pos + 11]]) as usize;
    let cd_offset = u32::from_le_bytes([
        tail[eocd_pos + 16],
        tail[eocd_pos + 17],
        tail[eocd_pos + 18],
        tail[eocd_pos + 19],
    ]) as u64;

    file.seek(SeekFrom::Start(cd_offset))?;
    let mut out = Vec::with_capacity(cd_entries);
    let mut cd_hdr = [0_u8; 46];
    for _ in 0..cd_entries {
        if file.read_exact(&mut cd_hdr).is_err() {
            break;
        }
        if cd_hdr[0..4] != [0x50, 0x4b, 0x01, 0x02] {
            break;
        }
        let method = u16::from_le_bytes([cd_hdr[10], cd_hdr[11]]);
        let comp_size = u32::from_le_bytes([cd_hdr[20], cd_hdr[21], cd_hdr[22], cd_hdr[23]]) as u64;
        let name_len = u16::from_le_bytes([cd_hdr[28], cd_hdr[29]]) as usize;
        let extra_len = u16::from_le_bytes([cd_hdr[30], cd_hdr[31]]) as usize;
        let comment_len = u16::from_le_bytes([cd_hdr[32], cd_hdr[33]]) as usize;
        let local_offset =
            u32::from_le_bytes([cd_hdr[42], cd_hdr[43], cd_hdr[44], cd_hdr[45]]) as u64;

        let mut name_buf = vec![0_u8; name_len];
        file.read_exact(&mut name_buf)?;
        let inner_path = String::from_utf8_lossy(&name_buf).into_owned();
        let next_cd = file.stream_position()? + (extra_len + comment_len) as u64;

        if !inner_path.ends_with('/') {
            // Read local file header to find exact data start offset.
            let mut lfh = [0_u8; 30];
            file.seek(SeekFrom::Start(local_offset))?;
            if file.read_exact(&mut lfh).is_ok() && lfh[0..4] == [0x50, 0x4b, 0x03, 0x04] {
                let l_name = u16::from_le_bytes([lfh[26], lfh[27]]) as u64;
                let l_extra = u16::from_le_bytes([lfh[28], lfh[29]]) as u64;
                let data_offset = local_offset + 30 + l_name + l_extra;
                out.push(ArchiveEntryInfo {
                    inner_path,
                    data_offset,
                    size: comp_size,
                    seekable_stored: method == 0,
                });
            }
        }
        file.seek(SeekFrom::Start(next_cd))?;
    }
    Ok(out)
}

fn read_cstr(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

fn parse_octal(bytes: &[u8]) -> Option<u64> {
    let s = read_cstr(bytes);
    if s.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(&s, 8).ok()
}

#[cfg(test)]
mod tests {
    use super::{ArchiveSliceReader, list_media_entries};
    use std::io::{Read, Seek, SeekFrom, Write};

    #[test]
    fn streams_and_seeks_tar_entry_zero_extract() {
        let tar_path = std::env::temp_dir().join(format!("vl-archive-{}.tar", std::process::id()));
        let payload = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let mut hdr = [0_u8; 512];
        let name = b"movie.mkv";
        hdr[..name.len()].copy_from_slice(name);
        let size_oct = format!("{:011o}\0", payload.len());
        hdr[124..136].copy_from_slice(size_oct.as_bytes());
        hdr[156] = b'0';
        {
            let mut f = std::fs::File::create(&tar_path).unwrap();
            f.write_all(&hdr).unwrap();
            f.write_all(payload).unwrap();
            let pad = 512 - (payload.len() % 512);
            f.write_all(&vec![0_u8; pad]).unwrap();
            f.write_all(&[0_u8; 1024]).unwrap();
        }
        let media = list_media_entries(&tar_path).unwrap();
        assert_eq!(media.len(), 1);
        assert_eq!(media[0].inner_path, "movie.mkv");

        let mut reader = ArchiveSliceReader::open(&tar_path, "movie.mkv").unwrap();
        reader.seek(SeekFrom::Start(10)).unwrap();
        let mut buf = [0_u8; 5];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"abcde");
        let _ = std::fs::remove_file(&tar_path);
    }
}
