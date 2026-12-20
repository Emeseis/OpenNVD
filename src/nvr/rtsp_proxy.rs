use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use tracing::{debug, warn};

#[derive(Debug, Clone)]
struct ProxyTarget {
    host: String,
    port: u16,
    scale: f64,
}

/// Lightweight loopback-only RTSP TCP proxy (`127.0.0.1:<ephemeral>`) that injects
/// the standard RTSP `Scale: <speed>` header into `PLAY` requests.
///
/// FFmpeg's RTSP demuxer (used inside `libmpv`) does not send `Scale:` headers when
/// playback speed changes, causing Intelbras/Dahua NVRs to pace playback at 1x and
/// stall every few seconds above 1x. Routing playback above 1x through this local
/// loopback proxy instructs the NVR itself to stream at the requested speed.
pub struct RtspScaleProxy {
    local_port: u16,
    target: Arc<Mutex<ProxyTarget>>,
    shutdown: Arc<AtomicBool>,
}

impl RtspScaleProxy {
    pub fn start(host: String, port: u16, scale: f64) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let local_port = listener.local_addr()?.port();
        let target = Arc::new(Mutex::new(ProxyTarget { host, port, scale }));
        let shutdown = Arc::new(AtomicBool::new(false));

        let accept_target = Arc::clone(&target);
        let accept_shutdown = Arc::clone(&shutdown);

        thread::Builder::new()
            .name("opennvd-rtsp-scale-proxy".to_owned())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if accept_shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(client) = incoming else {
                        break;
                    };
                    let cfg = accept_target.lock().ok().map(|g| g.clone());
                    let Some(cfg) = cfg else {
                        continue;
                    };
                    let conn_shutdown = Arc::clone(&accept_shutdown);
                    thread::spawn(move || {
                        handle_connection(client, cfg, conn_shutdown);
                    });
                }
            })?;

        debug!(local_port, "Started local RTSP Scale proxy");
        Ok(Self {
            local_port,
            target,
            shutdown,
        })
    }

    pub const fn local_port(&self) -> u16 {
        self.local_port
    }

    pub fn configure(&self, host: String, port: u16, scale: f64) {
        if let Ok(mut guard) = self.target.lock() {
            guard.host = host;
            guard.port = port;
            guard.scale = scale;
        }
    }
}

impl Drop for RtspScaleProxy {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // Wake up the blocking `listener.incoming()` loop cleanly.
        let _ = TcpStream::connect(("127.0.0.1", self.local_port));
    }
}

fn handle_connection(client: TcpStream, target: ProxyTarget, shutdown: Arc<AtomicBool>) {
    let upstream_addr = format!("{}:{}", target.host, target.port);
    let Ok(mut upstream) = TcpStream::connect(&upstream_addr) else {
        warn!(%upstream_addr, "RTSP Scale proxy failed to connect to NVR");
        return;
    };
    let _ = client.set_nodelay(true);
    let _ = upstream.set_nodelay(true);
    let _ = upstream.set_read_timeout(Some(Duration::from_secs(30)));

    let Ok(mut client_reader) = client.try_clone() else {
        return;
    };
    let Ok(mut client_writer) = client.try_clone() else {
        return;
    };
    let Ok(mut upstream_reader) = upstream.try_clone() else {
        return;
    };

    let scale = target.scale;
    let c2u_shutdown = Arc::clone(&shutdown);
    let c2u = thread::spawn(move || {
        let mut buf: Vec<u8> = Vec::with_capacity(8192);
        let mut tmp = [0u8; 8192];

        loop {
            if c2u_shutdown.load(Ordering::Acquire) {
                break;
            }
            let n = match client_reader.read(&mut tmp) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buf.extend_from_slice(&tmp[..n]);

            if forward_client_frames(&mut buf, &mut upstream, scale).is_err() {
                break;
            }
        }
        let _ = upstream.shutdown(Shutdown::Write);
    });

    // Upstream -> client: pass raw RTSP responses and interleaved RTP packets straight through.
    let _ = std::io::copy(&mut upstream_reader, &mut client_writer);
    let _ = client_writer.shutdown(Shutdown::Both);
    let _ = c2u.join();
}

