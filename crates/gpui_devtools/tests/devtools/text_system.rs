//! Fractional text measurements are exact, and show layouts that only work on whole pixels.

use std::sync::Arc;

use crate::common::{Fixture, host, open};
use anyhow::Result;
use gpui::{ParentElement as _, Styled as _, div, px};
use gpui_devtools::{
    FractionalTextSystem, HeadlessBackend, LintScope,
    lint::{LintConfig, Rule},
};

const TEXT: &str = "ten chars.";

/// The width of each painted row of `TEXT` in a box of `width` pixels.
fn rows(text_system: FractionalTextSystem, width: f32, scale: f32) -> Result<Vec<f32>> {
    let mut host = host(Arc::new(text_system), HeadlessBackend::Noop);
    let fixture = Fixture::new(move || div().w(px(width)).text_size(px(16.)).child(TEXT));
    let window = open(&mut host, fixture, scale)?;
    host.update_window(window, |window, _| {
        window
            .rendered_texts()
            .iter()
            .flat_map(|text| text.rows.iter().map(|row| row.size.width.as_f32()))
            .collect()
    })
}

#[test]
fn text_wraps_where_its_fractional_width_says() -> Result<()> {
    let text_system = FractionalTextSystem::new(7.375, 16.25);
    assert_eq!(text_system.width(TEXT, px(16.)), px(73.75));
    assert_eq!(text_system.width(TEXT, px(32.)), px(147.5));
    for scale in [1., 2.] {
        // One row in a box with room for the text, and two in one that was rounded down.
        assert_eq!(rows(text_system, 74., scale)?, [73.75]);
        assert_eq!(rows(text_system, 73., scale)?.len(), 2);
        // Whole advances hide that mistake.
        assert_eq!(rows(FractionalTextSystem::new(7., 16.), 73., scale)?, [70.]);
    }
    // At 1.25 device pixels, the box snaps to 73.6 pixels, and its room is gone.
    assert_eq!(rows(text_system, 74., 1.25)?.len(), 2);
    Ok(())
}

#[test]
fn a_box_sized_with_rounded_text_is_found() -> Result<()> {
    let clipped = |text_system: FractionalTextSystem, width: f32| {
        let mut host = host(Arc::new(text_system), HeadlessBackend::Noop);
        let fixture = Fixture::new(move || {
            div().text_size(px(16.)).child(
                div()
                    .w(px(width))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(TEXT),
            )
        });
        let window = open(&mut host, fixture, 1.)?;
        let config = LintConfig {
            clip_tolerance: 0.5,
            ..LintConfig::default()
        };
        let report = host.lint(window, &config, LintScope::Frame)?;
        anyhow::Ok(report.of(Rule::ClipViolation).count())
    };
    let text_system = FractionalTextSystem::new(7.375, 16.25);
    assert_eq!(clipped(text_system, 73.)?, 1);
    assert_eq!(clipped(text_system, 74.)?, 0);
    assert_eq!(clipped(FractionalTextSystem::new(7., 16.), 73.)?, 0);
    Ok(())
}

#[test]
fn measurements_repeat_exactly() -> Result<()> {
    let text_system = FractionalTextSystem::new(7.375, 16.25);
    let first = rows(text_system, 40., 1.5)?;
    assert!(first.len() > 1);
    for _ in 0..3 {
        assert_eq!(rows(text_system, 40., 1.5)?, first);
    }
    Ok(())
}

#[test]
fn wide_and_combining_characters_have_their_own_width() {
    let text_system = FractionalTextSystem::new(7.375, 16.25);
    let width = |text| text_system.width(text, px(16.)).as_f32() / 7.375;
    assert_eq!(width("ab"), 2.);
    assert_eq!(width("\u{4e2d}\u{6587}"), 4.);
    assert_eq!(width("e\u{301}"), 1.);
    assert_eq!(width("\u{1f600}"), 2.);
}

#[test]
#[should_panic(expected = "invalid text measurements")]
fn measurements_must_be_positive() {
    FractionalTextSystem::new(0., 16.);
}
