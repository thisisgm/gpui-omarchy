//! Linux text layout and font regression tests using bundled faces.

use anyhow::{Context as _, Result};
use gpui::{
    FallbackFontClass, Font, FontFallbacks, FontId, FontMetrics, FontRun, FontWeight, GlyphId,
    LineLayout, MissingGlyph, MissingGlyphSink, Pixels, PlatformTextSystem, RenderGlyphParams,
    font, px,
};
use gpui_renderer_wgpu::CosmicTextSystem;
use std::{
    borrow::Cow,
    mem,
    sync::{Arc, Mutex},
};

fn text_system() -> Box<dyn PlatformTextSystem> {
    Box::new(CosmicTextSystem::new_without_system_fonts("IBM Plex Sans"))
}

const VARIABLE_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestVariable.ttf");
/// A weight axis from 100 to 900 and no named instances; covers "m" and "l".
const WEIGHT_AXIS_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestWeightAxis.ttf");
const IBM_PLEX: &[u8] =
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf");
const NOTO_ARABIC: &[u8] =
    include_bytes!("../../gpui_visual_tests/fonts/noto/NotoSansArabic-Regular.ttf");
const NOTO_HEBREW: &[u8] =
    include_bytes!("../../gpui_visual_tests/fonts/noto/NotoSansHebrew-Regular.ttf");
const LILEX: &[u8] = include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf");
/// Covers "A" and "m" but not "b", with ascent 800 and descent 200 at 1000 units per em.
const COLOR_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestColor.ttf");
/// Covers "A" with a COLRv1 color glyph that also has a plain outline.
const COLOR_V1_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestColorV1.ttf");
/// Both faces cover "m" and "y", with a different glyph ID for "y"; only Bold covers "x".
const FALLBACK_REGULAR: &[u8] =
    include_bytes!("../../gpui/test_fonts/GpuiTestFallback-Regular.ttf");
const FALLBACK_BOLD: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestFallback-Bold.ttf");
/// Maps printable ASCII and the Private Use Area to one glyph with only a format 13 `cmap`
/// subtable. See `crates/gpui/test_fonts/make_test_format_13_font.py`.
const FORMAT_13_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestFormat13.ttf");
/// Has a glyph for "x" but none for "m", and 1024 units per em. See
/// `crates/gpui/test_fonts/make_test_without_m_font.py`.
const WITHOUT_M_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestWithoutM.ttf");

#[test]
fn typographic_bounds_follow_the_outline_not_the_advance() -> Result<()> {
    let system = text_system();
    system.add_fonts(vec![Cow::Borrowed(VARIABLE_FONT)])?;
    for (weight, width) in [(FontWeight::NORMAL, 100.), (FontWeight::BOLD, 250.)] {
        let id = system.font_id(&Font {
            weight,
            ..font("GpuiTestVariable")
        })?;
        let stem = system.glyph_for_char(id, 'l').context("missing stem")?;
        let space = system.glyph_for_char(id, ' ').context("missing space")?;
        assert_eq!(system.advance(id, stem)?.width.round(), 600.);
        assert_eq!(system.advance(id, space)?.width.round(), 600.);
        let bounds = system.typographic_bounds(id, stem)?;
        assert_eq!(bounds.size.map(f32::round), gpui::size(width, 700.));
        assert_eq!(
            system.typographic_bounds(id, space)?.size,
            gpui::size(0., 0.)
        );
    }
    Ok(())
}

