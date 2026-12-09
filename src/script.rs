//! Scripted loopback used by the two-process test.
//!
//! The host shares a synthetic pattern, never the real desktop, and never
//! prompts. The GUI does not call this module.

use crate::host::{FakeInject, FakeSource};
use crate::identity::Identity;
use crate::session::{host_session, viewer_session, Admit, HostSession, Stop, ViewerSession};
use crate::transport::{accept, connect};
use anyhow::{bail, Context, Result};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

pub struct ScriptConfig {
    pub role: String,
    pub data_dir: PathBuf,
    pub decision: String,
    pub port_file: Option<PathBuf>,
    pub connect: Option<SocketAddr>,
    pub expect: String,
}

pub async fn run(config: ScriptConfig) -> Result<()> {
    match config.role.as_str() {
        "host" => run_host(config).await,
        "viewer" => run_viewer(config).await,
        other => bail!("unknown script role {other}"),
    }
}

async fn run_host(config: ScriptConfig) -> Result<()> {
    let identity = Arc::new(Mutex::new(Identity::load_or_create(
        &config.data_dir,
        Some("ScriptHost".into()),
    )?));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    if let Some(path) = &config.port_file {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, port.to_string())?;
    }
    let (tcp, _) = tokio::time::timeout(std::time::Duration::from_secs(20), listener.accept())
        .await
        .context("timed out waiting for the viewer")??;
    let (tls, fp) = accept(tcp, &crate::lock(&identity)).await?;
    let opened = Arc::new(AtomicBool::new(false));
    let closed = Arc::new(AtomicBool::new(false));
    let log = Arc::new(Mutex::new(Vec::new()));
    let admit = if config.decision == "allow" {
        Admit::AllowUnknown
    } else {
        Admit::DenyUnknown
    };
    let (events, _rx) = mpsc::unbounded_channel();
    let result = host_session(
        tls,
        HostSession {
            identity,
            peer_fp: fp,
            admit,
            decision_slot: Arc::new(Mutex::new(None)),
            events,
            stop: Stop::new(),
            source: Box::new(FakeSource::new(4, Arc::clone(&opened), Arc::clone(&closed))),
            inject: Box::new(FakeInject::new(Arc::clone(&log))),
        },
    )
    .await;
    let injected = crate::lock(&log);
    let pointers = injected
        .iter()
        .filter(|event| matches!(event, crate::host::Injected::Pointer(_)))
        .count();
    let keys = injected
        .iter()
        .filter(|event| matches!(event, crate::host::Injected::Key(_)))
        .count();
    std::fs::write(
        config.data_dir.join("host-result.txt"),
        format!(
            "opened={}\nclosed={}\npointers={pointers}\nkeys={keys}\n",
            opened.load(std::sync::atomic::Ordering::SeqCst),
            closed.load(std::sync::atomic::Ordering::SeqCst)
        ),
    )?;
    result
}

async fn run_viewer(config: ScriptConfig) -> Result<()> {
    let addr = config.connect.context("viewer script needs --connect")?;
    let identity = Arc::new(Mutex::new(Identity::load_or_create(
        &config.data_dir,
        Some("ScriptViewer".into()),
    )?));
    let tcp = tokio::net::TcpStream::connect(addr).await?;
    let (tls, fp) = connect(tcp, &crate::lock(&identity), None).await?;
    let (input_tx, input_rx) = mpsc::unbounded_channel();
    let (events, _rx) = mpsc::unbounded_channel();
    let frames = Arc::new(crate::service::FrameSlot::default());
    let stop = Stop::new();
    let stop_bg = stop.clone();
    let sender = input_tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let _ = sender.send(crate::proto::Message::Pointer(crate::proto::Pointer {
            x: 2,
            y: 3,
            buttons: crate::proto::BTN_LEFT,
            wheel: 0,
        }));
        let _ = sender.send(crate::proto::Message::Key(crate::proto::KeyEvent {
            hid: 0x04,
            down: true,
            modifiers: 0,
        }));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        stop_bg.cancel();
    });
    let report = viewer_session(
        tls,
        ViewerSession {
            identity,
            peer_fp: fp,
            expected_device_id: None,
            events,
            frames,
            stop,
            input: input_rx,
            stream: crate::proto::StreamSettings::default(),
        },
    )
    .await?;
    let rejected = report.rejected.clone().unwrap_or_default();
    std::fs::write(
        config.data_dir.join("viewer-result.txt"),
        format!("frames={}\nrejected={rejected}\naccepted={}\n", report.frames, report.accepted),
    )?;
    match config.expect.as_str() {
        "deny" => {
            if report.frames != 0 || rejected != "denied" {
                bail!("expected a denial with no frames, got frames={} rejected={rejected}", report.frames);
            }
        }
        "frames" => {
            if !report.accepted || report.frames == 0 {
                bail!("expected video frames, got {report:?}");
            }
        }
        other => bail!("unknown expectation {other}"),
    }
    let _ = input_tx;
    Ok(())
}

pub async fn write_port(path: &std::path::Path, port: u16) -> Result<()> {
    let mut file = tokio::fs::File::create(path).await?;
    file.write_all(port.to_string().as_bytes()).await?;
    Ok(())
}
