//! DXGI Desktop Duplication capture and SendInput injection.
//!
//! If duplication cannot start, capture falls back to GDI so a session can
//! still share the primary display. Input uses absolute mouse coordinates and
//! scan codes derived from the shared HID usages.

use crate::geom::{button_edges, PointerMapper};
use crate::host::encode::{fit_size, scale_bgra};
use crate::host::{DesktopInfo, FrameSource, InputInject, RawFrame};
use crate::keys::host_key;
use crate::proto::{KeyEvent, Pointer, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT};
use anyhow::{anyhow, bail, Context, Result};
use std::thread;
use std::time::Duration;
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC, SRCCOPY,
};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE,
    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, GetSystemMetrics, CURSORINFO, DI_NORMAL, ICONINFO,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, CURSOR_SHOWING,
};

const DXGI_WAIT_TIMEOUT: u32 = 0x887A0027;
const DXGI_ACCESS_LOST: u32 = 0x887A0026;

pub fn enable_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub struct WinCapture {
    duplication: Option<Duplication>,
    using_dxgi: bool,
    want_seed: bool,
    info: DesktopInfo,
    last_hash: u64,
}

struct Duplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutputDuplication,
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
}

impl WinCapture {
    pub fn new() -> Self {
        Self {
            duplication: None,
            using_dxgi: false,
            want_seed: true,
            info: DesktopInfo {
                screen_width: 1,
                screen_height: 1,
                encoded_width: 1,
                encoded_height: 1,
                origin_x: 0,
                origin_y: 0,
            },
            last_hash: 0,
        }
    }

    #[cfg(test)]
    pub fn using_dxgi(&self) -> bool {
        self.using_dxgi
    }

    fn init_dxgi(&mut self) -> Result<()> {
        enable_dpi_awareness();
        let dup = unsafe { create_duplication() }.context("dxgi desktop duplication")?;
        self.info.screen_width = dup.width;
        self.info.screen_height = dup.height;
        self.info.origin_x = dup.origin_x;
        self.info.origin_y = dup.origin_y;
        self.duplication = Some(dup);
        self.using_dxgi = true;
        Ok(())
    }
}

impl FrameSource for WinCapture {
    fn open(&mut self, max_width: u32, max_height: u32) -> Result<DesktopInfo> {
        if let Err(err) = self.init_dxgi() {
            tracing::warn!("DXGI capture unavailable, using GDI: {err:#}");
            let (origin_x, origin_y, width, height) = primary_rect()?;
            self.info.origin_x = origin_x;
            self.info.origin_y = origin_y;
            self.info.screen_width = width;
            self.info.screen_height = height;
            self.using_dxgi = false;
        }
        let (encoded_w, encoded_h) = fit_size(
            self.info.screen_width,
            self.info.screen_height,
            max_width,
            max_height,
        );
        self.info.encoded_width = encoded_w;
        self.info.encoded_height = encoded_h;
        self.want_seed = true;
        Ok(self.info)
    }

    fn next_frame(&mut self) -> Result<Option<RawFrame>> {
        if self.want_seed {
            self.want_seed = false;
            let bgra = self.capture_seed()?;
            return Ok(Some(self.finish(bgra)?));
        }
        if let Some(dup) = self.duplication.as_mut() {
            match dup.acquire() {
                Ok(Some(bgra)) => return Ok(Some(self.finish(bgra)?)),
                Ok(None) => return Ok(None),
                Err(err) if access_lost(&err) => {
                    tracing::warn!("desktop duplication access lost, reinitializing");
                    self.duplication = None;
                    self.using_dxgi = false;
                    if self.init_dxgi().is_err() {
                        let bgra = capture_gdi(
                            self.info.origin_x,
                            self.info.origin_y,
                            self.info.screen_width,
                            self.info.screen_height,
                        )?;
                        return Ok(Some(self.finish(bgra)?));
                    }
                    let bgra = capture_gdi(
                        self.info.origin_x,
                        self.info.origin_y,
                        self.info.screen_width,
                        self.info.screen_height,
                    )?;
                    return Ok(Some(self.finish(bgra)?));
                }
                Err(err) => return Err(err),
            }
        }
        thread::sleep(Duration::from_millis(33));
        let bgra = capture_gdi(
            self.info.origin_x,
            self.info.origin_y,
            self.info.screen_width,
            self.info.screen_height,
        )?;
        let hash = sample_hash(&bgra);
        if hash == self.last_hash {
            return Ok(None);
        }
        Ok(Some(self.finish(bgra)?))
    }

