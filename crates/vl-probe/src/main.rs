use std::io::{self, BufRead, Write};
use vl_core::MediaSource;
use vl_probe::{ProbeRequest, ProbeResponse};

fn main() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line in stdin.lock().lines().map_while(Result::ok) {
        let req: ProbeRequest = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                let _ = write_resp(
                    &mut out,
                    &ProbeResponse::Err {
                        message: format!("bad request: {e}"),
                    },
                );
                continue;
            }
        };

        let resp = match req {
            ProbeRequest::Probe { path } => {
                match vl_ffmpeg::FfmpegEngine::probe_source(&MediaSource::LocalFile(path)) {
                    Ok(result) => ProbeResponse::ProbeOk {
                        result: Box::new(result),
                    },
                    Err(e) => ProbeResponse::Err {
                        message: e.to_string(),
                    },
                }
            }
            ProbeRequest::Waveform { path, bars } => {
                match vl_ffmpeg::extract_waveform_peaks(&path, bars) {
                    Some(peaks) => ProbeResponse::WaveformOk { peaks },
                    None => ProbeResponse::Err {
                        message: "failed to extract waveform".into(),
                    },
                }
            }
        };
        if write_resp(&mut out, &resp).is_err() {
            break;
        }
    }
}

fn write_resp(out: &mut impl Write, resp: &ProbeResponse) -> io::Result<()> {
    let json = serde_json::to_string(resp)
        .unwrap_or_else(|_| "{\"kind\":\"err\",\"message\":\"serialization error\"}".to_string());
    writeln!(out, "{json}")?;
    out.flush()
}
