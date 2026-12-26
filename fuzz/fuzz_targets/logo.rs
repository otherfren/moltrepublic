// SPDX-License-Identifier: GPL-3.0-or-later
#![no_main]
//! A partner's image, as a logo and as a preview: the decoder must not panic,
//! whatever comes.
use libfuzzer_sys::fuzz_target;

#[path = "../../crates/molt-engine/src/diplomacy/logo_check.rs"]
mod logo_check;

fuzz_target!(|data: &[u8]| {
    logo_check::is_logo(data);
    logo_check::outside_image(data, 8_192);
});
