//! Versioned frames carried inside TLS.
//!
//! Each frame is `u16` message type, `u32` payload length, then a postcard
//! payload. Addresses never appear here. A later relay only has to deliver
//! the same byte stream.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PROTO_VERSION: u16 = 2;
pub const CODEC_JPEG: u16 = 1;
pub const DEFAULT_PORT: u16 = 51900;
pub const MAX_FRAME_BYTES: u32 = 8 * 1024 * 1024;
pub const MAX_LONG_SIDE: u32 = 2880;
pub const MAX_NAME_LEN: usize = 64;
pub const SERVICE_TYPE: &str = "_reach._tcp.local.";

pub const ROLE_VIEWER: u8 = 1;
pub const ROLE_HOST: u8 = 2;

pub const BTN_LEFT: u8 = 1;
pub const BTN_RIGHT: u8 = 2;
pub const BTN_MIDDLE: u8 = 4;

/// 4:2:0 chroma. Smaller frames, softer color edges.
pub const CHROMA_420: u8 = 0;
/// 4:4:4 chroma. Keeps text and UI edges sharp.
pub const CHROMA_444: u8 = 1;

const HELLO: u16 = 1;
const ACCEPT: u16 = 2;
const REJECT: u16 = 3;
const OPEN_DESKTOP: u16 = 4;
const DESKTOP_READY: u16 = 5;
const VIDEO_FRAME: u16 = 6;
const POINTER: u16 = 7;
const KEY: u16 = 8;
const HEARTBEAT: u16 = 9;
const GOODBYE: u16 = 10;
const CONFIGURE: u16 = 11;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u16,
    pub device_id: [u8; 16],
    pub name: String,
    pub role: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accept {
    pub device_id: [u8; 16],
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reject {
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamSettings {
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
    pub jpeg_quality: u8,
    pub chroma: u8,
}

impl Default for StreamSettings {
    fn default() -> Self {
        Self {
            max_width: 1920,
            max_height: 1080,
            max_fps: 30,
            jpeg_quality: 78,
            chroma: CHROMA_420,
        }
    }
}

impl StreamSettings {
    pub fn clamped(self) -> Self {
        Self {
            max_width: self.max_width.clamp(16, MAX_LONG_SIDE),
            max_height: self.max_height.clamp(16, MAX_LONG_SIDE),
            max_fps: self.max_fps.clamp(1, 30),
            jpeg_quality: self.jpeg_quality.clamp(30, 95),
            chroma: if self.chroma == CHROMA_444 {
                CHROMA_444
            } else {
                CHROMA_420
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenDesktop {
    pub display_id: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
    pub codecs: Vec<u16>,
    pub jpeg_quality: u8,
    pub chroma: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopReady {
    pub display_id: u32,
    pub width: u32,
    pub height: u32,
    pub codec: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoFrame {
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub keyframe: bool,
    pub codec: u16,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pointer {
    pub x: i32,
    pub y: i32,
    pub buttons: u8,
    pub wheel: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEvent {
    pub hid: u16,
    pub down: bool,
    pub modifiers: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heartbeat {
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goodbye {
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Hello(Hello),
    Accept(Accept),
    Reject(Reject),
    OpenDesktop(OpenDesktop),
    DesktopReady(DesktopReady),
    VideoFrame(VideoFrame),
    Pointer(Pointer),
    Key(KeyEvent),
    Heartbeat(Heartbeat),
    Goodbye(Goodbye),
    /// Live quality change. Sent by the viewer after OpenDesktop and whenever
    /// the chosen preset or the retina surface size changes.
    Configure(StreamSettings),
}

impl Message {
    pub fn encode(&self) -> Result<(u16, Vec<u8>)> {
        let (ty, payload) = match self {
            Message::Hello(body) => (HELLO, postcard::to_allocvec(body)?),
            Message::Accept(body) => (ACCEPT, postcard::to_allocvec(body)?),
            Message::Reject(body) => (REJECT, postcard::to_allocvec(body)?),
            Message::OpenDesktop(body) => (OPEN_DESKTOP, postcard::to_allocvec(body)?),
            Message::DesktopReady(body) => (DESKTOP_READY, postcard::to_allocvec(body)?),
            Message::VideoFrame(body) => (VIDEO_FRAME, postcard::to_allocvec(body)?),
            Message::Pointer(body) => (POINTER, postcard::to_allocvec(body)?),
            Message::Key(body) => (KEY, postcard::to_allocvec(body)?),
            Message::Heartbeat(body) => (HEARTBEAT, postcard::to_allocvec(body)?),
            Message::Goodbye(body) => (GOODBYE, postcard::to_allocvec(body)?),
            Message::Configure(body) => (CONFIGURE, postcard::to_allocvec(body)?),
        };
        if payload.len() > MAX_FRAME_BYTES as usize {
            bail!("frame is larger than {MAX_FRAME_BYTES} bytes");
        }
        Ok((ty, payload))
    }

    pub fn decode(ty: u16, bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_FRAME_BYTES as usize {
            bail!("frame is larger than {MAX_FRAME_BYTES} bytes");
        }
        Ok(match ty {
            HELLO => Message::Hello(postcard::from_bytes(bytes)?),
            ACCEPT => Message::Accept(postcard::from_bytes(bytes)?),
            REJECT => Message::Reject(postcard::from_bytes(bytes)?),
            OPEN_DESKTOP => Message::OpenDesktop(postcard::from_bytes(bytes)?),
            DESKTOP_READY => Message::DesktopReady(postcard::from_bytes(bytes)?),
            VIDEO_FRAME => Message::VideoFrame(postcard::from_bytes(bytes)?),
            POINTER => Message::Pointer(postcard::from_bytes(bytes)?),
            KEY => Message::Key(postcard::from_bytes(bytes)?),
            HEARTBEAT => Message::Heartbeat(postcard::from_bytes(bytes)?),
            GOODBYE => Message::Goodbye(postcard::from_bytes(bytes)?),
            CONFIGURE => Message::Configure(postcard::from_bytes(bytes)?),
            other => bail!("unknown message type {other}"),
        })
    }

    pub fn to_frame(&self) -> Result<Vec<u8>> {
        let (ty, payload) = self.encode()?;
        let mut out = Vec::with_capacity(6 + payload.len());
        out.extend_from_slice(&ty.to_be_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(&payload);
        Ok(out)
    }
}

pub fn sanitize_name(name: &str) -> String {
    let trimmed: String = name
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_NAME_LEN)
        .collect();
    let trimmed = trimmed.trim();
    if trimmed.is_empty() {
        "Reach".to_string()
    } else {
        trimmed.to_string()
    }
}

pub async fn write_message<W>(writer: &mut W, message: &Message) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let frame = message.to_frame()?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn read_message<R>(reader: &mut R) -> Result<Message>
where
    R: AsyncRead + Unpin,
{
    let mut header = [0u8; 6];
    reader
        .read_exact(&mut header)
        .await
        .context("reading frame header")?;
    let ty = u16::from_be_bytes([header[0], header[1]]);
    let len = u32::from_be_bytes([header[2], header[3], header[4], header[5]]);
    if len > MAX_FRAME_BYTES {
        bail!("peer sent a {len}-byte frame");
    }
    let mut payload = vec![0u8; len as usize];
    if len > 0 {
        reader
            .read_exact(&mut payload)
            .await
            .context("reading frame body")?;
    }
    Message::decode(ty, &payload).map_err(|err| anyhow!("decoding message: {err}"))
}

/// Reads frames without losing bytes when the future is cancelled.
///
/// The session loop races this reader against writes. `AsyncRead::read` is
/// cancellation-safe, and every byte that was read is already in `buf`
/// before the next await.
pub struct MessageReader<S> {
    stream: S,
    buf: Vec<u8>,
}

impl<S> MessageReader<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream,
            buf: Vec::with_capacity(8 * 1024),
        }
    }
}

impl<S> MessageReader<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    pub async fn next(&mut self) -> Result<Message> {
        loop {
            if let Some(message) = self.try_decode()? {
                return Ok(message);
            }
            let mut tmp = [0u8; 8 * 1024];
            let n = self.stream.read(&mut tmp).await.context("reading frame")?;
            if n == 0 {
                bail!("connection closed");
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }

    pub async fn write_frame(&mut self, frame: &[u8]) -> Result<()> {
        match tokio::time::timeout(std::time::Duration::from_secs(5), async {
            self.stream.write_all(frame).await?;
            self.stream.flush().await?;
            Ok::<(), std::io::Error>(())
        })
        .await
        {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(err).context("writing frame"),
            Err(_) => bail!("timed out writing a frame"),
        }
    }

    fn try_decode(&mut self) -> Result<Option<Message>> {
        if self.buf.len() < 6 {
            return Ok(None);
        }
        let ty = u16::from_be_bytes([self.buf[0], self.buf[1]]);
        let len = u32::from_be_bytes([self.buf[2], self.buf[3], self.buf[4], self.buf[5]]) as usize;
        if len > MAX_FRAME_BYTES as usize {
            bail!("peer sent a {len}-byte frame");
        }
        if self.buf.len() < 6 + len {
            return Ok(None);
        }
        let payload = self.buf[6..6 + len].to_vec();
        self.buf.drain(..6 + len);
        Message::decode(ty, &payload)
            .map(Some)
            .map_err(|err| anyhow!("decoding message: {err}"))
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_round_trips() {
        let message = Message::Hello(Hello {
            protocol: PROTO_VERSION,
            device_id: [7u8; 16],
            name: "Office".into(),
            role: ROLE_VIEWER,
        });
        let frame = message.to_frame().unwrap();
        let decoded = Message::decode(
            u16::from_be_bytes([frame[0], frame[1]]),
            &frame[6..],
        )
        .unwrap();
        assert_eq!(decoded, message);
    }

    #[test]
    fn configure_round_trips() {
        let message = Message::Configure(StreamSettings {
            max_width: 1960,
            max_height: 1400,
            max_fps: 30,
            jpeg_quality: 88,
            chroma: CHROMA_444,
        });
        let (ty, payload) = message.encode().unwrap();
        assert_eq!(ty, CONFIGURE);
        assert_eq!(Message::decode(ty, &payload).unwrap(), message);
    }

    #[test]
    fn video_frame_keeps_codec_and_keyframe_flag() {
        let message = Message::VideoFrame(VideoFrame {
            sequence: 4,
            timestamp_ms: 90,
            keyframe: true,
            codec: CODEC_JPEG,
            bytes: vec![1, 2, 3, 4],
        });
        let (ty, payload) = message.encode().unwrap();
        assert_eq!(Message::decode(ty, &payload).unwrap(), message);
    }

    #[tokio::test]
    async fn oversize_header_is_rejected() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&HELLO.to_be_bytes());
        bytes.extend_from_slice(&(MAX_FRAME_BYTES + 1).to_be_bytes());
        let mut cursor = std::io::Cursor::new(bytes);
        let error = read_message(&mut cursor).await.unwrap_err();
        assert!(error.to_string().contains("frame"), "{error}");
    }

    #[test]
    fn unknown_type_is_rejected() {
        let error = Message::decode(99, &[]).unwrap_err();
        assert!(error.to_string().contains("unknown"));
    }

    #[test]
    fn names_are_trimmed_and_limited() {
        assert_eq!(sanitize_name("  "), "Reach");
        assert_eq!(sanitize_name("  Mac "), "Mac");
        assert_eq!(sanitize_name(&"x".repeat(80)).len(), MAX_NAME_LEN);
    }
}
