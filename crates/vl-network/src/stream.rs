//! Stream URI classification and adaptive cache recommendations.

/// Supported network streaming protocols handled by `vl-ffmpeg` (`libavformat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamProtocol {
    Http,
    Https,
    Hls,
    Dash,
    Rtsp,
    Rtmp,
    Srt,
    UdpRtp,
    Smb,
    Sftp,
    WebDav,
    Ftp,
    Unknown,
}

/// Classified stream properties and adaptive buffering hints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamInfo {
    pub protocol: StreamProtocol,
    pub url: String,
    pub is_live_likely: bool,
    pub recommended_cache_mb: u32,
    pub supports_reconnect: bool,
}

/// Classifies a stream URL and computes safe buffering defaults.
pub fn classify_stream_url(raw: &str) -> StreamInfo {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let protocol = if lower.starts_with("rtsp://") || lower.starts_with("rtsps://") {
        StreamProtocol::Rtsp
    } else if lower.starts_with("rtmp://") || lower.starts_with("rtmps://") {
        StreamProtocol::Rtmp
    } else if lower.starts_with("srt://") {
        StreamProtocol::Srt
    } else if lower.starts_with("udp://") || lower.starts_with("rtp://") {
        StreamProtocol::UdpRtp
    } else if lower.starts_with("smb://") {
        StreamProtocol::Smb
    } else if lower.starts_with("sftp://") {
        StreamProtocol::Sftp
    } else if lower.starts_with("webdav://")
        || lower.starts_with("dav://")
        || lower.starts_with("davs://")
    {
        StreamProtocol::WebDav
    } else if lower.starts_with("ftp://") || lower.starts_with("ftps://") {
        StreamProtocol::Ftp
    } else if lower.contains(".m3u8") {
        StreamProtocol::Hls
    } else if lower.contains(".mpd") {
        StreamProtocol::Dash
    } else if lower.starts_with("https://") {
        StreamProtocol::Https
    } else if lower.starts_with("http://") {
        StreamProtocol::Http
    } else {
        StreamProtocol::Unknown
    };

    let is_live_likely = matches!(
        protocol,
        StreamProtocol::Rtsp | StreamProtocol::Rtmp | StreamProtocol::Srt | StreamProtocol::UdpRtp
    );
    let recommended_cache_mb = match protocol {
        StreamProtocol::Smb | StreamProtocol::Sftp | StreamProtocol::WebDav => 128,
        StreamProtocol::Hls
        | StreamProtocol::Dash
        | StreamProtocol::Http
        | StreamProtocol::Https => 256,
        StreamProtocol::Rtsp
        | StreamProtocol::Rtmp
        | StreamProtocol::Srt
        | StreamProtocol::UdpRtp => 32,
        _ => 64,
    };
    let supports_reconnect = matches!(
        protocol,
        StreamProtocol::Http | StreamProtocol::Https | StreamProtocol::Hls | StreamProtocol::Dash
    );

    StreamInfo {
        protocol,
        url: trimmed.to_string(),
        is_live_likely,
        recommended_cache_mb,
        supports_reconnect,
    }
}

#[cfg(test)]
mod tests {
    use super::{StreamProtocol, classify_stream_url};

    #[test]
    fn classifies_protocols_and_cache_hints() {
        let hls = classify_stream_url("https://example.com/live/index.m3u8?token=abc");
        assert_eq!(hls.protocol, StreamProtocol::Hls);
        assert!(hls.supports_reconnect);
        assert_eq!(hls.recommended_cache_mb, 256);

        let rtsp = classify_stream_url("rtsp://cam.local:554/stream1");
        assert_eq!(rtsp.protocol, StreamProtocol::Rtsp);
        assert!(rtsp.is_live_likely);
        assert!(!rtsp.supports_reconnect);

        let smb = classify_stream_url("smb://nas/movies/dune.mkv");
        assert_eq!(smb.protocol, StreamProtocol::Smb);
        assert_eq!(smb.recommended_cache_mb, 128);
    }
}
