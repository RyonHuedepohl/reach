//! Viewer-selected stream settings. The host still caps the long side at
//! [`crate::proto::MAX_LONG_SIDE`] and never exceeds the desktop's pixel size.

use crate::proto::{StreamSettings, CHROMA_420, CHROMA_444, MAX_LONG_SIDE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamQuality {
    Smooth,
    Balanced,
    Sharp,
    Retina,
}

impl StreamQuality {
    pub const ALL: [Self; 4] = [Self::Smooth, Self::Balanced, Self::Sharp, Self::Retina];

    pub fn label(self) -> &'static str {
        match self {
            Self::Smooth => "Smooth",
            Self::Balanced => "Balanced",
            Self::Sharp => "Sharp",
            Self::Retina => "Retina",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::Smooth => "1280px, 30 fps, smaller frames",
            Self::Balanced => "1080p, 30 fps",
            Self::Sharp => "1080p, full color, sharper text",
            Self::Retina => "This screen's pixels, full color",
        }
    }

    /// `surface_px` is the viewer area in physical pixels. Retina asks the host
    /// for that many pixels so a 2x display is not sent a 1x image to stretch.
    pub fn settings(self, surface_px_w: u32, surface_px_h: u32) -> StreamSettings {
        match self {
            Self::Smooth => StreamSettings {
                max_width: 1280,
                max_height: 720,
                max_fps: 30,
                jpeg_quality: 60,
                chroma: CHROMA_420,
            },
            Self::Balanced => StreamSettings {
                max_width: 1920,
                max_height: 1080,
                max_fps: 30,
                jpeg_quality: 78,
                chroma: CHROMA_420,
            },
            Self::Sharp => StreamSettings {
                max_width: 1920,
                max_height: 1080,
                max_fps: 24,
                jpeg_quality: 90,
                chroma: CHROMA_444,
            },
            Self::Retina => StreamSettings {
                max_width: surface_px_w.clamp(16, MAX_LONG_SIDE),
                max_height: surface_px_h.clamp(16, MAX_LONG_SIDE),
                max_fps: 30,
                jpeg_quality: 88,
                chroma: CHROMA_444,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_keep_their_tradeoffs() {
        let smooth = StreamQuality::Smooth.settings(4000, 2000);
        assert_eq!((smooth.max_width, smooth.max_height, smooth.max_fps), (1280, 720, 30));
        assert_eq!(smooth.chroma, CHROMA_420);
        let sharp = StreamQuality::Sharp.settings(800, 600);
        assert_eq!(sharp.chroma, CHROMA_444);
        assert!(sharp.jpeg_quality > smooth.jpeg_quality);
    }

    #[test]
    fn retina_uses_the_viewer_surface_and_the_long_side_cap() {
        let native = StreamQuality::Retina.settings(1960, 1400);
        assert_eq!((native.max_width, native.max_height), (1960, 1400));
        assert_eq!(native.chroma, CHROMA_444);
        let huge = StreamQuality::Retina.settings(6000, 4000);
        assert_eq!((huge.max_width, huge.max_height), (MAX_LONG_SIDE, MAX_LONG_SIDE));
    }
}