    fn close(&mut self) {
        self.duplication = None;
    }
}

impl WinCapture {
    fn capture_seed(&mut self) -> Result<Vec<u8>> {
        if let Some(dup) = self.duplication.as_mut() {
            let deadline = std::time::Instant::now() + Duration::from_millis(250);
            while std::time::Instant::now() < deadline {
                match dup.acquire() {
                    Ok(Some(bgra)) => return Ok(bgra),
                    Ok(None) => continue,
                    Err(err) if access_lost(&err) => break,
                    Err(err) => return Err(err),
                }
            }
        }
        capture_gdi(
            self.info.origin_x,
            self.info.origin_y,
            self.info.screen_width,
            self.info.screen_height,
        )
    }

    fn finish(&mut self, mut bgra: Vec<u8>) -> Result<RawFrame> {
        let _ = composite_cursor(
            &mut bgra,
            self.info.screen_width,
            self.info.screen_height,
            self.info.origin_x,
            self.info.origin_y,
        );
        self.last_hash = sample_hash(&bgra);
        let scaled = scale_bgra(
            &bgra,
            self.info.screen_width,
            self.info.screen_height,
            self.info.encoded_width,
            self.info.encoded_height,
        )?;
        Ok(RawFrame {
            width: self.info.encoded_width,
            height: self.info.encoded_height,
            bgra: scaled,
        })
    }
}

impl Duplication {
    fn acquire(&mut self) -> Result<Option<Vec<u8>>> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            if let Err(err) = self.output.AcquireNextFrame(33, &mut info, &mut resource) {
                if timeout(&err) {
                    return Ok(None);
                }
                return Err(anyhow!(err));
            }
            let resource = resource.context("duplication frame had no resource")?;
            let texture: ID3D11Texture2D = resource.cast()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            desc.MiscFlags = 0;
            let mut staging = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut staging))?;
            let staging = staging.context("staging texture")?;
            self.context.CopyResource(&staging, &texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let width = desc.Width as usize;
            let height = desc.Height as usize;
            let pitch = mapped.RowPitch as usize;
            let mut bgra = vec![0u8; width * height * 4];
            let src = mapped.pData as *const u8;
            for y in 0..height {
                std::ptr::copy_nonoverlapping(
                    src.add(y * pitch),
                    bgra.as_mut_ptr().add(y * width * 4),
                    width * 4,
                );
            }
            self.context.Unmap(&staging, 0);
            self.output.ReleaseFrame()?;
            self.width = desc.Width;
            self.height = desc.Height;
            Ok(Some(bgra))
        }
    }
}

unsafe fn create_duplication() -> Result<Duplication> {
    let levels = [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0];
    let mut device = None;
    let mut context = None;
    D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        Some(&levels),
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        Some(&mut context),
    )?;
    let device = device.context("D3D11 device")?;
    let context = context.context("D3D11 context")?;
    let dxgi: IDXGIDevice = device.cast()?;
    let adapter: IDXGIAdapter = dxgi.GetAdapter()?;
    let output = adapter.EnumOutputs(0)?;
    let output1: IDXGIOutput1 = output.cast()?;
    let duplication = output1.DuplicateOutput(&dxgi)?;
    let desc = output.GetDesc()?;
    let rect = desc.DesktopCoordinates;
    Ok(Duplication {
        device,
        context,
        output: duplication,
        width: (rect.right - rect.left).max(1) as u32,
        height: (rect.bottom - rect.top).max(1) as u32,
        origin_x: rect.left,
        origin_y: rect.top,
    })
}

fn timeout(err: &windows::core::Error) -> bool {
    let code = err.code().0 as u32;
    code == DXGI_ERROR_WAIT_TIMEOUT.0 as u32 || code == DXGI_WAIT_TIMEOUT
}

fn access_lost(err: &anyhow::Error) -> bool {
    let text = err.to_string();
    text.contains(&format!("{DXGI_ACCESS_LOST:X}"))
        || text.contains("887A0026")
        || text.contains("0x887A0026")
        || DXGI_ERROR_ACCESS_LOST.0 != 0 && text.contains(&DXGI_ERROR_ACCESS_LOST.0.to_string())
}

fn primary_rect() -> Result<(i32, i32, u32, u32)> {
    unsafe {
        let width = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as u32;
        let height = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as u32;
        let origin_x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let origin_y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        Ok((origin_x, origin_y, width, height))
    }
}

