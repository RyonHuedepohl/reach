//! The long-running peer: listen, discover, and run one session at a time.

use crate::discover::{lan_endpoints, Discovery, PeerView};
use crate::host::{system_capture, system_inject};
use crate::identity::{data_dir_from, fingerprint_full, Identity};
use crate::proto::{KeyEvent, Message, Pointer, StreamSettings, DEFAULT_PORT};
use crate::session::{host_session, reject_busy, viewer_session, Admit, HostSession, Stop, ViewerSession};
use anyhow::{anyhow, Context, Result};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

#[derive(Clone, Debug)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub sequence: u64,
    pub byte_len: usize,
}

#[derive(Default)]
pub struct FrameSlot {
    pub latest: Mutex<Option<DecodedFrame>>,
}

#[derive(Clone, Debug)]
pub enum UiEvent {
    Listening { port: u16, addresses: Vec<SocketAddr> },
    Status(String),
    Peers(Vec<PeerView>),
    Incoming { name: String, fingerprint: String },
    IncomingClosed,
    /// TLS finished. `known` means this certificate is already pinned.
    Authenticating { name: String, fingerprint: String, known: bool },
    Sharing { peer_name: String },
    Viewing { peer_name: String, width: u32, height: u32 },
    SessionEnded { reason: String },
    Error(String),
}

#[derive(Debug)]
pub enum Command {
    SetName(String),
    Connect(PeerView),
    ConnectAddr { addr: SocketAddr, name: String },
    Allow,
    Deny,
    Stop,
    Pointer(Pointer),
    Key(KeyEvent),
    SetStream(StreamSettings),
}

pub struct AppLaunch {
    pub cmd_tx: mpsc::UnboundedSender<Command>,
    pub event_rx: mpsc::UnboundedReceiver<UiEvent>,
    pub frames: Arc<FrameSlot>,
    pub fingerprint: String,
    pub short_fingerprint: String,
    pub name: String,
}

pub fn spawn(
    data_dir: Option<PathBuf>,
    name: Option<String>,
    connect: Option<SocketAddr>,
) -> Result<AppLaunch> {
    let dir = data_dir_from(data_dir);
    let identity = Identity::load_or_create(&dir, name)?;
    let fingerprint = identity.fingerprint();
    let launch_name = identity.name.clone();
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let frames = Arc::new(FrameSlot::default());
    let frames_bg = Arc::clone(&frames);
    std::thread::spawn(move || {
        let runtime = match tokio::runtime::Runtime::new() {
            Ok(runtime) => runtime,
            Err(err) => {
                let _ = event_tx.send(UiEvent::Error(format!("runtime failed: {err}")));
                return;
            }
        };
        runtime.block_on(async move {
            if let Err(err) = serve(identity, cmd_rx, event_tx.clone(), frames_bg, connect).await {
                let _ = event_tx.send(UiEvent::Error(format!("{err:#}")));
            }
        });
    });
    Ok(AppLaunch {
        cmd_tx,
        event_rx,
        frames,
        fingerprint: fingerprint_full(&fingerprint),
        short_fingerprint: crate::identity::fingerprint_short(&fingerprint),
        name: launch_name,
    })
}

struct Slot(Arc<AtomicBool>);

struct SlotGuard(Arc<AtomicBool>);

impl Slot {
    fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    fn try_acquire(&self) -> Option<SlotGuard> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| SlotGuard(Arc::clone(&self.0)))
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

