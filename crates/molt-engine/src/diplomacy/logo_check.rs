// SPDX-License-Identifier: GPL-3.0-or-later

//! Whether an image from outside may be shown. A file of its own: `fuzz/` builds it
//! without the engine.

use molt_core::ext_store::LOGO_MAX;

/// An image from outside, decoded within bounds: PNG, JPEG or WebP of at most
/// `edge` pixels a side; nothing else, an SVG least of all.
pub fn outside_image(bytes: &[u8], edge: u32) -> Option<image::DynamicImage> {
    use image::ImageFormat::{Jpeg, Png, WebP};
    let format = image::guess_format(bytes).ok().filter(|f| matches!(f, Png | Jpeg | WebP))?;
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height) = (Some(edge), Some(edge));
    limits.max_alloc = Some(64 << 20);
    reader.limits(limits);
    reader.decode().ok().filter(|i| i.width() > 0 && i.height() > 0)
}

/// An image that may be shown as a logo.
pub(super) fn is_logo(bytes: &[u8]) -> bool {
    const EDGE_MAX: u32 = 2_048;
    u64::try_from(bytes.len()).is_ok_and(|n| n <= LOGO_MAX) && outside_image(bytes, EDGE_MAX).is_some()
}
