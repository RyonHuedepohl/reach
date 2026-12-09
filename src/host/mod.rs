//! Screen capture and input injection. Platform backends sit behind the traits
//! so the session code does not mention Windows or macOS.

mod encode;
mod fake;

#[cfg(windows)]
mod windows;
#[cfg(target_os = "macos")]
mod macos;

pub use encode::{
    cover_source_rect, decode_jpeg, encode_jpeg, fit_size, match_size, scale_bgra, scale_bgra_cover,
};
pub use fake::{FakeInject, FakeSource, Injected};
use crate::geom::PointerMapper;
use crate::proto::{KeyEvent, Pointer};
use anyhow::Result;

#[derive(Clone)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
pub struct DesktopInfo {
    /// Width of the input coordinate space. Points on macOS, physical pixels
    /// on Windows.
    pub screen_width: u32,
    pub screen_height: u32,
    /// Physical pixels of the desktop. On a retina display this is larger
    /// than `screen_width`.
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub encoded_width: u32,
    pub encoded_height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
}

pub trait FrameSource: Send {
    fn open(&mut self, max_width: u32, max_height: u32) -> Result<DesktopInfo>;
    /// Change the encoded size used by later frames. `max_width` and
    /// `max_height` are in physical pixels.
    fn set_limit(&mut self, _max_width: u32, _max_height: u32) {}
    fn next_frame(&mut self) -> Result<Option<RawFrame>>;
    fn close(&mut self) {}
}

pub trait InputInject: Send {
    fn set_geometry(&mut self, geo: PointerMapper);
    fn pointer(&mut self, event: &Pointer);
    fn key(&mut self, event: &KeyEvent);
    fn release_all(&mut self) {}
}

pub fn system_capture() -> Result<Box<dyn FrameSource>> {
    #[cfg(windows)]
    {
        return Ok(Box::new(windows::WinCapture::new()));
    }
    #[cfg(target_os = "macos")]
    {
        return Ok(Box::new(macos::MacCapture::new()));
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        anyhow::bail!("screen capture is not implemented on this operating system");
    }
}

pub fn system_inject() -> Result<Box<dyn InputInject>> {
    #[cfg(windows)]
    {
        return Ok(Box::new(windows::WinInput::new()));
    }
    #[cfg(target_os = "macos")]
    {
        return Ok(Box::new(macos::MacInput::new()));
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        anyhow::bail!("input injection is not implemented on this operating system");
    }
}

pub fn enable_dpi_awareness() {
    #[cfg(windows)]
    windows::enable_dpi_awareness();
}
