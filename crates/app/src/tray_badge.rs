//! What the tray icon says about capture.
//!
//! - Idle: the glyph as it is.
//! - Clipping (the replay buffer is on): the clapperboard green. Recording:
//!   red. Streaming: purple (the app's own colours: `theme.rs`). The horse
//!   stays white. Windows and Linux show these as ready-made images, one per
//!   state and size trays use (`assets/tray/`, made by `scripts/icons.sh`).
//! - macOS: idle, a template image, which macOS tints to suit the menu bar,
//!   as its own icons. Capturing, the clapperboard in the state's colour and
//!   the horse in the bar's own colour (black on a light bar, white on a dark
//!   one), redrawn by macOS when the bar changes (`tray.rs`).

#[cfg(any(target_os = "macos", test))]
use image::{Rgba, RgbaImage};

/// What the icon shows. What's on, the most important first: streaming wins
/// over recording, recording over clipping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Idle,
    Clipping,
    Recording,
    Streaming,
}

impl Status {
    pub fn of(clipping: bool, recording: bool, streaming: bool) -> Self {
        if streaming {
            Self::Streaming
        } else if recording {
            Self::Recording
        } else if clipping {
            Self::Clipping
        } else {
            Self::Idle
        }
    }

    /// The tray's tooltip.
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Idle => "HasteClip: not capturing",
            Self::Clipping => "HasteClip: clipping (replay buffer on)",
            Self::Recording => "HasteClip: recording",
            Self::Streaming => "HasteClip: streaming",
        }
    }
}

/// The glyph's PNGs for `status`, at the sizes trays show (16, 20, 24, 28,
/// 32, 40, 48 and 64 px).
#[cfg(any(windows, target_os = "linux"))]
pub fn glyph_pngs(status: Status) -> [&'static [u8]; 8] {
    macro_rules! sizes {
        ($name:literal) => {
            [
                include_bytes!(concat!("../assets/tray/", $name, "-16.png")).as_slice(),
                include_bytes!(concat!("../assets/tray/", $name, "-20.png")),
                include_bytes!(concat!("../assets/tray/", $name, "-24.png")),
                include_bytes!(concat!("../assets/tray/", $name, "-28.png")),
                include_bytes!(concat!("../assets/tray/", $name, "-32.png")),
                include_bytes!(concat!("../assets/tray/", $name, "-40.png")),
                include_bytes!(concat!("../assets/tray/", $name, "-48.png")),
                include_bytes!(concat!("../assets/tray/", $name, "-64.png")),
            ]
        };
    }
    match status {
        Status::Idle => sizes!("glyph"),
        Status::Clipping => sizes!("clipping"),
        Status::Recording => sizes!("recording"),
        Status::Streaming => sizes!("streaming"),
    }
}

/// macOS, while capturing: the glyph with its clapperboard in `status`'s
/// colour and the horse in the bar's own (black on a light bar, white on a
/// dark one), as on Windows. `glyph` and `horse` are masks (their alpha
/// counts): the whole glyph and the horse alone. `dark_bar` picks the app's
/// dark-look colours, else its light-look ones, which keep their contrast on
/// a light bar (`theme.rs`).
#[cfg(any(target_os = "macos", test))]
pub fn mac_coloured(glyph: &RgbaImage, horse: &RgbaImage, status: Status, dark_bar: bool) -> RgbaImage {
    let pal = if dark_bar { &crate::theme::DARK } else { &crate::theme::LIGHT };
    let board = match status {
        Status::Idle => return glyph.clone(),
        Status::Clipping => pal.live,
        Status::Recording => pal.rec,
        Status::Streaming => pal.stream,
    };
    let board = [board.r(), board.g(), board.b()].map(f32::from);
    let fg = if dark_bar { [255.0; 3] } else { [0.0; 3] };
    let mut img = RgbaImage::new(glyph.width(), glyph.height());
    for (x, y, p) in img.enumerate_pixels_mut() {
        let a = glyph.get_pixel(x, y)[3];
        if a == 0 {
            continue;
        }
        // How much of what's here is horse (the gaps keep the two apart, so
        // this is 0 or 1 but at their soft edges).
        let h = (f32::from(horse.get_pixel(x, y)[3]) / f32::from(a)).min(1.0);
        let c = |i: usize| (board[i] * (1.0 - h) + fg[i] * h).round() as u8;
        *p = Rgba([c(0), c(1), c(2), a]);
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_picks_the_most_important() {
        assert_eq!(Status::of(false, false, false), Status::Idle);
        assert_eq!(Status::of(true, false, false), Status::Clipping);
        assert_eq!(Status::of(true, true, false), Status::Recording);
        assert_eq!(Status::of(true, true, true), Status::Streaming);
        assert_eq!(Status::of(true, false, true), Status::Streaming);
    }

    /// Every state has its images at every size, the size they say, with the
    /// clapperboard in the state's colour and the horse still white.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn state_images_are_there() {
        let want = [(Status::Clipping, [0x3D, 0xD6, 0x8C]), (Status::Recording, [0xFF, 0x50, 0x50]), (Status::Streaming, [0xA9, 0x70, 0xFF])];
        for (status, rgb) in want {
            for (png, size) in glyph_pngs(status).iter().zip([16, 20, 24, 28, 32, 40, 48, 64]) {
                let img = image::load_from_memory(png).unwrap().to_rgba8();
                assert_eq!(img.dimensions(), (size, size), "{status:?}");
                let near = |p: &Rgba<u8>| p[3] == 255 && (0..3).all(|i| p[i].abs_diff(rgb[i]) <= 3);
                assert!(img.pixels().filter(|p| near(p)).count() > (size * size / 12) as usize, "{status:?} at {size}: too little {rgb:?}");
                assert!(img.pixels().any(|p| p[3] == 255 && p.0[..3] == [255, 255, 255]), "{status:?} at {size}: no white horse");
            }
        }
    }

    /// macOS: the clapperboard in the state's colour, the horse in the bar's.
    #[test]
    fn mac_states_are_coloured() {
        let load = |png: &[u8]| image::load_from_memory(png).unwrap().to_rgba8();
        let glyph = load(include_bytes!("../assets/tray-mac.png"));
        let horse = load(include_bytes!("../assets/tray-mac-horse.png"));
        assert_eq!(glyph.dimensions(), horse.dimensions());
        for dark in [false, true] {
            let pal = if dark { &crate::theme::DARK } else { &crate::theme::LIGHT };
            let fg = if dark { [255; 3] } else { [0; 3] };
            for (status, c) in [(Status::Clipping, pal.live), (Status::Recording, pal.rec), (Status::Streaming, pal.stream)] {
                let img = mac_coloured(&glyph, &horse, status, dark);
                let solid = |rgb: [u8; 3]| img.pixels().filter(|p| p[3] == 255 && p.0[..3] == rgb).count();
                assert!(solid([c.r(), c.g(), c.b()]) > 100, "{status:?} dark {dark}: too little board colour");
                assert!(solid(fg) > 60, "{status:?} dark {dark}: too little horse");
                assert!(img.pixels().zip(glyph.pixels()).all(|(a, b)| a[3] == b[3]), "{status:?}: shape changed");
            }
        }
    }
}
