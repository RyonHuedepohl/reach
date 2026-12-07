//! Reach listens and dials. Either computer can start a session.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{Context, Result};
use clap::Parser;
use reach::host::enable_dpi_awareness;
use reach::identity::data_dir_from;
use reach::script::{run, ScriptConfig};
use reach::service;
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Parser, Debug)]
#[command(name = "reach", about = "Encrypted peer remote desktop")]
struct Args {
    /// Configuration directory. Defaults to the per-user Reach folder.
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Connect to host:port on startup.
    #[arg(long)]
    connect: Option<String>,
    /// Override the advertised device name.
    #[arg(long)]
    name: Option<String>,
    /// Test-only loopback. Shares a synthetic pattern, never the real desktop.
    #[arg(long, hide = true, value_parser = ["host", "viewer"])]
    script: Option<String>,
    /// `allow` or `deny`, used with `--script host`.
    #[arg(long, hide = true, value_parser = ["allow", "deny"])]
    decision: Option<String>,
    /// File that `--script host` writes its listen port into.
    #[arg(long, hide = true)]
    port_file: Option<PathBuf>,
    /// `frames` or `deny`, used with `--script viewer`.
    #[arg(long, hide = true, value_parser = ["frames", "deny"])]
    expect: Option<String>,
}

#[path = "app.rs"]
mod app;

fn main() {
    let args = Args::parse();
    if let Err(err) = try_main(args) {
        eprintln!("reach: {err:#}");
        std::process::exit(1);
    }
}

fn try_main(args: Args) -> Result<()> {
    if let Some(role) = args.script.clone() {
        let dir = data_dir_from(args.data_dir.clone());
        std::fs::create_dir_all(&dir)?;
        let runtime = tokio::runtime::Runtime::new()?;
        return runtime.block_on(run(ScriptConfig {
            role,
            data_dir: dir,
            decision: args.decision.unwrap_or_else(|| "deny".into()),
            port_file: args.port_file,
            connect: args
                .connect
                .as_deref()
                .map(parse_connect)
                .transpose()?,
            expect: args.expect.unwrap_or_else(|| "frames".into()),
        }));
    }

    enable_dpi_awareness();
    let dir = data_dir_from(args.data_dir.clone());
    std::fs::create_dir_all(&dir)?;
    init_log(&dir);
    let connect = args
        .connect
        .as_deref()
        .map(parse_connect)
        .transpose()
        .context("parsing --connect")?;
    let launch = service::spawn(args.data_dir, args.name, connect)?;
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([980.0, 700.0])
            .with_min_inner_size([720.0, 560.0])
            .with_title("Reach"),
        ..Default::default()
    };
    eframe::run_native(
        "Reach",
        options,
        Box::new(|_cc| Ok(Box::new(app::ReachApp::new(launch)))),
    )
    .map_err(|err| anyhow::anyhow!("{err}"))
}

fn parse_connect(text: &str) -> Result<SocketAddr> {
    text.parse()
        .with_context(|| format!("expected host:port, got {text}"))
}

fn init_log(dir: &std::path::Path) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("reach.log"))
        .ok();
    if let Some(file) = file {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(Mutex::new(Tee {
                file: Arc::new(Mutex::new(file)),
            }))
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    }
}

struct Tee {
    file: Arc<Mutex<std::fs::File>>,
}

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stderr().write_all(buf);
        if let Ok(mut file) = self.file.lock() {
            let _ = file.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
