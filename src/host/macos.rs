//! ScreenCaptureKit capture and CGEvent injection.
//!
//! This module is compiled only on macOS. Screen Recording and Accessibility
//! must be granted to the signed binary; see the README.

use crate::geom::{button_edges, PointerMapper};
use crate::host::encode::{fit_size, scale_bgra};
use crate::host::{DesktopInfo, FrameSource, InputInject, RawFrame};
use crate::keys::host_key;
use crate::proto::{KeyEvent, Pointer, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT};
use anyhow::{anyhow, Context, Result};
use core_graphics::event::{
    CGEvent, CGEventTapLocation, CGEventType, CGMouseButton, ScrollEventUnit,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;
use screencapturekit::cm::CMSampleBufferExt;
use screencapturekit::cv::CVPixelBufferLockFlags;
use screencapturekit::prelude::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub struct MacCapture {
    latest: Arc<Mutex<Option<RawFrame>>>,
    seq: Arc<AtomicU64>,
    seen: u64,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    info: DesktopInfo,
    display_id: u32,
    pixel_w: u32,
    pixel_h: u32,
    opened: bool,
}

impl MacCapture {
    pub fn new() -> Self {
        Self {
            latest: Arc::new(Mutex::new(None)),
            seq: Arc::new(AtomicU64::new(0)),
            seen: 0,
            stop: Arc::new(AtomicBool::new(false)),
            worker: None,
            info: DesktopInfo {
                screen_width: 1,
                screen_height: 1,
                pixel_width: 1,
                pixel_height: 1,
                encoded_width: 1,
                encoded_height: 1,
                origin_x: 0,
                origin_y: 0,
            },
            display_id: 0,
            pixel_w: 1,
            pixel_h: 1,
            opened: false,
        }
    }

    fn start_worker(&mut self) {
        let display_id = self.display_id;
        let encoded_w = self.info.encoded_width;
        let encoded_h = self.info.encoded_height;
        let latest = Arc::clone(&self.latest);
        let seq = Arc::clone(&self.seq);
        self.stop.store(false, Ordering::SeqCst);
        let stop = Arc::clone(&self.stop);
        self.worker = Some(thread::spawn(move || {
            if let Err(err) = capture_loop(display_id, encoded_w, encoded_h, latest, seq, stop.clone())
            {
                tracing::error!("screen capture stopped: {err:#}");
                stop.store(true, Ordering::SeqCst);
            }
        }));
    }
}

impl FrameSource for MacCapture {
    fn open(&mut self, max_width: u32, max_height: u32) -> Result<DesktopInfo> {
        let content = SCShareableContent::get().map_err(|err| anyhow!("shareable content: {err}"))?;
        let display = content
            .displays()
            .into_iter()
            .next()
            .context("no display")?;
        let frame = display.frame();
        let point_w = frame.size.width.round().max(1.0) as u32;
        let point_h = frame.size.height.round().max(1.0) as u32;
        let pixel_w = display.width().max(1);
        let pixel_h = display.height().max(1);
        let (encoded_w, encoded_h) = fit_size(pixel_w, pixel_h, max_width, max_height);
        self.display_id = display.display_id();
        self.pixel_w = pixel_w;
        self.pixel_h = pixel_h;
        self.opened = true;
        self.info = DesktopInfo {
            screen_width: point_w,
            screen_height: point_h,
            pixel_width: pixel_w,
            pixel_height: pixel_h,
            encoded_width: encoded_w,
            encoded_height: encoded_h,
            origin_x: frame.origin.x.round() as i32,
            origin_y: frame.origin.y.round() as i32,
        };
        self.close();
        self.start_worker();
        Ok(self.info)
    }

    fn set_limit(&mut self, max_width: u32, max_height: u32) {
        if !self.opened {
            return;
        }
        let (encoded_w, encoded_h) = fit_size(self.pixel_w, self.pixel_h, max_width, max_height);
        if encoded_w == self.info.encoded_width
            && encoded_h == self.info.encoded_height
            && self.worker.is_some()
        {
            return;
        }
        self.info.encoded_width = encoded_w;
        self.info.encoded_height = encoded_h;
        self.close();
        self.start_worker();
    }

    fn next_frame(&mut self) -> Result<Option<RawFrame>> {
        let current = self.seq.load(Ordering::Acquire);
        if current == self.seen {
            thread::sleep(Duration::from_millis(8));
            return Ok(None);
        }
        self.seen = current;
        Ok(crate::lock(&self.latest).clone())
    }

    fn close(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for MacCapture {
    fn drop(&mut self) {
        self.close();
    }
}

fn capture_loop(
    display_id: u32,
    encoded_w: u32,
    encoded_h: u32,
    latest: Arc<Mutex<Option<RawFrame>>>,
    seq: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let content = SCShareableContent::get().map_err(|err| anyhow!("{err}"))?;
    let display = content
        .displays()
        .into_iter()
        .find(|display| display.display_id() == display_id)
        .context("display disappeared")?;
    let filter = SCContentFilter::create()
        .with_display(&display)
        .with_excluding_windows(&[])
        .build()
        .map_err(|err| anyhow!("content filter: {err}"))?;
    let config = SCStreamConfiguration::new()
        .with_width(encoded_w)
        .with_height(encoded_h)
        .with_pixel_format(PixelFormat::BGRA)
        .with_shows_cursor(true);
    let handler = FrameHandler {
        latest,
        seq,
        encoded_w,
        encoded_h,
    };
    let mut stream = SCStream::new(&filter, &config).map_err(|err| anyhow!("stream: {err}"))?;
    stream
        .add_output_handler(handler, SCStreamOutputType::Screen)
        .map_err(|err| anyhow!("stream output: {err}"))?;
    stream
        .start_capture()
        .map_err(|err| anyhow!("start capture: {err}"))?;
    while !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(30));
    }
    stream
        .stop_capture()
        .map_err(|err| anyhow!("stop capture: {err}"))?;
    Ok(())
}

struct FrameHandler {
    latest: Arc<Mutex<Option<RawFrame>>>,
    seq: Arc<AtomicU64>,
    encoded_w: u32,
    encoded_h: u32,
}

impl SCStreamOutputTrait for FrameHandler {
    fn did_output_sample_buffer(&self, sample: CMSampleBuffer, output_type: SCStreamOutputType) {
        if !matches!(output_type, SCStreamOutputType::Screen) {
            return;
        }
        let Some(pixel_buffer) = sample.pixel_buffer() else {
            return;
        };
        let Ok(guard) = pixel_buffer.lock(CVPixelBufferLockFlags::READ_ONLY) else {
            return;
        };
        let width = guard.width() as u32;
        let height = guard.height() as u32;
        let stride = guard.bytes_per_row() as usize;
        let Some(bytes) = (unsafe { guard.as_slice() }) else {
            return;
        };
        let packed = pack_bgra(bytes, width, height, stride);
        let bgra = match scale_bgra(&packed, width, height, self.encoded_w, self.encoded_h) {
            Ok(bgra) => bgra,
            Err(_) => return,
        };
        *crate::lock(&self.latest) = Some(RawFrame {
            width: self.encoded_w,
            height: self.encoded_h,
            bgra,
        });
        self.seq.fetch_add(1, Ordering::Release);
    }
}

fn pack_bgra(src: &[u8], width: u32, height: u32, stride: usize) -> Vec<u8> {
    let row_bytes = width as usize * 4;
    if stride == row_bytes {
        return src.to_vec();
    }
    let mut packed = Vec::with_capacity(row_bytes * height as usize);
    for y in 0..height as usize {
        let start = y * stride;
        let end = start + row_bytes;
        if end <= src.len() {
            packed.extend_from_slice(&src[start..end]);
        }
    }
    packed
}

pub struct MacInput {
    geo: PointerMapper,
    buttons: u8,
    keys_down: Vec<u16>,
}

impl MacInput {
    pub fn new() -> Self {
        Self {
            geo: PointerMapper {
                origin_x: 0,
                origin_y: 0,
                screen_w: 1,
                screen_h: 1,
                encoded_w: 1,
                encoded_h: 1,
            },
            buttons: 0,
            keys_down: Vec::new(),
        }
    }
}

impl InputInject for MacInput {
    fn set_geometry(&mut self, geo: PointerMapper) {
        self.geo = geo;
    }

    fn pointer(&mut self, event: &Pointer) {
        let (x, y) = self.geo.to_screen(event.x, event.y);
        let (down, up) = button_edges(self.buttons, event.buttons);
        let _ = post_mouse(x, y, mouse_move_kind(event.buttons), CGMouseButton::Left);
        if down & BTN_LEFT != 0 {
            let _ = post_mouse(x, y, CGEventType::LeftMouseDown, CGMouseButton::Left);
        }
        if up & BTN_LEFT != 0 {
            let _ = post_mouse(x, y, CGEventType::LeftMouseUp, CGMouseButton::Left);
        }
        if down & BTN_RIGHT != 0 {
            let _ = post_mouse(x, y, CGEventType::RightMouseDown, CGMouseButton::Right);
        }
        if up & BTN_RIGHT != 0 {
            let _ = post_mouse(x, y, CGEventType::RightMouseUp, CGMouseButton::Right);
        }
        if down & BTN_MIDDLE != 0 {
            let _ = post_mouse(x, y, CGEventType::OtherMouseDown, CGMouseButton::Center);
        }
        if up & BTN_MIDDLE != 0 {
            let _ = post_mouse(x, y, CGEventType::OtherMouseUp, CGMouseButton::Center);
        }
        self.buttons = event.buttons;
        if event.wheel != 0 {
            let lines = (event.wheel.clamp(-1200, 1200) / 120).clamp(-10, 10);
            let lines = if lines == 0 {
                event.wheel.signum()
            } else {
                lines
            };
            let _ = post_scroll(lines);
        }
    }

    fn key(&mut self, event: &KeyEvent) {
        let Some(key) = host_key(event.hid) else {
            return;
        };
        let Some(mac) = key.mac else {
            return;
        };
        if event.down {
            if !self.keys_down.contains(&event.hid) {
                self.keys_down.push(event.hid);
            }
        } else {
            self.keys_down.retain(|hid| *hid != event.hid);
        }
        let _ = post_key(mac, event.down);
    }

    fn release_all(&mut self) {
        let pressed = std::mem::take(&mut self.keys_down);
        for hid in pressed {
            if let Some(key) = host_key(hid).and_then(|key| key.mac) {
                let _ = post_key(key, false);
            }
        }
        if self.buttons != 0 {
            let (x, y) = self.geo.to_screen(0, 0);
            if self.buttons & BTN_LEFT != 0 {
                let _ = post_mouse(x, y, CGEventType::LeftMouseUp, CGMouseButton::Left);
            }
            if self.buttons & BTN_RIGHT != 0 {
                let _ = post_mouse(x, y, CGEventType::RightMouseUp, CGMouseButton::Right);
            }
            if self.buttons & BTN_MIDDLE != 0 {
                let _ = post_mouse(x, y, CGEventType::OtherMouseUp, CGMouseButton::Center);
            }
            self.buttons = 0;
        }
    }
}

fn mouse_move_kind(buttons: u8) -> CGEventType {
    if buttons & BTN_LEFT != 0 {
        CGEventType::LeftMouseDragged
    } else if buttons & BTN_RIGHT != 0 {
        CGEventType::RightMouseDragged
    } else if buttons & BTN_MIDDLE != 0 {
        CGEventType::OtherMouseDragged
    } else {
        CGEventType::MouseMoved
    }
}

fn event_source() -> Result<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
        .map_err(|_| anyhow!("event source"))
}

fn post_mouse(x: i32, y: i32, kind: CGEventType, button: CGMouseButton) -> Result<()> {
    let event = CGEvent::new_mouse_event(
        event_source()?,
        kind,
        CGPoint::new(x as f64, y as f64),
        button,
    )
    .map_err(|_| anyhow!("mouse event"))?;
    event.post(CGEventTapLocation::HID);
    Ok(())
}

fn post_key(code: u16, down: bool) -> Result<()> {
    let event = CGEvent::new_keyboard_event(event_source()?, code, down)
        .map_err(|_| anyhow!("keyboard event"))?;
    event.post(CGEventTapLocation::HID);
    Ok(())
}

fn post_scroll(lines: i32) -> Result<()> {
    let event = CGEvent::new_scroll_event(event_source()?, ScrollEventUnit::LINE, 1, lines, 0, 0)
        .map_err(|_| anyhow!("scroll event"))?;
    event.post(CGEventTapLocation::HID);
    Ok(())
}
