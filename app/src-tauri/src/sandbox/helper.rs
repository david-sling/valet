// What Valet and its administrator helper say to each other, the same on macOS and Windows: Valet sends one request,
// length first, and the helper answers with frames of output and a last frame saying how the command ended.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt};

use super::OUTPUT_CAP;

pub const HELPER_FLAG: &str = "--run-elevated";

pub const STDOUT: u8 = 1;
pub const STDERR: u8 = 2;
pub const DONE: u8 = 3;
pub const REQUEST_LIMIT: u32 = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub program: PathBuf,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize)]
pub struct Finished {
    pub exit_code: Option<i32>,
    pub error: Option<String>,
}

pub fn frame(tag: u8, bytes: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(5 + bytes.len());
    f.push(tag);
    f.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    f.extend_from_slice(bytes);
    f
}

pub fn request_bytes(body: &[u8]) -> Vec<u8> {
    let mut b = (body.len() as u32).to_le_bytes().to_vec();
    b.extend_from_slice(body);
    b
}

pub fn read_request(from: &mut impl Read) -> Result<Vec<u8>, String> {
    let mut len = [0u8; 4];
    from.read_exact(&mut len).map_err(|e| e.to_string())?;
    let len = u32::from_le_bytes(len);
    if len > REQUEST_LIMIT {
        return Err("The request was too large.".into());
    }
    let mut body = vec![0u8; len as usize];
    from.read_exact(&mut body).map_err(|e| e.to_string())?;
    Ok(body)
}

pub struct Output {
    pub kept: Vec<u8>,
    pub truncated: bool,
}

impl Output {
    pub fn new() -> Self {
        Output { kept: Vec::new(), truncated: false }
    }
    pub fn push(&mut self, bytes: &[u8]) {
        let room = OUTPUT_CAP.saturating_sub(self.kept.len());
        self.kept.extend_from_slice(&bytes[..bytes.len().min(room)]);
        self.truncated |= bytes.len() > room;
    }
}

pub async fn read_frames(out: &mut (impl AsyncRead + Unpin)) -> Result<(Output, Output, Finished), String> {
    let lost = "Valet lost touch with its administrator helper before the command finished.";
    let (mut stdout, mut stderr) = (Output::new(), Output::new());
    loop {
        let mut head = [0u8; 5];
        out.read_exact(&mut head).await.map_err(|_| lost.to_string())?;
        let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]);
        if len > REQUEST_LIMIT {
            return Err(lost.into());
        }
        let mut body = vec![0u8; len as usize];
        out.read_exact(&mut body).await.map_err(|_| lost.to_string())?;
        match head[0] {
            STDOUT => stdout.push(&body),
            STDERR => stderr.push(&body),
            DONE => {
                let done: Finished = serde_json::from_slice(&body).map_err(|_| lost.to_string())?;
                return Ok((stdout, stderr, done));
            }
            _ => return Err(lost.into()),
        }
    }
}

// Past what Valet keeps, one byte more says it was cut; the rest is read and dropped so the command never stalls
pub fn forward<W: Write + Send + 'static>(mut from: impl Read + Send + 'static, tag: u8, to: Arc<Mutex<W>>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut chunk = [0u8; 16 * 1024];
        let mut sent = 0usize;
        while let Ok(n) = from.read(&mut chunk) {
            if n == 0 {
                break;
            }
            let room = (OUTPUT_CAP + 1).saturating_sub(sent);
            if room > 0 {
                let part = &chunk[..n.min(room)];
                sent += part.len();
                let mut w = to.lock().unwrap_or_else(|e| e.into_inner());
                if w.write_all(&frame(tag, part)).is_err() {
                    break;
                }
            }
        }
    })
}

pub fn finish<W: Write>(to: &Mutex<W>, result: Result<Option<i32>, String>) {
    let done = match result {
        Ok(exit_code) => Finished { exit_code, error: None },
        Err(e) => Finished { exit_code: None, error: Some(e) },
    };
    let body = serde_json::to_vec(&done).unwrap_or_default();
    let mut w = to.lock().unwrap_or_else(|e| e.into_inner());
    let _ = w.write_all(&frame(DONE, &body));
    let _ = w.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_carry_their_tag_and_length() {
        assert_eq!(frame(STDERR, b"hi"), vec![STDERR, 2, 0, 0, 0, b'h', b'i']);
    }

    #[test]
    fn output_past_the_cap_is_marked_truncated() {
        let mut o = Output::new();
        o.push(&vec![b'a'; OUTPUT_CAP]);
        assert!(!o.truncated);
        o.push(b"b");
        assert!(o.truncated);
        assert_eq!(o.kept.len(), OUTPUT_CAP);
    }

    #[test]
    fn a_request_reads_back_and_an_oversized_one_is_refused() {
        let sent = request_bytes(b"{}");
        assert_eq!(read_request(&mut sent.as_slice()).unwrap(), b"{}");
        let huge = (REQUEST_LIMIT + 1).to_le_bytes();
        assert!(read_request(&mut huge.as_slice()).is_err());
    }
}