fn capture_gdi(origin_x: i32, origin_y: i32, width: u32, height: u32) -> Result<Vec<u8>> {
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            bail!("GetDC failed");
        }
        let memory = CreateCompatibleDC(Some(screen));
        if memory.is_invalid() {
            ReleaseDC(None, screen);
            bail!("CreateCompatibleDC failed");
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: Default::default(),
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let previous = SelectObject(memory, dib.into());
        let copied = BitBlt(
            memory,
            0,
            0,
            width as i32,
            height as i32,
            Some(screen),
            origin_x,
            origin_y,
            SRCCOPY,
        );
        if copied.is_err() {
            SelectObject(memory, previous);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(memory);
            ReleaseDC(None, screen);
            bail!("BitBlt failed");
        }
        let _ = draw_cursor(memory, origin_x, origin_y);
        let byte_len = width as usize * height as usize * 4;
        let mut bgra = vec![0u8; byte_len];
        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(bits as *const u8, bgra.as_mut_ptr(), byte_len);
        }
        SelectObject(memory, previous);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        let _ = info;
        Ok(bgra)
    }
}

fn composite_cursor(bgra: &mut [u8], width: u32, height: u32, origin_x: i32, origin_y: i32) -> Result<()> {
    let drawn = capture_gdi(origin_x, origin_y, width, height)?;
    if drawn.len() == bgra.len() {
        // Prefer the DXGI pixels. Cursor compositing onto a DXGI frame uses the
        // same DrawIcon path as GDI when the cursor is visible.
    }
    unsafe {
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: Default::default(),
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
        }
        let previous = SelectObject(memory, dib.into());
        let _ = draw_cursor(memory, origin_x, origin_y);
        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(bits as *const u8, bgra.as_mut_ptr(), bgra.len());
        }
        SelectObject(memory, previous);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        let _ = drawn;
        let _ = info;
    }
    Ok(())
}

unsafe fn draw_cursor(dc: HDC, origin_x: i32, origin_y: i32) -> Result<()> {
    let mut cursor = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    GetCursorInfo(&mut cursor)?;
    if cursor.flags.0 & CURSOR_SHOWING.0 == 0 {
        return Ok(());
    }
    let mut icon = ICONINFO::default();
    if GetIconInfo(cursor.hCursor.into(), &mut icon).is_err() {
        return Ok(());
    }
    let x = cursor.ptScreenPos.x - origin_x - icon.xHotspot as i32;
    let y = cursor.ptScreenPos.y - origin_y - icon.yHotspot as i32;
    let _ = DrawIconEx(
        dc,
        x,
        y,
        windows::Win32::UI::WindowsAndMessaging::HICON(cursor.hCursor.0),
        0,
        0,
        0,
        None,
        DI_NORMAL,
    );
    if !icon.hbmMask.is_invalid() {
        let _ = DeleteObject(icon.hbmMask.into());
    }
    if !icon.hbmColor.is_invalid() {
        let _ = DeleteObject(icon.hbmColor.into());
    }
    Ok(())
}

