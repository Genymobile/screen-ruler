//! Edge analysis, off the UI thread.
//!
//! At full resolution Canny takes tens of milliseconds per monitor in a
//! release build and far longer in a debug one, so it never runs on the
//! event loop: the overlays stay responsive, and results are applied when
//! they land. Each run is tagged with a generation so that a slow run
//! finishing after a newer one was requested is simply dropped.
//!
//! The analysis itself is `ruler_core::analysis`; this is only the threading
//! and the conversion of its results into something Slint can draw.

use std::sync::Arc;
use std::time::Duration;

use image::RgbaImage;
use ruler_core::analysis::{self, Analysis};
use ruler_core::edges::{self, EdgeMap};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// How long to wait for more sensitivity changes before re-analysing, so a
/// wheel burst or slider drag runs Canny once rather than per step.
pub const DEBOUNCE: Duration = Duration::from_millis(30);

/// Analyses every image on a background thread and hands the results (in
/// input order) to `deliver`.
pub fn spawn(
    images: Vec<Arc<RgbaImage>>,
    thresholds: (u16, u16),
    deliver: impl FnOnce(Vec<Analysis>) + Send + 'static,
) {
    std::thread::spawn(move || deliver(analysis::analyse_all(&images, thresholds)));
}

/// The edge map as an image to lay over `screenshot`, the capture it was
/// detected on: transparent where there is no edge, so the screenshot is not
/// darkened, and on each edge pixel the ink that shows against the pixel
/// under it, black over a light one and white over a dark one. One ink for
/// the whole map would vanish wherever the screen matches it: white over light
/// panels and pale text, black over dark ones.
pub fn edge_image(edges: &EdgeMap, screenshot: &RgbaImage) -> Image {
    Image::from_rgba8(edge_pixels(edges, screenshot))
}

/// Luma at or above which an edge pixel is inked black rather than white.
const LIGHT: u8 = 128;

/// The pixels of [`edge_image`], row by row.
fn edge_pixels(edges: &EdgeMap, screenshot: &RgbaImage) -> SharedPixelBuffer<Rgba8Pixel> {
    debug_assert_eq!(
        (edges.width(), edges.height()),
        (screenshot.width(), screenshot.height()),
        "the edge map was detected on this screenshot"
    );
    let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(edges.width(), edges.height());
    let under = screenshot.pixels().map(|pixel| pixel.0);
    for ((dst, &edge), under) in pixels
        .make_mut_slice()
        .iter_mut()
        .zip(edges.as_slice())
        .zip(under)
    {
        *dst = if !edge {
            Rgba8Pixel::new(0, 0, 0, 0)
        } else if edges::luma(under) >= LIGHT {
            Rgba8Pixel::new(0, 0, 0, 255)
        } else {
            Rgba8Pixel::new(255, 255, 255, 255)
        };
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    /// A map with an edge at every pixel of the top row, over a screenshot
    /// whose top row goes white, black, mid grey, saturated red, then the
    /// grey just below mid.
    fn edges_over_a_row_of_colours() -> (EdgeMap, RgbaImage) {
        let colours = [
            [255, 255, 255, 255],
            [0, 0, 0, 255],
            [128, 128, 128, 255],
            [255, 0, 0, 255],
            [127, 127, 127, 255],
        ];
        let screenshot = RgbaImage::from_fn(5, 2, |x, y| {
            Rgba(if y == 0 {
                colours[x as usize]
            } else {
                [40, 40, 40, 255]
            })
        });
        let edges = EdgeMap::new(
            5,
            2,
            vec![
                true, true, true, true, true, false, false, false, false, false,
            ],
        )
        .expect("5 x 2");
        (edges, screenshot)
    }

    fn pixel(pixels: &SharedPixelBuffer<Rgba8Pixel>, x: usize, y: usize) -> [u8; 4] {
        let p = pixels.as_slice()[y * pixels.width() as usize + x];
        [p.r, p.g, p.b, p.a]
    }

    #[test]
    fn an_edge_is_inked_black_over_a_light_pixel_and_white_over_a_dark_one() {
        let (edges, screenshot) = edges_over_a_row_of_colours();
        let pixels = edge_pixels(&edges, &screenshot);
        assert_eq!(pixel(&pixels, 0, 0), [0, 0, 0, 255], "over white");
        assert_eq!(pixel(&pixels, 1, 0), [255, 255, 255, 255], "over black");
        // Mid grey counts as light: black ink reads better on it than white.
        assert_eq!(pixel(&pixels, 2, 0), [0, 0, 0, 255], "over mid grey");
        // Luma decides, not any one channel: pure red is dark (luma 76).
        assert_eq!(pixel(&pixels, 3, 0), [255, 255, 255, 255], "over red");
        // Just below the threshold: luma 127 is dark.
        assert_eq!(pixel(&pixels, 4, 0), [255, 255, 255, 255], "over grey 127");
    }

    #[test]
    fn a_pixel_without_an_edge_stays_transparent() {
        let (edges, screenshot) = edges_over_a_row_of_colours();
        let pixels = edge_pixels(&edges, &screenshot);
        for x in 0..5 {
            assert_eq!(pixel(&pixels, x, 1), [0, 0, 0, 0], "x = {x}");
        }
    }
}
