// SPDX-License-Identifier: GPL-3.0-or-later

//! Whether an image from outside may be shown. A file of its own: `fuzz/` builds it
//! without the engine.

use molt_core::ext_store::LOGO_MAX;

/// An image that may be shown: PNG, JPEG or WebP, within bounds, and it opens.
pub(super) fn is_logo(bytes: &[u8]) -> bool {
    use image::ImageFormat::{Jpeg, Png, WebP};
    const EDGE_MAX: u32 = 2_048;
    if bytes.is_empty() || u64::try_from(bytes.len()).map_or(true, |n| n > LOGO_MAX) {
        return false;
    }
    let Ok(format) = image::guess_format(bytes) else { return false };
    if !matches!(format, Png | Jpeg | WebP) {
        return false;
    }
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height) = (Some(EDGE_MAX), Some(EDGE_MAX));
    limits.max_alloc = Some(64 << 20);
    reader.limits(limits);
    reader.decode().is_ok_and(|i| i.width() > 0 && i.height() > 0)
}
