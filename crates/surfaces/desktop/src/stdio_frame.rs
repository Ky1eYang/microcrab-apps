//! NDJSON wire framing for Local Daemon stdio transport (Phase P2).
//! Stdout carries protocol frames only; all daemon logs go to stderr.

use serde::{Deserialize, Serialize};

pub const MAX_STDIO_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum DaemonFrame {
    #[serde(rename = "daemon.ready")]
    DaemonReady {
        protocol_version: u32,
        daemon_version: String,
    },
    #[serde(rename = "daemon.ping")]
    DaemonPing { seq: u64 },
    #[serde(rename = "daemon.pong")]
    DaemonPong { seq: u64 },
    #[serde(rename = "daemon.shutdown")]
    DaemonShutdown { reason: String },
    #[serde(rename = "http.request")]
    HttpRequest {
        req_id: String,
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body_b64: Option<String>,
    },
    #[serde(rename = "http.response")]
    HttpResponse {
        req_id: String,
        status: u16,
        headers: Vec<(String, String)>,
        body_b64: String,
    },
    #[serde(rename = "ws.open")]
    WsOpen {
        stream_id: u64,
        path: String,
        headers: Vec<(String, String)>,
    },
    #[serde(rename = "ws.opened")]
    WsOpened { stream_id: u64 },
    #[serde(rename = "ws.frame")]
    WsFrame {
        stream_id: u64,
        kind: String,
        data: String,
    },
    #[serde(rename = "ws.close")]
    WsClose {
        stream_id: u64,
        code: u16,
        reason: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("stdio frame exceeds 16 MiB limit ({0} bytes)")]
    TooLarge(usize),
    #[error("invalid stdio JSON frame: {0}")]
    Json(#[from] serde_json::Error),
}

pub fn encode_ndjson_line(frame: &DaemonFrame) -> Result<String, FrameError> {
    let mut line = serde_json::to_string(frame)?;
    if line.len() > MAX_STDIO_FRAME_BYTES {
        return Err(FrameError::TooLarge(line.len()));
    }
    line.push('\n');
    Ok(line)
}

pub fn decode_ndjson_line(line: &str) -> Result<DaemonFrame, FrameError> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.len() > MAX_STDIO_FRAME_BYTES {
        return Err(FrameError::TooLarge(trimmed.len()));
    }
    Ok(serde_json::from_str(trimmed)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_stdio_frames() {
        let frame = DaemonFrame::HttpRequest {
            req_id: "r1".into(),
            method: "GET".into(),
            path: "/api/health".into(),
            headers: vec![("accept".into(), "application/json".into())],
            body_b64: None,
        };
        let encoded = encode_ndjson_line(&frame).unwrap();
        assert!(encoded.ends_with('\n'));
        assert!(!encoded.trim_end().contains('\n'));
        let decoded = decode_ndjson_line(&encoded).unwrap();
        assert_eq!(decoded, frame);
    }

    #[test]
    fn rejects_oversized_frame() {
        let huge = "a".repeat(MAX_STDIO_FRAME_BYTES + 1);
        assert!(matches!(decode_ndjson_line(&huge), Err(FrameError::TooLarge(_))));
    }
}
