//! One desktop session. Either side can be the viewer; the acceptor is the host.
//! Control writes are preferred over video, and video keeps only the latest frame.

use crate::geom::PointerMapper;
use crate::host::{
    cover_source_rect, encode_jpeg, match_size, DesktopInfo, FrameSource, InputInject,
};
use crate::identity::{Identity, TrustDecision};
use crate::proto::{
    read_message, write_message, Accept, DesktopReady, Goodbye, Heartbeat, Hello, Message,
    MessageReader, OpenDesktop, Reject, StreamSettings, VideoFrame, CHROMA_444, CODEC_JPEG,
    PROTO_VERSION, ROLE_VIEWER,
};
use crate::service::{FrameSlot, UiEvent};
use crate::transport::{ClientStream, ServerStream};
use anyhow::{bail, Context, Result};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{timeout, Instant};

#[derive(Clone, Copy, Debug)]
pub enum Admit {
    /// Unknown peers are rejected. A pinned peer is still accepted.
    DenyUnknown,
    /// Unknown peers are pinned and accepted. Script tests only, and only with
    /// a synthetic frame source. The GUI never selects this.
    AllowUnknown,
    /// Unknown peers wait for the on-screen Allow or Deny choice.
    Ask,
}

pub struct HostSession {
    pub identity: Arc<Mutex<Identity>>,
    pub peer_fp: [u8; 32],
    pub admit: Admit,
    pub decision_slot: Arc<Mutex<Option<oneshot::Sender<bool>>>>,
    pub events: mpsc::UnboundedSender<UiEvent>,
    pub stop: Stop,
    pub source: Box<dyn FrameSource>,
    pub inject: Box<dyn InputInject>,
}

pub struct ViewerSession {
    pub identity: Arc<Mutex<Identity>>,
    pub peer_fp: [u8; 32],
    pub expected_device_id: Option<[u8; 16]>,
    pub events: mpsc::UnboundedSender<UiEvent>,
    pub frames: Arc<FrameSlot>,
    pub stop: Stop,
    pub input: mpsc::UnboundedReceiver<Message>,
    pub stream: StreamSettings,
}

#[derive(Clone, Debug, Default)]
pub struct ViewerReport {
    pub frames: u64,
    pub rejected: Option<String>,
    pub accepted: bool,
}

#[derive(Clone)]
pub struct Stop {
    tx: Arc<watch::Sender<bool>>,
}

impl Stop {
    pub fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self { tx: Arc::new(tx) }
    }

    pub fn cancel(&self) {
        // send_replace still stores the flag when nobody is subscribed.
        // send() would drop it, and the capture thread would never stop.
        self.tx.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }

    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.tx.subscribe()
    }
}

impl Default for Stop {
    fn default() -> Self {
        Self::new()
    }
}