#[test]
fn variable_font_draws_bold_with_its_bold_instance() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![Cow::Borrowed(VARIABLE_FONT)])?;
    let family = "GpuiTestVariable";
    let regular = text_system.font_id(&font(family))?;
    let bold = text_system.font_id(&Font {
        weight: FontWeight::BOLD,
        ..font(family)
    })?;
    assert_ne!(regular, bold);

    let (regular_width, bold_width) = (
        ink_width(&*text_system, regular, 'l')?,
        ink_width(&*text_system, bold, 'l')?,
    );
    assert!(
        bold_width > regular_width,
        "bold stem {bold_width} should be wider than regular stem {regular_width}"
    );

    let layout = text_system.layout_line(
        "thin bold",
        px(16.),
        &[
            FontRun {
                font_id: regular,
                len: 5,
            },
            FontRun {
                font_id: bold,
                len: 4,
            },
        ],
    );
    let font_ids = layout
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter().map(|_| run.font_id))
        .collect::<Vec<_>>();
    assert_eq!(font_ids[..5], [regular; 5]);
    assert_eq!(font_ids[5..], [bold; 4]);
    Ok(())
}

/// A variable font is drawn at a weight between its named instances.
#[test]
fn variable_font_draws_weights_between_its_named_instances() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![Cow::Borrowed(VARIABLE_FONT)])?;

    let widths = [FontWeight::NORMAL, FontWeight(550.), FontWeight::BOLD]
        .into_iter()
        .map(|weight| {
            let font_id = text_system.font_id(&Font {
                weight,
                ..font("GpuiTestVariable")
            })?;
            ink_width(&*text_system, font_id, 'l')
        })
        .collect::<Result<Vec<_>>>()?;
    assert!(
        widths.is_sorted_by(|a, b| a < b),
        "stems at 400, 550 and 700 should widen, got {widths:?}"
    );
    Ok(())
}

/// A variable font without named instances is drawn at the requested weight.
#[test]
fn variable_font_without_named_instances_draws_the_requested_weight() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![Cow::Borrowed(WEIGHT_AXIS_FONT)])?;

    let widths = [FontWeight::THIN, FontWeight::NORMAL, FontWeight::BLACK]
        .into_iter()
        .map(|weight| {
            let font_id = text_system.font_id(&Font {
                weight,
                ..font("GpuiTestWeightAxis")
            })?;
            ink_width(&*text_system, font_id, 'l')
        })
        .collect::<Result<Vec<_>>>()?;
    assert!(
        widths.is_sorted_by(|a, b| a < b),
        "stems at 100, 400 and 900 should widen, got {widths:?}"
    );
    Ok(())
}

/// Text laid out in a variable font is drawn at the requested weight, not only the glyphs looked
/// up in it directly.
#[cfg(not(target_os = "windows"))]
#[test]
fn variable_font_lays_out_text_at_the_requested_weight() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![Cow::Borrowed(WEIGHT_AXIS_FONT)])?;

    let widths = [FontWeight::THIN, FontWeight::NORMAL, FontWeight::BLACK]
        .into_iter()
        .map(|weight| {
            let font_id = text_system.font_id(&Font {
                weight,
                ..font("GpuiTestWeightAxis")
            })?;
            let layout = text_system.layout_line("l", px(16.), &[FontRun { font_id, len: 1 }]);
            let run = layout.runs.first().context("no run for 'l'")?;
            assert_eq!(run.font_id, font_id);
            let glyph = run.glyphs.first().context("no glyph for 'l'")?;
            glyph_ink_width(&*text_system, run.font_id, glyph.id)
        })
        .collect::<Result<Vec<_>>>()?;
    assert!(
        widths.is_sorted_by(|a, b| a < b),
        "laid out stems at 100, 400 and 900 should widen, got {widths:?}"
    );
    Ok(())
}

fn assert_visual_cluster_order(layout: &LineLayout) {
    let mut clusters = layout
        .runs
        .iter()
        .flat_map(|run| &run.glyphs)
        .map(|glyph| (glyph.index, glyph.position.x))
        .collect::<Vec<_>>();
    clusters.dedup_by_key(|(index, _)| *index);
    assert!(
        clusters.is_sorted_by_key(|&(_, x)| x),
        "expected clusters from left to right, got {clusters:?}"
    );
}

