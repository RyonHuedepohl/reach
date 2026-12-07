//! Pixel mapping shared by the viewer and the host input injectors.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// Fit `img_w` x `img_h` inside `bounds`, preserving aspect ratio.
pub fn letterbox(bounds: Rect, img_w: f32, img_h: f32) -> Rect {
    if img_w <= 0.0 || img_h <= 0.0 || bounds.w <= 0.0 || bounds.h <= 0.0 {
        return bounds;
    }
    let scale = (bounds.w / img_w).min(bounds.h / img_h);
    let w = img_w * scale;
    let h = img_h * scale;
    Rect {
        x: bounds.x + (bounds.w - w) * 0.5,
        y: bounds.y + (bounds.h - h) * 0.5,
        w,
        h,
    }
}

/// Map a point in the letterboxed image to remote pixels.
pub fn map_pointer(
    local_x: f32,
    local_y: f32,
    dest: Rect,
    remote_w: u32,
    remote_h: u32,
) -> Option<(i32, i32)> {
    if remote_w == 0 || remote_h == 0 || dest.w <= 0.0 || dest.h <= 0.0 {
        return None;
    }
    if !dest.contains(local_x, local_y) {
        return None;
    }
    let nx = (local_x - dest.x) / dest.w;
    let ny = (local_y - dest.y) / dest.h;
    let x = (nx * remote_w as f32).floor() as i32;
    let y = (ny * remote_h as f32).floor() as i32;
    Some((
        x.clamp(0, remote_w as i32 - 1),
        y.clamp(0, remote_h as i32 - 1),
    ))
}

/// Maps encoded remote pixels back onto the host desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointerMapper {
    pub origin_x: i32,
    pub origin_y: i32,
    pub screen_w: u32,
    pub screen_h: u32,
    pub encoded_w: u32,
    pub encoded_h: u32,
}

impl PointerMapper {
    pub fn to_screen(&self, x: i32, y: i32) -> (i32, i32) {
        let ew = self.encoded_w.max(1) as i64;
        let eh = self.encoded_h.max(1) as i64;
        let sw = self.screen_w.max(1) as i64;
        let sh = self.screen_h.max(1) as i64;
        let x = (x as i64).clamp(0, ew - 1);
        let y = (y as i64).clamp(0, eh - 1);
        let sx = self.origin_x as i64 + x * sw / ew;
        let sy = self.origin_y as i64 + y * sh / eh;
        (sx as i32, sy as i32)
    }
}

/// Returns `(newly_down, newly_up)` bitmasks.
pub fn button_edges(previous: u8, now: u8) -> (u8, u8) {
    (now & !previous, previous & !now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_preserves_aspect() {
        let bounds = Rect { x: 0.0, y: 0.0, w: 200.0, h: 100.0 };
        let fitted = letterbox(bounds, 400.0, 100.0);
        assert!((fitted.w - 200.0).abs() < 0.1);
        assert!((fitted.h - 50.0).abs() < 0.1);
        assert!((fitted.y - 25.0).abs() < 0.1);
    }

    #[test]
    fn pointer_maps_center_to_center() {
        let dest = Rect { x: 10.0, y: 20.0, w: 100.0, h: 50.0 };
        let (x, y) = map_pointer(60.0, 45.0, dest, 200, 100).unwrap();
        assert_eq!((x, y), (100, 50));
    }

    #[test]
    fn pointer_outside_image_is_ignored() {
        let dest = Rect { x: 10.0, y: 10.0, w: 20.0, h: 20.0 };
        assert!(map_pointer(0.0, 0.0, dest, 100, 100).is_none());
    }

    #[test]
    fn encoded_pixels_scale_back_to_the_desktop() {
        let mapper = PointerMapper {
            origin_x: 100,
            origin_y: 50,
            screen_w: 2000,
            screen_h: 1000,
            encoded_w: 1000,
            encoded_h: 500,
        };
        assert_eq!(mapper.to_screen(500, 250), (1100, 550));
    }

    #[test]
    fn button_edges_track_press_and_release() {
        assert_eq!(button_edges(0, 0b001), (0b001, 0));
        assert_eq!(button_edges(0b001, 0), (0, 0b001));
        assert_eq!(button_edges(0b001, 0b001), (0, 0));
    }
}