pub async fn host_session(mut tls: ServerStream, mut session: HostSession) -> Result<()> {
    let hello = match read_within(&mut tls, Duration::from_secs(15)).await? {
        Message::Hello(hello) => hello,
        _ => {
            let _ = write_message(
                &mut tls,
                &Message::Reject(Reject {
                    reason: "bad hello".into(),
                }),
            )
            .await;
            bail!("expected hello");
        }
    };
    if hello.protocol != PROTO_VERSION || hello.role != ROLE_VIEWER {
        let _ = write_message(
            &mut tls,
            &Message::Reject(Reject {
                reason: "unsupported protocol".into(),
            }),
        )
        .await;
        bail!("unsupported hello");
    }
    let decision = crate::lock(&session.identity).authorize(hello.device_id, session.peer_fp);
    let allowed = match decision {
        TrustDecision::PinMismatch => {
            let _ = write_message(
                &mut tls,
                &Message::Reject(Reject {
                    reason: "pin mismatch".into(),
                }),
            )
            .await;
            bail!("pin mismatch");
        }
        TrustDecision::Trusted => true,
        TrustDecision::Unknown => match session.admit {
            Admit::DenyUnknown => false,
            Admit::AllowUnknown => {
                crate::lock(&session.identity).trust(
                    hello.device_id,
                    &hello.name,
                    session.peer_fp,
                )?;
                true
            }
            Admit::Ask => {
                ask_user(
                    Arc::clone(&session.identity),
                    Arc::clone(&session.decision_slot),
                    session.events.clone(),
                    session.peer_fp,
                    hello.device_id,
                    hello.name.clone(),
                )
                .await?
            }
        },
    };
    if !allowed {
        let _ = write_message(
            &mut tls,
            &Message::Reject(Reject {
                reason: "denied".into(),
            }),
        )
        .await;
        return Ok(());
    }
    let name = crate::lock(&session.identity).name.clone();
    let device_id = crate::lock(&session.identity).device_id;
    write_message(
        &mut tls,
        &Message::Accept(Accept {
            device_id,
            name: name.clone(),
        }),
    )
    .await?;
    let open = match read_within(&mut tls, Duration::from_secs(15)).await? {
        Message::OpenDesktop(open) => open,
        Message::Goodbye(_) => return Ok(()),
        _ => bail!("expected OpenDesktop"),
    };
    if !open.codecs.contains(&CODEC_JPEG) {
        let _ = write_message(
            &mut tls,
            &Message::Reject(Reject {
                reason: "unsupported codec".into(),
            }),
        )
        .await;
        bail!("viewer did not offer jpeg");
    }
    let settings = StreamSettings {
        max_width: open.max_width,
        max_height: open.max_height,
        max_fps: open.max_fps,
        jpeg_quality: open.jpeg_quality,
        chroma: open.chroma,
    }
    .clamped();
    let info = session
        .source
        .open(settings.max_width, settings.max_height)
        .context("opening the desktop")?;
    apply_stream(&mut session.inject, info, settings);
    write_message(
        &mut tls,
        &Message::DesktopReady(DesktopReady {
            display_id: 0,
            width: info.encoded_width,
            height: info.encoded_height,
            codec: CODEC_JPEG,
        }),
    )
    .await?;
    let _ = session.events.send(UiEvent::Sharing {
        peer_name: hello.name.clone(),
    });
    let (video_tx, video_rx) = watch::channel(None::<Vec<u8>>);
    let (settings_tx, settings_rx) = watch::channel(settings);
    let (fatal_tx, fatal_rx) = mpsc::unbounded_channel();
    let capture = std::thread::spawn({
        let stop = session.stop.clone();
        let video = VideoSlot { tx: video_tx };
        let mut source = session.source;
        move || capture_loop(&mut source, settings_rx, stop, video, fatal_tx)
    });
    let stop = session.stop.clone();
    duplex_loop(tls, video_rx, None, &stop, Some(fatal_rx), |message| match message {
        Message::Pointer(pointer) => {
            session.inject.pointer(&pointer);
            true
        }
        Message::Key(key) => {
            session.inject.key(&key);
            true
        }
        Message::Configure(cfg) => {
            let cfg = apply_stream(&mut session.inject, info, cfg);
            let _ = settings_tx.send(cfg);
            true
        }
        Message::Heartbeat(_) => true,
        Message::Goodbye(_) => false,
        _ => true,
    })
    .await;
    session.inject.release_all();
    session.stop.cancel();
    let _ = capture.join();
    let _ = hello;
    Ok(())
}

async fn ask_user(
    identity: Arc<Mutex<Identity>>,
    decision_slot: Arc<Mutex<Option<oneshot::Sender<bool>>>>,
    events: mpsc::UnboundedSender<UiEvent>,
    peer_fp: [u8; 32],
    device_id: [u8; 16],
    name: String,
) -> Result<bool> {
    let (tx, rx) = oneshot::channel();
    *crate::lock(&decision_slot) = Some(tx);
    let _ = events.send(UiEvent::Incoming {
        name: name.clone(),
        fingerprint: crate::identity::fingerprint_full(&peer_fp),
    });
    let choice = timeout(Duration::from_secs(60), rx).await;
    *crate::lock(&decision_slot) = None;
    let _ = events.send(UiEvent::IncomingClosed);
    let allowed = matches!(choice, Ok(Ok(true)));
    if allowed {
        crate::lock(&identity).trust(device_id, &name, peer_fp)?;
    }
    Ok(allowed)
}