/// Switching between Arabic and Hebrew forces real font changes within one
/// RTL word, even on a machine with just one weight of each font.
#[test]
fn rtl_word_keeps_cluster_order_across_font_changes() -> Result<()> {
    let system = text_system();
    system.add_fonts(vec![Cow::Borrowed(IBM_PLEX)])?;
    system.add_fonts(vec![Cow::Borrowed(NOTO_ARABIC), Cow::Borrowed(NOTO_HEBREW)])?;
    let font_id = system.font_id(&Font {
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "Noto Sans Arabic".into(),
            "Noto Sans Hebrew".into(),
        ])),
        ..font("IBM Plex Sans")
    })?;
    for (text, expected) in [
        ("\u{5d0}\u{5d1}\u{623}", &[4, 2, 0][..]),
        (
            "\u{5d0}\u{5d1}\u{623}\u{5d2}\u{5d3} 13",
            &[11, 12, 10, 8, 6, 4, 2, 0],
        ),
        (
            "ab \u{5d0}\u{5d1}\u{623}\u{5d2}\u{5d3}",
            &[0, 1, 2, 11, 9, 7, 5, 3],
        ),
    ] {
        let runs = [FontRun {
            len: text.len(),
            font_id,
        }];
        let layout = system.layout_line(text, px(16.), &runs);
        let hebrew = layout
            .font_id_for_index(text.find('\u{5d0}').unwrap())
            .unwrap();
        let arabic = layout
            .font_id_for_index(text.find('\u{623}').unwrap())
            .unwrap();
        assert_ne!(hebrew, arabic);
        assert_visual_cluster_order(&layout);
        let mut indices = Vec::new();
        for glyph in layout.runs.iter().flat_map(|run| &run.glyphs) {
            assert_ne!(glyph.id, GlyphId(0));
            indices.push(glyph.index);
        }
        indices.dedup();
        assert_eq!(indices, expected, "{text:?}");
    }
    Ok(())
}

fn assert_single_row_rtl_carets(wrap: Option<Pixels>, clamp: Option<usize>) -> Result<()> {
    let system = std::sync::Arc::new(CosmicTextSystem::new_without_system_fonts("IBM Plex Sans"));
    system.add_fonts(vec![
        Cow::Borrowed(IBM_PLEX),
        Cow::Borrowed(NOTO_ARABIC),
        Cow::Borrowed(NOTO_HEBREW),
    ])?;
    let system = gpui::WindowTextSystem::new(Arc::new(gpui::TextSystem::new(system)));
    let text = "\u{5d0}\u{5d1}\u{623}";
    let runs = [gpui::TextRun {
        len: text.len(),
        font: Font {
            fallbacks: Some(FontFallbacks::from_fonts(vec![
                "Noto Sans Arabic".into(),
                "Noto Sans Hebrew".into(),
            ])),
            ..font("IBM Plex Sans")
        },
        ..gpui::TextRun::default()
    }];
    let lines = system.shape_text(text.into(), px(16.), &runs, wrap, clamp)?;
    let [line] = lines.as_slice() else {
        panic!("expected one hard line")
    };
    assert_eq!(line.row_count(), 1);
    let placed = line.placed(px(18.), gpui::TextAlign::Left, px(200.));
    let left = gpui::point(px(-1.), px(1.));
    let right = gpui::point(line.content_width() + px(1.), px(1.));
    assert_eq!(
        (
            placed.index_for_position(left),
            placed.index_for_position(right),
            placed.closest_index_for_position(left),
            placed.closest_index_for_position(right),
            placed.position_for_index(6, gpui::WrapAffinity::Upstream),
        ),
        (
            Err(6),
            Err(0),
            Err(6),
            Err(0),
            Some(gpui::point(px(0.), px(0.)))
        )
    );
    Ok(())
}

#[test]
fn r2_unwrapped_rtl_caret_edges() -> Result<()> {
    assert_single_row_rtl_carets(None, None)
}

#[test]
fn r2_clamped_rtl_caret_edges() -> Result<()> {
    assert_single_row_rtl_carets(Some(px(200.)), Some(1))
}