async fn serve(
    identity: Identity,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: mpsc::UnboundedSender<UiEvent>,
    frames: Arc<FrameSlot>,
    connect: Option<SocketAddr>,
) -> Result<()> {
    let identity = Arc::new(Mutex::new(identity));
    let listener = bind_listener().await?;
    let port = listener.local_addr()?.port();
    let addresses = lan_endpoints(port);
    tracing::info!(port, ?addresses, "listening");
    let _ = events.send(UiEvent::Listening { port, addresses });
    let device_id = crate::lock(&identity).device_id;
    let name = crate::lock(&identity).name.clone();
    let (mut discovery, mut peer_rx) = match Discovery::start(device_id, &name, port) {
        Ok((discovery, peer_rx)) => (Some(discovery), Some(peer_rx)),
        Err(err) => {
            let _ = events.send(UiEvent::Status(format!(
                "Nearby discovery is unavailable: {err:#}"
            )));
            (None, None)
        }
    };
    let slot = Slot::new();
    let decision_slot = Arc::new(Mutex::new(None::<oneshot::Sender<bool>>));
    let viewer_input: Arc<Mutex<Option<mpsc::UnboundedSender<Message>>>> = Arc::new(Mutex::new(None));
    let session_stop: Arc<Mutex<Option<Stop>>> = Arc::new(Mutex::new(None));
    let stream_settings = Arc::new(Mutex::new(StreamSettings::default()));
    if let Some(addr) = connect {
        let _ = events.send(UiEvent::Status(format!("Connecting to {addr}")));
        start_viewer(
            vec![addr],
            None,
            "Desktop".into(),
            Arc::clone(&identity),
            &slot,
            Arc::clone(&frames),
            events.clone(),
            Arc::clone(&viewer_input),
            Arc::clone(&session_stop),
            Arc::clone(&stream_settings),
        );
    }
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (tcp, _addr) = accepted.context("accept")?;
                if let Some(guard) = slot.try_acquire() {
                    let identity = Arc::clone(&identity);
                    let events = events.clone();
                    let decision_slot = Arc::clone(&decision_slot);
                    let session_stop = Arc::clone(&session_stop);
                    tokio::spawn(async move {
                        let stop = Stop::new();
                        *crate::lock(&session_stop) = Some(stop.clone());
                        let reason = Arc::new(Mutex::new("disconnected".to_string()));
                        let end = EndGuard {
                            events: events.clone(),
                            reason: Arc::clone(&reason),
                            _guard: guard,
                        };
                        let result = async {
                            let snapshot = crate::lock(&identity).clone();
                            let (tls, fp) = crate::transport::accept(tcp, &snapshot).await?;
                            let source = system_capture()?;
                            let inject = system_inject()?;
                            host_session(tls, HostSession {
                                identity,
                                peer_fp: fp,
                                admit: Admit::Ask,
                                decision_slot,
                                events: events.clone(),
                                stop,
                                source,
                                inject,
                            }).await
                        }.await;
                        if let Err(err) = result {
                            *crate::lock(&reason) = err.to_string();
                        }
                        *crate::lock(&session_stop) = None;
                        drop(end);
                    });
                } else {
                    let identity = Arc::clone(&identity);
                    tokio::spawn(async move {
                        let snapshot = crate::lock(&identity).clone();
                        let _ = reject_busy(tcp, &snapshot).await;
                    });
                }
            }
            command = commands.recv() => {
                let Some(command) = command else { break };
                match command {
                    Command::SetName(name) => {
                        if let Err(err) = crate::lock(&identity).set_name(name.clone()) {
                            let _ = events.send(UiEvent::Error(err.to_string()));
                        } else if let Some(discovery) = discovery.as_mut() {
                            let id = crate::lock(&identity).device_id;
                            if let Err(err) = discovery.set_name(id, &crate::lock(&identity).name, port) {
                                let _ = events.send(UiEvent::Status(format!("Could not update the advertised name: {err:#}")));
                            }
                        }
                    }
                    Command::Connect(peer) => start_viewer(
                        dial_targets(&peer),
                        Some(peer.device_id),
                        peer.name,
                        Arc::clone(&identity),
                        &slot,
                        Arc::clone(&frames),
                        events.clone(),
                        Arc::clone(&viewer_input),
                        Arc::clone(&session_stop),
                        Arc::clone(&stream_settings),
                    ),
                    Command::ConnectAddr { addr, name } => start_viewer(
                        vec![addr],
                        None,
                        name,
                        Arc::clone(&identity),
                        &slot,
                        Arc::clone(&frames),
                        events.clone(),
                        Arc::clone(&viewer_input),
                        Arc::clone(&session_stop),
                        Arc::clone(&stream_settings),
                    ),
                    Command::SetStream(settings) => {
                        *crate::lock(&stream_settings) = settings;
                        if let Some(tx) = crate::lock(&viewer_input).as_ref() {
                            let _ = tx.send(Message::Configure(settings));
                        }
                    }
                    Command::Allow => {
                        if let Some(sender) = crate::lock(&decision_slot).take() {
                            let _ = sender.send(true);
                        }
                    }
                    Command::Deny => {
                        if let Some(sender) = crate::lock(&decision_slot).take() {
                            let _ = sender.send(false);
                        }
                    }
                    Command::Stop => {
                        if let Some(stop) = crate::lock(&session_stop).as_ref() {
                            stop.cancel();
                        }
                    }
                    Command::Pointer(pointer) => {
                        if let Some(tx) = crate::lock(&viewer_input).as_ref() {
                            let _ = tx.send(Message::Pointer(pointer));
                        }
                    }
                    Command::Key(key) => {
                        if let Some(tx) = crate::lock(&viewer_input).as_ref() {
                            let _ = tx.send(Message::Key(key));
                        }
                    }
                }
            }
            peers = async {
                match peer_rx.as_mut() {
                    Some(peer_rx) => peer_rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(peers) = peers {
                    for peer in &peers {
                        tracing::info!(name = %peer.name, addr = %peer.addr, candidates = peer.candidates.len(), "discovered peer");
                    }
                    let _ = events.send(UiEvent::Peers(peers));
                }
            }
        }
    }
    Ok(())
}

