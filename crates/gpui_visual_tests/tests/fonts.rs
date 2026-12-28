//! The bundled fonts, which are the only ones the scenes' text system has, cover the text scenes
//! draw.

use anyhow::Result;
use gpui::{Font, FontRun, font, px};
use gpui_visual_tests::{BIDI_PARAGRAPHS, SCRIPT_SAMPLES, fallback_fonts, text_system};

/// The characters of `text` that are laid out in the font scenes draw text in by default, each
/// with whether a font has a glyph for it.
fn laid_out(text: &str) -> Result<Vec<(char, bool)>> {
    let text_system = text_system()?;
    let font_id = text_system.font_id(&Font {
        fallbacks: Some(fallback_fonts(&[])),
        ..font("IBM Plex Sans")
    })?;
    let layout = text_system.layout_line(
        text,
        px(16.),
        &[FontRun {
            len: text.len(),
            font_id,
        }],
    );
    Ok(layout
        .runs
        .iter()
        .flat_map(|run| &run.glyphs)
        .filter_map(|glyph| Some((text[glyph.index..].chars().next()?, glyph.id.0 != 0)))
        .collect())
}

#[test]
fn bundled_fonts_cover_every_script_sample() -> Result<()> {
    for (name, sample) in SCRIPT_SAMPLES.iter().chain(&BIDI_PARAGRAPHS) {
        let laid_out = laid_out(sample)?;
        assert!(!laid_out.is_empty(), "{name} has no glyphs");
        for (character, covered) in laid_out {
            assert!(covered, "{name}: no bundled font covers {character:?}");
        }
    }
    // The check above would see a character that no bundled font covers.
    assert_eq!(laid_out("\u{4e16}")?, [('\u{4e16}', false)]);
    Ok(())
}

/// The number is a left-to-right run at the start of a right-to-left line.
#[test]
#[ignore = "cosmic-text 0.19 lays out no glyph for a number that starts a right-to-left line"]
fn a_right_to_left_line_keeps_the_number_it_starts_with() -> Result<()> {
    let digits = laid_out("42 \u{5e9}\u{5dc}\u{5d5}\u{5dd}")?
        .into_iter()
        .filter(|(character, _)| character.is_ascii_digit())
        .count();
    assert_eq!(digits, 2);
    Ok(())
}