#[test]
fn fallback_fonts_shape_characters_the_font_lacks() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![Cow::Borrowed(LILEX), Cow::Borrowed(COLOR_FONT)])?;
    let font_id = text_system.font_id(&Font {
        fallbacks: Some(FontFallbacks::from_fonts(vec!["Lilex".into()])),
        ..font("GpuiTestColor")
    })?;
    let lilex_id = text_system.font_id(&font("Lilex"))?;

    let layout = text_system.layout_line("Ab", px(16.), &[FontRun { font_id, len: 2 }]);

    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 0),
        expected_glyph(&*text_system, font_id, 'A')
    );
    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 1),
        expected_glyph(&*text_system, lilex_id, 'b')
    );
    Ok(())
}

#[test]
fn fallback_fonts_with_a_format_13_cmap_shape_characters_the_font_lacks() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![
        Cow::Borrowed(LILEX),
        Cow::Borrowed(COLOR_FONT),
        Cow::Borrowed(FORMAT_13_FONT),
    ])?;
    let font_id = text_system.font_id(&Font {
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "GpuiTestFormat13".into(),
            "Lilex".into(),
        ])),
        ..font("GpuiTestColor")
    })?;
    let format_13_id = text_system.font_id(&font("GpuiTestFormat13"))?;

    let layout = text_system.layout_line("Ab", px(16.), &[FontRun { font_id, len: 2 }]);

    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 0),
        expected_glyph(&*text_system, font_id, 'A')
    );
    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 1),
        expected_glyph(&*text_system, format_13_id, 'b'),
        "the first fallback font covers the character"
    );
    Ok(())
}

/// Script and emoji fonts often lack Latin glyphs, which a primary font needs on some
/// platforms. They still shape the characters they cover as fallback fonts.
#[test]
fn fallback_fonts_without_an_m_shape_characters_the_font_lacks() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![
        Cow::Borrowed(LILEX),
        Cow::Borrowed(COLOR_FONT),
        Cow::Borrowed(WITHOUT_M_FONT),
    ])?;
    let font_id = text_system.font_id(&Font {
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "GpuiTestWithoutM".into(),
            "Lilex".into(),
        ])),
        ..font("GpuiTestColor")
    })?;

    let layout = text_system.layout_line("Ax", px(16.), &[FontRun { font_id, len: 2 }]);

    let Some(FaceGlyph {
        glyph_id,
        units_per_em,
        ..
    }) = shaped_glyph_at(&*text_system, &layout, 1)
    else {
        panic!("no glyph shaped for x");
    };
    assert_eq!(
        (glyph_id, units_per_em),
        (GlyphId(2), 1024),
        "the first fallback font covers the character"
    );
    Ok(())
}

#[test]
fn fallback_fonts_shape_characters_only_some_of_their_faces_cover() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![
        Cow::Borrowed(VARIABLE_FONT),
        Cow::Borrowed(FALLBACK_REGULAR),
        Cow::Borrowed(FALLBACK_BOLD),
    ])?;
    let font_id = text_system.font_id(&Font {
        weight: FontWeight::BOLD,
        fallbacks: Some(FontFallbacks::from_fonts(vec!["GpuiTestFallback".into()])),
        ..font("GpuiTestVariable")
    })?;
    let fallback_bold_id = text_system.font_id(&Font {
        weight: FontWeight::BOLD,
        ..font("GpuiTestFallback")
    })?;

    let layout = text_system.layout_line("bx", px(16.), &[FontRun { font_id, len: 2 }]);

    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 0),
        expected_glyph(&*text_system, font_id, 'b')
    );
    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 1),
        expected_glyph(&*text_system, fallback_bold_id, 'x')
    );
    Ok(())
}