fn dial_targets(peer: &PeerView) -> Vec<SocketAddr> {
    if peer.candidates.is_empty() {
        vec![peer.addr]
    } else {
        peer.candidates.clone()
    }
}

async fn connect_tcp(targets: &[SocketAddr]) -> Result<TcpStream> {
    if targets.is_empty() {
        anyhow::bail!("no address to connect to");
    }
    let mut errors = Vec::new();
    for addr in targets {
        match timeout(Duration::from_secs(8), TcpStream::connect(*addr)).await {
            Ok(Ok(stream)) => {
                tracing::info!(%addr, "connected");
                return Ok(stream);
            }
            Ok(Err(err)) => errors.push(format!("{addr}: {err}")),
            Err(_) => errors.push(format!("{addr}: timed out")),
        }
    }
    Err(anyhow!("could not connect ({})", errors.join("; ")))
}

fn start_viewer(
    targets: Vec<SocketAddr>,
    expected_device_id: Option<[u8; 16]>,
    name: String,
    identity: Arc<Mutex<Identity>>,
    slot: &Slot,
    frames: Arc<FrameSlot>,
    events: mpsc::UnboundedSender<UiEvent>,
    viewer_input: Arc<Mutex<Option<mpsc::UnboundedSender<Message>>>>,
    session_stop: Arc<Mutex<Option<Stop>>>,
    stream_settings: Arc<Mutex<StreamSettings>>,
) {
    let Some(guard) = slot.try_acquire() else {
        let _ = events.send(UiEvent::Error("Already in a session".into()));
        return;
    };
    *crate::lock(&frames.latest) = None;
    let expected_fp = expected_device_id.and_then(|id| crate::lock(&identity).pinned_fingerprint(id));
    let stop = Stop::new();
    *crate::lock(&session_stop) = Some(stop.clone());
    let (input_tx, input_rx) = mpsc::unbounded_channel();
    *crate::lock(&viewer_input) = Some(input_tx);
    let stream = *crate::lock(&stream_settings);
    let where_to = targets
        .first()
        .map(|addr| addr.to_string())
        .unwrap_or_else(|| name.clone());
    let _ = events.send(UiEvent::Status(format!("Connecting to {where_to}")));
    tokio::spawn(async move {
        let reason = Arc::new(Mutex::new("disconnected".to_string()));
        let end = EndGuard {
            events: events.clone(),
            reason: Arc::clone(&reason),
            _guard: guard,
        };
        let result = async {
            let tcp = connect_tcp(&targets).await?;
            let snapshot = crate::lock(&identity).clone();
            let (tls, fp) = crate::transport::connect(tcp, &snapshot, expected_fp).await?;
            let known = snapshot.trusted.iter().any(|peer| peer.fingerprint == fp);
            let _ = events.send(UiEvent::Authenticating {
                name: name.clone(),
                fingerprint: fingerprint_full(&fp),
                known,
            });
            viewer_session(
                tls,
                ViewerSession {
                    identity,
                    peer_fp: fp,
                    expected_device_id,
                    events,
                    frames,
                    stop,
                    input: input_rx,
                    stream,
                },
            )
            .await
            .map(|_| ())
        }
        .await;
        if let Err(err) = result {
            *crate::lock(&reason) = err.to_string();
        }
        *crate::lock(&viewer_input) = None;
        *crate::lock(&session_stop) = None;
        drop(end);
    });
}

struct EndGuard {
    events: mpsc::UnboundedSender<UiEvent>,
    reason: Arc<Mutex<String>>,
    _guard: SlotGuard,
}

impl Drop for EndGuard {
    fn drop(&mut self) {
        let reason = crate::lock(&self.reason).clone();
        let _ = self.events.send(UiEvent::SessionEnded { reason });
    }
}

async fn bind_listener() -> Result<TcpListener> {
    for port in DEFAULT_PORT..DEFAULT_PORT + 20 {
        if let Ok(listener) = TcpListener::bind(("0.0.0.0", port)).await {
            return Ok(listener);
        }
    }
    TcpListener::bind(("0.0.0.0", 0))
        .await
        .context("binding a listen port")
}