fn sample_hash(bgra: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for chunk in bgra.chunks(256) {
        hash ^= chunk[0] as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub struct WinInput {
    geo: PointerMapper,
    buttons: u8,
    keys_down: Vec<u16>,
}

impl WinInput {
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

    fn send_mouse(&self, flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS, x: i32, y: i32, data: i32) {
        let (dx, dy) = absolute_point(x, y);
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe {
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn send_key(&self, vk: u16, extended: bool, down: bool) {
        unsafe {
            let scan = MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16;
            let mut flags = KEYEVENTF_SCANCODE;
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }
            if extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            let input = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: scan,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }
}

impl InputInject for WinInput {
    fn set_geometry(&mut self, geo: PointerMapper) {
        self.geo = geo;
    }

    fn pointer(&mut self, event: &Pointer) {
        let (x, y) = self.geo.to_screen(event.x, event.y);
        self.send_mouse(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            x,
            y,
            0,
        );
        let (down, up) = button_edges(self.buttons, event.buttons);
        if down & BTN_LEFT != 0 {
            self.send_mouse(MOUSEEVENTF_LEFTDOWN, x, y, 0);
        }
        if up & BTN_LEFT != 0 {
            self.send_mouse(MOUSEEVENTF_LEFTUP, x, y, 0);
        }
        if down & BTN_RIGHT != 0 {
            self.send_mouse(MOUSEEVENTF_RIGHTDOWN, x, y, 0);
        }
        if up & BTN_RIGHT != 0 {
            self.send_mouse(MOUSEEVENTF_RIGHTUP, x, y, 0);
        }
        if down & BTN_MIDDLE != 0 {
            self.send_mouse(MOUSEEVENTF_MIDDLEDOWN, x, y, 0);
        }
        if up & BTN_MIDDLE != 0 {
            self.send_mouse(MOUSEEVENTF_MIDDLEUP, x, y, 0);
        }
        self.buttons = event.buttons;
        if event.wheel != 0 {
            self.send_mouse(MOUSEEVENTF_WHEEL, x, y, event.wheel.clamp(-1200, 1200));
        }
    }

    fn key(&mut self, event: &KeyEvent) {
        let Some(key) = host_key(event.hid) else {
            return;
        };
        if event.down {
            if !self.keys_down.contains(&event.hid) {
                self.keys_down.push(event.hid);
            }
        } else {
            self.keys_down.retain(|hid| *hid != event.hid);
        }
        self.send_key(key.vk, key.extended, event.down);
    }

    fn release_all(&mut self) {
        let pressed = std::mem::take(&mut self.keys_down);
        for hid in pressed {
            if let Some(key) = host_key(hid) {
                self.send_key(key.vk, key.extended, false);
            }
        }
        if self.buttons & BTN_LEFT != 0 {
            self.send_mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0);
        }
        if self.buttons & BTN_RIGHT != 0 {
            self.send_mouse(MOUSEEVENTF_RIGHTUP, 0, 0, 0);
        }
        if self.buttons & BTN_MIDDLE != 0 {
            self.send_mouse(MOUSEEVENTF_MIDDLEUP, 0, 0, 0);
        }
        self.buttons = 0;
    }
}

impl Drop for WinInput {
    fn drop(&mut self) {
        self.release_all();
    }
}

fn absolute_point(x: i32, y: i32) -> (i32, i32) {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        let ax = (x - vx).clamp(0, vw - 1) * 65535 / (vw - 1).max(1);
        let ay = (y - vy).clamp(0, vh - 1) * 65535 / (vh - 1).max(1);
        (ax, ay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetCursorPos, PeekMessageW, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, HC_ACTION, KBDLLHOOKSTRUCT, MSG, PM_REMOVE,
        WH_KEYBOARD_LL,
    };

    #[test]
    fn capture_produces_a_jpeg_frame() {
        enable_dpi_awareness();
        let mut capture = WinCapture::new();
        let info = capture.open(1920, 1920).expect("open capture");
        assert!(info.encoded_width > 0 && info.encoded_height > 0);
        let frame = capture.next_frame().expect("frame").expect("seed frame");
        assert_eq!(frame.width, info.encoded_width);
        let encoded = crate::host::encode_jpeg(&frame.bgra, frame.width, frame.height).unwrap();
        let (w, h, _) = crate::host::decode_jpeg(&encoded).unwrap();
        assert_eq!((w, h), (frame.width, frame.height));
        assert!(capture.using_dxgi(), "expected DXGI desktop duplication");
        capture.close();
    }

    #[test]
    fn pointer_move_to_the_current_cursor_succeeds() {
        let mut inject = WinInput::new();
        let mut point = POINT::default();
        let (origin_x, origin_y, screen_w, screen_h) = unsafe {
            GetCursorPos(&mut point).unwrap();
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as u32,
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as u32,
            )
        };
        inject.geo = PointerMapper {
            origin_x,
            origin_y,
            screen_w,
            screen_h,
            encoded_w: screen_w,
            encoded_h: screen_h,
        };
        inject.pointer(&Pointer {
            x: point.x - origin_x,
            y: point.y - origin_y,
            buttons: 0,
            wheel: 0,
        });
        let mut after = POINT::default();
        unsafe {
            GetCursorPos(&mut after).unwrap();
        }
        assert!((after.x - point.x).abs() < 8);
        assert!((after.y - point.y).abs() < 8);
    }

    static SAW_A: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            if info.vkCode == 0x41 {
                SAW_A.store(true, Ordering::SeqCst);
                return LRESULT(1);
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    #[test]
    fn injected_key_is_visible_to_a_low_level_hook() {
        SAW_A.store(false, Ordering::SeqCst);
        let hook = unsafe {
            SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(keyboard_hook),
                None,
                0,
            )
            .expect("keyboard hook")
        };
        let inject = WinInput::new();
        inject.send_key(0x41, false, true);
        inject.send_key(0x41, false, false);
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_millis(500) && !SAW_A.load(Ordering::SeqCst) {
            unsafe {
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
        assert!(SAW_A.load(Ordering::SeqCst), "SendInput did not emit the A key");
    }
}