#[test]
fn fallback_fonts_shape_characters_only_a_heavier_face_covers() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![
        Cow::Borrowed(VARIABLE_FONT),
        Cow::Borrowed(FALLBACK_REGULAR),
        Cow::Borrowed(FALLBACK_BOLD),
    ])?;
    let font_id = text_system.font_id(&Font {
        fallbacks: Some(FontFallbacks::from_fonts(vec!["GpuiTestFallback".into()])),
        ..font("GpuiTestVariable")
    })?;
    let fallback_bold_id = text_system.font_id(&Font {
        weight: FontWeight::BOLD,
        ..font("GpuiTestFallback")
    })?;

    let layout = text_system.layout_line("bx", px(16.), &[FontRun { font_id, len: 2 }]);

    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 1),
        expected_glyph(&*text_system, fallback_bold_id, 'x'),
        "a regular font falls back to the only face of its fallback family that covers the character"
    );
    Ok(())
}

/// A font that lacks the requested weight falls back to the face of that weight.
#[test]
fn fallback_fonts_follow_a_weight_the_font_lacks() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![
        Cow::Borrowed(COLOR_FONT),
        Cow::Borrowed(FALLBACK_REGULAR),
        Cow::Borrowed(FALLBACK_BOLD),
    ])?;

    for weight in [FontWeight::NORMAL, FontWeight::BOLD] {
        let font_id = text_system.font_id(&Font {
            weight,
            fallbacks: Some(FontFallbacks::from_fonts(vec!["GpuiTestFallback".into()])),
            ..font("GpuiTestColor")
        })?;
        let fallback_id = text_system.font_id(&Font {
            weight,
            ..font("GpuiTestFallback")
        })?;

        let layout = text_system.layout_line("Ay", px(16.), &[FontRun { font_id, len: 2 }]);

        assert_eq!(
            shaped_glyph_at(&*text_system, &layout, 1),
            expected_glyph(&*text_system, fallback_id, 'y'),
            "a font with only a regular face falls back to the face of the requested weight {weight:?}"
        );
    }
    Ok(())
}

/// A variable fallback font is drawn at the requested weight when the font lacks it.
#[test]
fn variable_fallback_fonts_draw_a_weight_the_font_lacks() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![
        Cow::Borrowed(COLOR_FONT),
        Cow::Borrowed(WEIGHT_AXIS_FONT),
    ])?;

    let widths = [FontWeight::THIN, FontWeight::NORMAL, FontWeight::BLACK]
        .into_iter()
        .map(|weight| {
            let font_id = text_system.font_id(&Font {
                weight,
                fallbacks: Some(FontFallbacks::from_fonts(vec!["GpuiTestWeightAxis".into()])),
                ..font("GpuiTestColor")
            })?;
            let layout = text_system.layout_line("Al", px(16.), &[FontRun { font_id, len: 2 }]);
            let (fallback_id, glyph_id) = layout
                .runs
                .iter()
                .find_map(|run| {
                    let glyph = run.glyphs.iter().find(|glyph| glyph.index == 1)?;
                    Some((run.font_id, glyph.id))
                })
                .context("no glyph for 'l'")?;
            assert_eq!(
                Some(FaceGlyph::new(&*text_system, fallback_id, glyph_id)),
                expected_glyph(
                    &*text_system,
                    text_system.font_id(&font("GpuiTestWeightAxis"))?,
                    'l'
                ),
                "'l' falls back to GpuiTestWeightAxis at {weight:?}"
            );
            glyph_ink_width(&*text_system, fallback_id, glyph_id)
        })
        .collect::<Result<Vec<_>>>()?;
    assert!(
        widths.is_sorted_by(|a, b| a < b),
        "fallback stems at 100, 400 and 900 should widen, got {widths:?}"
    );
    Ok(())
}

