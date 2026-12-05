// SPDX-License-Identifier: GPL-3.0-or-later
//! Organization › Status: the UTC clock.

use super::*;

/// §2.3: Organization › Status shows the one clock everybody reads.
#[test]
fn the_status_clock_is_utc() {
    let t = chrono::NaiveDate::from_ymd_opt(2026, 10, 9).expect("a date").and_hms_opt(14, 32, 59).expect("a time");
    assert_eq!(crate::actions::org::utc_clock(t), "2026-10-09 14:32 UTC");
}

/// §2.3: Organization › Status carries the UTC clock.
#[test]
fn the_status_shows_the_utc_clock() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    crate::actions::org::start_clock(&ui);
    let now = ui.get_org_utc_now().to_string();
    assert!(now.ends_with(" UTC") && now.len() == "2026-10-09 14:32 UTC".len(), "{now}");
}