fn apply_stream(inject: &mut Box<dyn InputInject>, info: DesktopInfo, settings: StreamSettings) -> StreamSettings {
    let settings = settings.clamped();
    let (encoded_w, encoded_h) = match_size(settings.max_width, settings.max_height);
    let (src_x, src_y, src_w, src_h) =
        cover_source_rect(info.pixel_width, info.pixel_height, encoded_w, encoded_h);
    inject.set_geometry(PointerMapper {
        origin_x: info.origin_x,
        origin_y: info.origin_y,
        src_x,
        src_y,
        src_w,
        src_h,
        encoded_w,
        encoded_h,
    });
    settings
}

fn capture_loop(
    source: &mut Box<dyn FrameSource>,
    settings_rx: watch::Receiver<StreamSettings>,
    stop: Stop,
    video: VideoSlot,
    fatal: mpsc::UnboundedSender<String>,
) {
    let mut applied_limit = (0u32, 0u32);
    let mut sequence = 1u64;
    while !stop.is_cancelled() {
        let settings = *settings_rx.borrow();
        let interval = Duration::from_millis(1000 / settings.max_fps.max(1) as u64);
        let limit = (settings.max_width, settings.max_height);
        if limit != applied_limit {
            source.set_limit(settings.max_width, settings.max_height);
            applied_limit = limit;
        }
        let started = std::time::Instant::now();
        let frame = match source.next_frame() {
            Ok(frame) => frame,
            Err(err) => {
                let _ = fatal.send(format!("capture failed: {err:#}"));
                break;
            }
        };
        if let Some(frame) = frame {
            match encode_jpeg(
                &frame.bgra,
                frame.width,
                frame.height,
                settings.jpeg_quality,
                settings.chroma == CHROMA_444,
            ) {
                Ok(bytes) => {
                    let message = Message::VideoFrame(VideoFrame {
                        sequence,
                        timestamp_ms: crate::proto::now_ms(),
                        keyframe: true,
                        codec: CODEC_JPEG,
                        bytes,
                    });
                    sequence += 1;
                    match message.to_frame() {
                        Ok(encoded) => video.send(encoded),
                        Err(err) => {
                            let _ = fatal.send(format!("encode failed: {err:#}"));
                            break;
                        }
                    }
                }
                Err(err) => {
                    let _ = fatal.send(format!("jpeg encode failed: {err:#}"));
                    break;
                }
            }
            let elapsed = started.elapsed();
            if elapsed < interval {
                std::thread::sleep(interval - elapsed);
            }
        }
    }
    source.close();
}