#[test]
fn adding_the_same_fonts_twice_keeps_one_family_and_its_fallbacks() -> Result<()> {
    let text_system = text_system();
    for _ in 0..2 {
        text_system.add_fonts(vec![Cow::Borrowed(LILEX), Cow::Borrowed(COLOR_FONT)])?;
    }
    let font_id = text_system.font_id(&Font {
        fallbacks: Some(FontFallbacks::from_fonts(vec!["Lilex".into()])),
        ..font("GpuiTestColor")
    })?;
    let lilex_id = text_system.font_id(&font("Lilex"))?;

    let font_names = text_system.all_font_names();
    for family in ["Lilex", "GpuiTestColor"] {
        let count = font_names.iter().filter(|name| *name == family).count();
        assert_eq!(count, 1, "{family} is listed {count} times");
    }
    let layout = text_system.layout_line("Ab", px(16.), &[FontRun { font_id, len: 2 }]);
    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 1),
        expected_glyph(&*text_system, lilex_id, 'b')
    );
    Ok(())
}

#[test]
fn fallback_glyphs_do_not_change_line_ascent_or_descent() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![Cow::Borrowed(LILEX), Cow::Borrowed(COLOR_FONT)])?;
    let lilex_id = text_system.font_id(&font("Lilex"))?;
    let font_size = px(20.);

    for primary in [
        Font {
            fallbacks: Some(FontFallbacks::from_fonts(vec!["Lilex".into()])),
            ..font("GpuiTestColor")
        },
        font("GpuiTestColor"),
    ] {
        let primary_id = text_system.font_id(&primary)?;
        for text in ["Am", "Amb", "A\u{2029}b", "A\u{1c}b"] {
            let layout = text_system.layout_line(
                text,
                font_size,
                &[FontRun {
                    font_id: primary_id,
                    len: text.len(),
                }],
            );
            assert_ascent_and_descent(
                &layout,
                (px(16.), px(4.)),
                &format!("{text:?} in {primary:?}"),
            );
        }
    }

    let primary_id = text_system.font_id(&font("GpuiTestColor"))?;
    let layout = text_system.layout_line(
        "Amb",
        font_size,
        &[
            FontRun {
                font_id: primary_id,
                len: 2,
            },
            FontRun {
                font_id: lilex_id,
                len: 1,
            },
        ],
    );
    assert_ascent_and_descent(
        &layout,
        (px(20.5), px(5.5)),
        "a run in a taller font the caller asked for counts towards the line",
    );
    Ok(())
}

#[test]
fn color_glyphs_are_shaped_as_emoji() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![Cow::Borrowed(LILEX), Cow::Borrowed(COLOR_FONT)])?;
    let font_size = px(16.);
    let shaped = |family| -> Result<Vec<(Option<GlyphId>, GlyphId, bool)>> {
        let font_id = text_system.font_id(&font(family))?;
        let layout = text_system.layout_line("Am", font_size, &[FontRun { font_id, len: 2 }]);
        Ok(layout
            .runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .zip("Am".chars())
            .map(|(glyph, character)| {
                (
                    text_system.glyph_for_char(font_id, character),
                    glyph.id,
                    glyph.is_emoji,
                )
            })
            .collect())
    };
    for (expected_id, glyph_id, is_emoji) in shaped("Lilex")? {
        assert_eq!(Some(glyph_id), expected_id);
        assert!(!is_emoji, "Lilex has no color glyphs");
    }
    let color_glyphs = shaped("GpuiTestColor")?;
    assert_eq!(color_glyphs.len(), 2);
    for ((expected_id, glyph_id, is_emoji), (character, has_color_layers)) in
        color_glyphs.into_iter().zip([('A', true), ('m', false)])
    {
        assert_eq!(Some(glyph_id), expected_id);
        assert_eq!(
            is_emoji, has_color_layers,
            "only glyphs with color layers are emoji, but {character:?} has is_emoji {is_emoji}"
        );
    }

    let color_id = text_system.font_id(&font("GpuiTestColor"))?;
    let raster_bounds = |character| -> Result<_> {
        let glyph_id = text_system
            .glyph_for_char(color_id, character)
            .with_context(|| format!("no glyph for {character:?}"))?;
        text_system.glyph_raster_bounds(&RenderGlyphParams {
            font_id: color_id,
            glyph_id,
            font_size,
            subpixel_variant: Default::default(),
            scale_factor: 1.,
            is_emoji: true,
            subpixel_rendering: false,
            dilation: 0,
        })
    };
    assert!(!raster_bounds('A')?.is_empty(), "'A' has a color glyph");
    Ok(())
}

