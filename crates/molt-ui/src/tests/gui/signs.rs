// SPDX-License-Identifier: GPL-3.0-or-later
//! Slint's software renderer draws no colour font: a sign that stands alone
//! is an image (`ui/icons.slint`).

use super::lab::*;
use slint::ComponentHandle;

const ICONS: &str = include_str!("../../../../molt-ui-window/ui/icons.slint");

fn pictograph(s: &str) -> bool {
    s.chars().next().is_some_and(|c| matches!(u32::from(c), 0x2139 | 0x21a9 | 0x23e9..=0x23ff | 0x2600..=0x27bf | 0x2934 | 0x2935 | 0x2b00..=0x2bff | 0x1f000..=0x1faff))
}

/// Only text a person writes keeps the font; every sign has its image.
#[test]
fn a_sign_that_stands_alone_is_an_image() {
    let ui = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../molt-ui-window/ui");
    let mut signs = std::collections::BTreeSet::new();
    let mut font = Vec::new();
    for file in std::fs::read_dir(ui).expect("the window's files") {
        let path = file.expect("a file").path();
        if path.extension().is_none_or(|e| e != "slint") || path.ends_with("icons.slint") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("text");
        let mut element = "";
        for line in text.lines() {
            let line = line.trim();
            if line.ends_with('{') {
                element = line;
            }
            if line == "font-family: \"Twemoji Mozilla\";" && !element.contains("KeyInput {") && !element.contains("Editor {") {
                font.push(format!("{}: {element}", path.display()));
            }
            if ["glyph:", "emoji:", "for emoji in"].iter().any(|k| line.contains(k)) {
                let quoted = line.split('"').skip(1).step_by(2).filter(|g| pictograph(g));
                signs.extend(quoted.map(str::to_string));
            }
        }
    }
    assert!(font.is_empty(), "drawn with the font: {font:#?}");
    signs.extend(["▶️", "✅", "⚠️", "✖️", "⏰", "⏳", "📕", "📊", "🗜️", "🎵", "🎬"].map(str::to_string));
    let blank: Vec<_> = signs.iter().filter(|g| !ICONS.contains(&format!("glyph == \"{g}\""))).collect();
    assert!(blank.is_empty(), "no image: {blank:?}");
    assert!(signs.len() > 40, "{}", signs.len());
    software();
    // Draw the icon beside its code point's asset, independent of the mapping in Slint.
    let mut source = String::from(r#"import { EmojiIcon } from "icons.slint";
        export component Lab inherits Window { background: white;"#);
    for (i, glyph) in signs.iter().enumerate() {
        let code = u32::from(glyph.chars().next().expect("a sign"));
        let y = i * 24;
        source.push_str(&format!(r#"
            EmojiIcon {{ x: 0px; y: {y}px; size: 24px; height: 24px; glyph: "{glyph}"; }}
            Image {{ x: 24px; y: {y}px; width: 24px; height: 24px; source: @image-url("assets/twemoji/{code:x}.svg"); }}"#));
    }
    source.push('}');
    let (inst, _shown) = lab(&source, 48, u32::try_from(signs.len()).expect("sign count") * 24);
    let shot = inst.window().take_snapshot().expect("snapshot");
    for (glyph, pair) in signs.iter().zip(shot.as_slice().chunks_exact(48 * 24)) {
        assert!(pair.iter().any(|p| [p.r, p.g, p.b] != [255; 3]), "blank {glyph}");
        assert!(pair.chunks_exact(48).all(|row| row[..24] == row[24..]), "wrong image for {glyph}");
    }
}

#[test]
fn the_software_renderer_draws_the_signs_of_buttons_and_reactions() {
    std::thread::spawn(drawn).join().expect("every sign is drawn");
}

pub(super) fn software() {
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions { mock_time: true, renderer_name: Some("software".into()), ..Default::default() },
    )))
    .expect("platform");
}

fn drawn() {
    software();
    let (inst, _shown) = lab(
        r#"import { AppButton } from "components.slint";
        import { ReactionPill, EmojiGrid } from "parts.slint";
        export component Lab inherits Window {
            background: white;
            AppButton { x: 0px; y: 0px; width: 60px; height: 40px; emoji: "🗑️"; }
            ReactionPill { x: 0px; y: 50px; r: { emoji: "👍", count: 1, mine: false }; }
            EmojiGrid { x: 0px; y: 100px; }
        }"#,
        400,
        160,
    );
    let shot = inst.window().take_snapshot().expect("snapshot");
    let wide = shot.width() as usize;
    // the themes' own inks are greys and one accent; a sign has many colours
    let hues = |x: std::ops::Range<usize>, y: std::ops::Range<usize>| {
        let px = y.flat_map(|y| x.clone().map(move |x| y * wide + x)).map(|i| shot.as_slice()[i]);
        px.map(|p| [p.r, p.g, p.b]).collect::<std::collections::BTreeSet<_>>().len()
    };
    assert!(hues(20..40, 10..30) >= 5, "the button");
    assert!(hues(5..23, 50..70) >= 5, "the reaction");
    for n in 0..8 {
        let x = 8 + n * 38;
        assert!(hues(x + 6..x + 28, 110..136) >= 5, "sign {n} of the grid");
    }
}

#[test]
fn the_software_renderer_draws_inline_emoji_without_changing_text() {
    software();
    let (inst, _shown) = lab(
        r#"import "assets/fonts/Twemoji.Mozilla.ttf";
        export component Lab inherits Window {
            background: white;
            in-out property <string> message: "😀👍";
            TextInput {
                text <=> root.message; read-only: true; color: black; font-size: 32px;
                font-family: "Twemoji Mozilla";
            }
        }"#,
        125,
        48,
    );
    let shot = inst.window().take_snapshot().expect("software renderer");
    for x in [0, 32] {
        let ink = shot
            .as_slice()
            .chunks_exact(125)
            .flat_map(|row| &row[x..x + 32])
            .filter(|p| p.r < 200)
            .count();
        assert!(ink > 80, "no emoji ink at {x}: {ink}");
    }
    assert_eq!(
        inst.get_property("message").expect("text"),
        slint_interpreter::Value::String("😀👍".into())
    );
}
