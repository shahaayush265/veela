//! Streaming URI classification, IPTV M3U/M3U8 & XMLTV EPG parsers, and **Beam**
//! (RustyFiles Ferry-inspired LAN watch-party / synchronized playback & media handoff).

pub mod beam;
pub mod epg;
pub mod iptv;
pub mod stream;

pub use beam::{BEAM_DISCOVERY_PORT, BeamError, BeamHost, BeamMessage, BeamPeer, BeamRole};
pub use epg::{EpgProgram, parse_xmltv};
pub use iptv::{IptvChannel, parse_m3u};
pub use stream::{StreamInfo, StreamProtocol, classify_stream_url};