#[test]
fn colr_v1_glyphs_use_the_text_outline() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![Cow::Borrowed(COLOR_V1_FONT)])?;
    let font_id = text_system.font_id(&font("GpuiTestColorV1"))?;
    let font_size = px(24.);
    let layout = text_system.layout_line("A", font_size, &[FontRun { font_id, len: 1 }]);
    let glyphs = layout
        .runs
        .iter()
        .flat_map(|run| &run.glyphs)
        .collect::<Vec<_>>();
    let [glyph] = glyphs[..] else {
        anyhow::bail!("expected one glyph for \"A\", got {glyphs:?}");
    };
    assert!(!glyph.is_emoji);

    let params = RenderGlyphParams {
        font_id,
        glyph_id: glyph.id,
        font_size,
        subpixel_variant: Default::default(),
        scale_factor: 1.,
        is_emoji: glyph.is_emoji,
        subpixel_rendering: false,
        dilation: 0,
    };
    let bounds = text_system.glyph_raster_bounds(&params)?;
    let (size, pixels) = text_system.rasterize_glyph(&params, bounds)?;
    assert_eq!(pixels.len(), size.width.0 as usize * size.height.0 as usize);
    assert!(pixels.iter().any(|&byte| byte > 0), "the glyph is drawn");
    Ok(())
}

/// `Window::paint_emoji` sends any glyph to the polychrome atlas, which holds 4 bytes per
/// pixel, so a glyph without color data is drawn from its outline in black.
#[test]
fn plain_glyphs_rasterized_as_emoji_are_drawn_black() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![Cow::Borrowed(LILEX)])?;
    let font_id = text_system.font_id(&font("Lilex"))?;
    let params = RenderGlyphParams {
        font_id,
        glyph_id: text_system
            .glyph_for_char(font_id, 'A')
            .context("no glyph for 'A'")?,
        font_size: px(24.),
        subpixel_variant: Default::default(),
        scale_factor: 1.,
        is_emoji: true,
        subpixel_rendering: false,
        dilation: 0,
    };
    let bounds = text_system.glyph_raster_bounds(&params)?;
    let (size, pixels) = text_system.rasterize_glyph(&params, bounds)?;
    assert_eq!(
        pixels.len(),
        size.width.0 as usize * size.height.0 as usize * 4
    );
    assert!(
        pixels
            .chunks_exact(4)
            .all(|pixel| matches!(pixel, [0, 0, 0, _])),
        "every pixel is black"
    );
    assert!(
        pixels.chunks_exact(4).any(|pixel| pixel[3] > 0),
        "the glyph is drawn"
    );
    Ok(())
}

/// A glyph and the face it was drawn from.
///
/// Text systems may give one face several `FontId`s, so faces are told apart by their metrics.
#[derive(Debug, PartialEq)]
struct FaceGlyph {
    glyph_id: GlyphId,
    units_per_em: u32,
    ascent: f32,
    descent: f32,
}

impl FaceGlyph {
    fn new(text_system: &dyn PlatformTextSystem, font_id: FontId, glyph_id: GlyphId) -> Self {
        let FontMetrics {
            units_per_em,
            ascent,
            descent,
            ..
        } = text_system.font_metrics(font_id);
        Self {
            glyph_id,
            units_per_em,
            ascent,
            descent,
        }
    }
}