/// Parses complete RTSP requests and interleaved RTP packets (`$...`) from `buf`,
/// forwarding them to `upstream` while injecting `Scale:` into `PLAY` requests.
fn forward_client_frames(
    buf: &mut Vec<u8>,
    upstream: &mut impl Write,
    scale: f64,
) -> std::io::Result<()> {
    loop {
        if buf.is_empty() {
            return Ok(());
        }

        // Interleaved RTP/RTCP binary packet: '$' + 1-byte channel + 2-byte big-endian length + payload
        if buf[0] == b'$' {
            if buf.len() < 4 {
                return Ok(());
            }
            let payload_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
            let total = 4 + payload_len;
            if buf.len() < total {
                return Ok(());
            }
            upstream.write_all(&buf[..total])?;
            buf.drain(..total);
            continue;
        }

        // Text RTSP request ending in `\r\n\r\n`
        let Some(header_end) = find_crlf_crlf(buf) else {
            return Ok(());
        };
        let header_slice = &buf[..header_end];
        let content_len = parse_content_length(header_slice);
        let total = header_end + content_len;
        if buf.len() < total {
            return Ok(());
        }

        let rewritten = inject_play_scale(header_slice, scale);
        upstream.write_all(&rewritten)?;
        if content_len > 0 {
            upstream.write_all(&buf[header_end..total])?;
        }
        buf.drain(..total);
    }
}

fn find_crlf_crlf(data: &[u8]) -> Option<usize> {
    data.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

fn parse_content_length(headers: &[u8]) -> usize {
    let text = String::from_utf8_lossy(headers);
    for line in text.lines() {
        if let Some((name, val)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
            && let Ok(len) = val.trim().parse::<usize>()
        {
            return len;
        }
    }
    0
}

/// Injects `Scale: <scale>` into an RTSP `PLAY` header block when `scale > 1.05`.
pub fn inject_play_scale(header_block: &[u8], scale: f64) -> Vec<u8> {
    if scale <= 1.05 || !header_block.starts_with(b"PLAY ") {
        return header_block.to_vec();
    }

    let text = String::from_utf8_lossy(header_block);
    let already_has_scale = text.lines().any(|line| {
        line.split_once(':')
            .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("scale"))
    });
    if already_has_scale || !header_block.ends_with(b"\r\n\r\n") {
        return header_block.to_vec();
    }

    let mut out = Vec::with_capacity(header_block.len() + 20);
    out.extend_from_slice(&header_block[..header_block.len() - 2]);
    let scale_line = format!("Scale: {scale:.1}\r\n\r\n");
    out.extend_from_slice(scale_line.as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn injects_scale_into_play_request_only() {
        let play = b"PLAY rtsp://127.0.0.1:554/cam/playback RTSP/1.0\r\nCSeq: 5\r\nSession: 123\r\nRange: npt=0.000-\r\n\r\n";
        let out = inject_play_scale(play, 4.0);
        let s = String::from_utf8(out).expect("utf8");
        assert!(s.contains("Scale: 4.0\r\n\r\n"));

        let opts = b"OPTIONS rtsp://127.0.0.1:554/cam/playback RTSP/1.0\r\nCSeq: 1\r\n\r\n";
        assert_eq!(inject_play_scale(opts, 4.0), opts);

        // 1x playback leaves PLAY untouched
        assert_eq!(inject_play_scale(play, 1.0), play);
    }

    #[test]
    fn does_not_duplicate_existing_scale_header() {
        let play = b"PLAY rtsp://127.0.0.1:554/cam/playback RTSP/1.0\r\nScale: 2.0\r\n\r\n";
        assert_eq!(inject_play_scale(play, 4.0), play);
    }

    #[test]
    fn forwards_interleaved_rtp_and_play_frames() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&[b'$', 0x01, 0x00, 0x03, 0xAA, 0xBB, 0xCC]);
        buf.extend_from_slice(b"PLAY rtsp://x/y RTSP/1.0\r\nCSeq: 4\r\n\r\n");
        let mut out = Vec::new();
        forward_client_frames(&mut buf, &mut out, 2.0).expect("forward");
        assert!(buf.is_empty());
        assert!(out.starts_with(&[b'$', 0x01, 0x00, 0x03, 0xAA, 0xBB, 0xCC]));
        assert!(String::from_utf8_lossy(&out[7..]).contains("Scale: 2.0\r\n\r\n"));
    }
}