/// One task owns the TLS stream, so reads and writes cannot deadlock on a
/// split lock. Control and input frames are written before a queued video
/// frame. Video keeps only the newest frame.
async fn duplex_loop<S, F>(
    stream: S,
    mut video: watch::Receiver<Option<Vec<u8>>>,
    mut app_input: Option<mpsc::UnboundedReceiver<Message>>,
    stop: &Stop,
    mut fatal: Option<mpsc::UnboundedReceiver<String>>,
    mut on_message: F,
) where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnMut(Message) -> bool,
{
    let _ = video.borrow_and_update();
    let mut io = MessageReader::new(stream);
    let mut stop_rx = stop.subscribe();
    let mut last_rx = Instant::now();
    let mut next_beat = Instant::now() + Duration::from_secs(2);
    loop {
        if stop.is_cancelled() {
            let _ = send_raw(&mut io, &Message::Goodbye(Goodbye { reason: "stopped".into() })).await;
            break;
        }
        tokio::select! {
            biased;
            changed = stop_rx.changed() => {
                let stopped = changed.is_err() || *stop_rx.borrow_and_update();
                if stopped {
                    let _ = send_raw(&mut io, &Message::Goodbye(Goodbye { reason: "stopped".into() })).await;
                    break;
                }
            }
            reason = recv_fatal(&mut fatal) => {
                let _ = send_raw(&mut io, &Message::Goodbye(Goodbye { reason })).await;
                break;
            }
            incoming = recv_input(&mut app_input) => {
                let Some(message) = incoming else { break };
                if send_raw(&mut io, &message).await.is_err() {
                    break;
                }
            }
            _ = tokio::time::sleep_until(last_rx + Duration::from_secs(8)) => break,
            _ = tokio::time::sleep_until(next_beat) => {
                if send_raw(
                    &mut io,
                    &Message::Heartbeat(Heartbeat {
                        timestamp_ms: crate::proto::now_ms(),
                    }),
                )
                .await
                .is_err()
                {
                    break;
                }
                next_beat = Instant::now() + Duration::from_secs(2);
            }
            message = io.next() => {
                match message {
                    Ok(message) => {
                        last_rx = Instant::now();
                        if !on_message(message) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            changed = video.changed() => {
                if changed.is_err() {
                    break;
                }
                let frame = video.borrow_and_update().clone();
                if let Some(frame) = frame {
                    if io.write_frame(&frame).await.is_err() {
                        break;
                    }
                }
            }
        }
    }
}

async fn recv_input(input: &mut Option<mpsc::UnboundedReceiver<Message>>) -> Option<Message> {
    match input.as_mut() {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

async fn recv_fatal(fatal: &mut Option<mpsc::UnboundedReceiver<String>>) -> String {
    match fatal.as_mut() {
        Some(rx) => match rx.recv().await {
            Some(reason) => reason,
            None => std::future::pending().await,
        },
        None => std::future::pending().await,
    }
}

async fn send_raw<S>(io: &mut MessageReader<S>, message: &Message) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let frame = message.to_frame()?;
    io.write_frame(&frame).await
}

pub async fn viewer_session(mut tls: ClientStream, session: ViewerSession) -> Result<ViewerReport> {
    let mut report = ViewerReport::default();
    let device_id = crate::lock(&session.identity).device_id;
    let name = crate::lock(&session.identity).name.clone();
    write_message(
        &mut tls,
        &Message::Hello(Hello {
            protocol: PROTO_VERSION,
            device_id,
            name,
            role: ROLE_VIEWER,
        }),
    )
    .await?;
    let accept = match read_within(&mut tls, Duration::from_secs(70)).await? {
        Message::Accept(accept) => accept,
        Message::Reject(reject) => {
            report.rejected = Some(reject.reason.clone());
            let _ = session.events.send(UiEvent::Error(format!("Connection refused: {}", reject.reason)));
            return Ok(report);
        }
        other => bail!("unexpected reply {other:?}"),
    };
    if session.expected_device_id.is_some_and(|id| id != accept.device_id) {
        let _ = write_message(
            &mut tls,
            &Message::Goodbye(Goodbye {
                reason: "identity mismatch".into(),
            }),
        )
        .await;
        bail!("host identity did not match the discovered peer");
    }
    let decision = {
        let identity = crate::lock(&session.identity);
        identity.authorize(accept.device_id, session.peer_fp)
    };
    match decision {
        TrustDecision::PinMismatch => {
            let _ = write_message(
                &mut tls,
                &Message::Goodbye(Goodbye {
                    reason: "pin mismatch".into(),
                }),
            )
            .await;
            bail!("pin mismatch");
        }
        TrustDecision::Unknown => {
            crate::lock(&session.identity).trust(accept.device_id, &accept.name, session.peer_fp)?;
        }
        TrustDecision::Trusted => {}
    }
    report.accepted = true;
    write_message(
        &mut tls,
        &Message::OpenDesktop(OpenDesktop {
            display_id: 0,
            max_width: session.stream.max_width,
            max_height: session.stream.max_height,
            max_fps: session.stream.max_fps,
            codecs: vec![CODEC_JPEG],
            jpeg_quality: session.stream.jpeg_quality,
            chroma: session.stream.chroma,
        }),
    )
    .await?;
    let ready = match read_within(&mut tls, Duration::from_secs(15)).await? {
        Message::DesktopReady(ready) => ready,
        Message::Reject(reject) => {
            report.rejected = Some(reject.reason);
            return Ok(report);
        }
        other => bail!("expected DesktopReady, got {other:?}"),
    };
    let _ = session.events.send(UiEvent::Viewing {
        peer_name: accept.name.clone(),
        width: ready.width,
        height: ready.height,
    });
    let (jpeg_tx, jpeg_rx) = watch::channel(None::<(u64, usize, Vec<u8>)>);
    let frames = Arc::clone(&session.frames);
    let decoder = std::thread::spawn(move || decode_loop(jpeg_rx, frames));
    let events = session.events.clone();
    let stop = session.stop.clone();
    let (_video_tx, video_rx) = watch::channel(None::<Vec<u8>>);
    duplex_loop(
        tls,
        video_rx,
        Some(session.input),
        &stop,
        None,
        |message| match message {
            Message::VideoFrame(frame) => {
                report.frames += 1;
                let _ = jpeg_tx.send(Some((frame.sequence, frame.bytes.len(), frame.bytes)));
                true
            }
            Message::Heartbeat(_) => true,
            Message::Goodbye(goodbye) => {
                let _ = events.send(UiEvent::Status(goodbye.reason));
                false
            }
            _ => true,
        },
    )
    .await;
    drop(jpeg_tx);
    let _ = decoder.join();
    Ok(report)
}

fn decode_loop(mut jpeg_rx: watch::Receiver<Option<(u64, usize, Vec<u8>)>>, frames: Arc<FrameSlot>) {
    loop {
        match jpeg_rx.has_changed() {
            Err(_) => break,
            Ok(false) => std::thread::sleep(Duration::from_millis(2)),
            Ok(true) => {
                let update = jpeg_rx.borrow_and_update().clone();
                let Some((sequence, byte_len, jpeg)) = update else {
                    continue;
                };
                if let Ok((width, height, rgba)) = crate::host::decode_jpeg(&jpeg) {
                    *crate::lock(&frames.latest) = Some(crate::service::DecodedFrame {
                        width,
                        height,
                        rgba,
                        sequence,
                        byte_len,
                    });
                }
            }
        }
    }
}

pub async fn reject_busy(tcp: tokio::net::TcpStream, identity: &Identity) -> Result<()> {
    let (mut tls, _fp) = crate::transport::accept(tcp, identity).await?;
    let _ = read_within(&mut tls, Duration::from_secs(10)).await?;
    write_message(
        &mut tls,
        &Message::Reject(Reject {
            reason: "busy".into(),
        }),
    )
    .await?;
    Ok(())
}

async fn read_within<R>(reader: &mut R, limit: Duration) -> Result<Message>
where
    R: AsyncRead + Unpin,
{
    match timeout(limit, read_message(reader)).await {
        Ok(result) => result,
        Err(_) => bail!("timed out waiting for a message"),
    }
}

/// Video sender kept by the capture thread. Replacing the watch value keeps
/// the single queued frame.
pub struct VideoSlot {
    tx: watch::Sender<Option<Vec<u8>>>,
}

impl VideoSlot {
    fn send(&self, frame: Vec<u8>) {
        let _ = self.tx.send(Some(frame));
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{FakeInject, FakeSource, Injected};
    use crate::identity::Identity;
    use crate::proto::{KeyEvent, Pointer, BTN_LEFT};
    use std::sync::atomic::AtomicBool;
    use tokio::net::TcpListener;

    async fn pair(allow: bool) -> (ViewerReport, Arc<AtomicBool>, Arc<AtomicBool>, Arc<Mutex<Vec<Injected>>>) {
        let dir_host = std::env::temp_dir().join(format!("reach-host-{}", uuid::Uuid::new_v4()));
        let dir_view = std::env::temp_dir().join(format!("reach-view-{}", uuid::Uuid::new_v4()));
        let host_id = Arc::new(Mutex::new(Identity::load_or_create(&dir_host, Some("Host".into())).unwrap()));
        let view_id = Arc::new(Mutex::new(Identity::load_or_create(&dir_view, Some("Viewer".into())).unwrap()));
        if !allow {
            let viewer_device = crate::lock(&view_id).device_id;
            // A wrong pin makes the host reject before any frames.
            crate::lock(&host_id)
                .trust(viewer_device, "Viewer", [9u8; 32])
                .unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let host_identity = Arc::clone(&host_id);
        let opened = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicBool::new(false));
        let log = Arc::new(Mutex::new(Vec::new()));
        let opened_host = Arc::clone(&opened);
        let closed_host = Arc::clone(&closed);
        let log_host = Arc::clone(&log);
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let stop = Stop::new();
        let host_stop = stop.clone();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let snapshot = crate::lock(&host_identity).clone();
            let (tls, fp) = crate::transport::accept(tcp, &snapshot).await.unwrap();
            let session = HostSession {
                identity: host_identity,
                peer_fp: fp,
                admit: if allow { Admit::AllowUnknown } else { Admit::DenyUnknown },
                decision_slot: Arc::new(Mutex::new(None)),
                events: events_tx,
                stop: host_stop,
                source: Box::new(FakeSource::new(4, opened_host, closed_host)),
                inject: Box::new(FakeInject::new(log_host)),
            };
            host_session(tls, session).await
        });
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let expected = if allow {
            None
        } else {
            None
        };
        let snapshot = crate::lock(&view_id).clone();
        let (tls, fp) = crate::transport::connect(tcp, &snapshot, expected).await.unwrap();
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (viewer_events, _rx) = mpsc::unbounded_channel();
        let frames = Arc::new(FrameSlot::default());
        let viewer_stop = stop.clone();
        let viewer = tokio::spawn(async move {
            viewer_session(
                tls,
                ViewerSession {
                    identity: view_id,
                    peer_fp: fp,
                    expected_device_id: None,
                    events: viewer_events,
                    frames,
                    stop: viewer_stop,
                    input: input_rx,
                    stream: StreamSettings::default(),
                },
            )
            .await
        });
        if allow {
            let ready = std::time::Instant::now();
            let report = loop {
                if ready.elapsed() > Duration::from_secs(5) {
                    break viewer.await.unwrap().unwrap();
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                // The viewer task is still running. Send input once we know it
                // has had time to receive a frame by waiting below.
                break viewer_wait(viewer, input_tx, stop).await;
            };
            let _ = server.await;
            let _ = std::fs::remove_dir_all(dir_host);
            let _ = std::fs::remove_dir_all(dir_view);
            return (report, opened, closed, log);
        }
        let report = viewer.await.unwrap().unwrap();
        let _ = server.await;
        let _ = std::fs::remove_dir_all(dir_host);
        let _ = std::fs::remove_dir_all(dir_view);
        (report, opened, closed, log)
    }

    async fn viewer_wait(
        viewer: tokio::task::JoinHandle<Result<ViewerReport>>,
        input_tx: mpsc::UnboundedSender<Message>,
        stop: Stop,
    ) -> ViewerReport {
        tokio::time::sleep(Duration::from_millis(400)).await;
        let _ = input_tx.send(Message::Pointer(Pointer {
            x: 3,
            y: 4,
            buttons: BTN_LEFT,
            wheel: 0,
        }));
        let _ = input_tx.send(Message::Key(KeyEvent {
            hid: 0x04,
            down: true,
            modifiers: 0,
        }));
        tokio::time::sleep(Duration::from_millis(200)).await;
        stop.cancel();
        viewer.await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn pin_mismatch_sends_no_frames() {
        let (report, opened, _closed, _log) = pair(false).await;
        assert_eq!(report.rejected.as_deref(), Some("pin mismatch"));
        assert_eq!(report.frames, 0);
        assert!(!opened.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn allow_delivers_video_input_and_stop() {
        let (report, opened, closed, log) = pair(true).await;
        assert!(report.accepted);
        assert!(report.frames >= 1, "frames {}", report.frames);
        assert!(opened.load(std::sync::atomic::Ordering::SeqCst));
        assert!(closed.load(std::sync::atomic::Ordering::SeqCst));
        let events = crate::lock(&log);
        assert!(events.iter().any(|event| matches!(event, Injected::Pointer(_))));
        assert!(events.iter().any(|event| matches!(event, Injected::Key(_))));
    }
}