/// A grapheme no font covers is reported whole to the missing-glyph sink, with the spacing class
/// of the font its run asked for, and nothing is reported once the sink is removed.
#[test]
fn graphemes_no_font_covers_are_reported() -> Result<()> {
    let text_system = text_system();
    text_system.add_fonts(vec![Cow::Borrowed(IBM_PLEX), Cow::Borrowed(LILEX)])?;
    let sink = Arc::new(CollectedMissingGlyphs::default());
    text_system.set_missing_glyph_sink(Some(sink.clone()));
    let uncovered = UNCOVERED_GRAPHEME;
    let text = format!("a{uncovered}b");
    for (family, font_class) in [
        ("IBM Plex Sans", FallbackFontClass::Proportional),
        ("Lilex", FallbackFontClass::Monospace),
    ] {
        let font_id = text_system.font_id(&font(family))?;
        let runs = [FontRun {
            font_id,
            len: text.len(),
        }];
        text_system.layout_line(&text, px(16.), &runs);
        assert_eq!(
            sink.take(),
            [MissingGlyph::new(uncovered.into(), font_class)],
            "{family}"
        );
    }

    text_system.set_missing_glyph_sink(None);
    let font_id = text_system.font_id(&font("IBM Plex Sans"))?;
    let runs = [FontRun {
        font_id,
        len: text.len(),
    }];
    text_system.layout_line(&text, px(16.), &runs);
    assert_eq!(sink.take(), []);
    Ok(())
}

/// The glyph shaped for the character at `index`.
fn shaped_glyph_at(
    text_system: &dyn PlatformTextSystem,
    layout: &LineLayout,
    index: usize,
) -> Option<FaceGlyph> {
    layout.runs.iter().find_map(|run| {
        let glyph = run.glyphs.iter().find(|glyph| glyph.index == index)?;
        Some(FaceGlyph::new(text_system, run.font_id, glyph.id))
    })
}

/// The glyph `font_id` has for `character`.
fn expected_glyph(
    text_system: &dyn PlatformTextSystem,
    font_id: FontId,
    character: char,
) -> Option<FaceGlyph> {
    let glyph_id = text_system.glyph_for_char(font_id, character)?;
    Some(FaceGlyph::new(text_system, font_id, glyph_id))
}

fn assert_ascent_and_descent(layout: &LineLayout, expected: (Pixels, Pixels), context: &str) {
    let (ascent, descent) = expected;
    assert!(
        (layout.ascent - ascent).abs() < px(0.01) && (layout.descent - descent).abs() < px(0.01),
        "{context}: expected ascent and descent {expected:?}, got {:?}",
        (layout.ascent, layout.descent)
    );
}

/// The width of the ink `character` draws at 64px.
fn ink_width(
    text_system: &dyn PlatformTextSystem,
    font_id: FontId,
    character: char,
) -> Result<i32> {
    let glyph_id = text_system
        .glyph_for_char(font_id, character)
        .with_context(|| format!("no glyph for {character:?}"))?;
    glyph_ink_width(text_system, font_id, glyph_id)
}

/// The width of the ink `glyph_id` draws at 64px.
fn glyph_ink_width(
    text_system: &dyn PlatformTextSystem,
    font_id: FontId,
    glyph_id: GlyphId,
) -> Result<i32> {
    let bounds = text_system.glyph_raster_bounds(&RenderGlyphParams {
        font_id,
        glyph_id,
        font_size: px(64.),
        subpixel_variant: Default::default(),
        scale_factor: 1.,
        is_emoji: false,
        subpixel_rendering: false,
        dilation: 0,
    })?;
    Ok(bounds.size.width.0)
}

/// A grapheme no font has a glyph for: a noncharacter, which fonts don't map, followed by a
/// combining mark that most fonts do map.
const UNCOVERED_GRAPHEME: &str = "\u{10FFFF}\u{0301}";

/// Missing glyphs reported to the sink since the last [`CollectedMissingGlyphs::take`].
#[derive(Default)]
struct CollectedMissingGlyphs(Mutex<Vec<MissingGlyph>>);

impl CollectedMissingGlyphs {
    fn take(&self) -> Vec<MissingGlyph> {
        mem::take(&mut *self.0.lock().unwrap_or_else(|error| error.into_inner()))
    }
}

impl MissingGlyphSink for CollectedMissingGlyphs {
    fn report(&self, missing_glyphs: Vec<MissingGlyph>) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .extend(missing_glyphs);
    }
}
