//! Synthetic capture and input used by tests. This never reads the real desktop.

use crate::geom::PointerMapper;
use crate::host::{DesktopInfo, FrameSource, InputInject, RawFrame};
use crate::proto::{KeyEvent, Pointer};
use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Injected {
    Pointer(Pointer),
    Key(KeyEvent),
    Release,
}

pub struct FakeSource {
    pub frames: u32,
    sent: u32,
    opened: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    info: DesktopInfo,
}

impl FakeSource {
    pub fn new(frames: u32, opened: Arc<AtomicBool>, closed: Arc<AtomicBool>) -> Self {
        Self {
            frames,
            sent: 0,
            opened,
            closed,
            info: DesktopInfo {
                screen_width: 16,
                screen_height: 16,
                pixel_width: 16,
                pixel_height: 16,
                encoded_width: 16,
                encoded_height: 16,
                origin_x: 0,
                origin_y: 0,
            },
        }
    }
}

impl FrameSource for FakeSource {
    fn open(&mut self, _max_width: u32, _max_height: u32) -> Result<DesktopInfo> {
        self.opened.store(true, Ordering::SeqCst);
        Ok(self.info)
    }

    fn next_frame(&mut self) -> Result<Option<RawFrame>> {
        if self.closed.load(Ordering::SeqCst) || self.sent >= self.frames {
            thread::sleep(Duration::from_millis(15));
            return Ok(None);
        }
        self.sent += 1;
        let mut bgra = vec![0u8; 16 * 16 * 4];
        bgra.fill(40u8.saturating_mul(self.sent as u8));
        Ok(Some(RawFrame {
            width: 16,
            height: 16,
            bgra,
        }))
    }

    fn close(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

#[derive(Clone)]
pub struct FakeInject {
    log: Arc<Mutex<Vec<Injected>>>,
}

impl FakeInject {
    pub fn new(log: Arc<Mutex<Vec<Injected>>>) -> Self {
        Self { log }
    }

    pub fn record(&self, event: Injected) {
        crate::lock(&self.log).push(event);
    }
}

impl InputInject for FakeInject {
    fn set_geometry(&mut self, _geo: PointerMapper) {}

    fn pointer(&mut self, event: &Pointer) {
        self.record(Injected::Pointer(event.clone()));
    }

    fn key(&mut self, event: &KeyEvent) {
        self.record(Injected::Key(event.clone()));
    }

    fn release_all(&mut self) {
        self.record(Injected::Release);
    }
}
