//! Scenes of what this fork adds to text and layout: mirrored windows, wrapped bidirectional
//! paragraphs, hanging spaces, glyph runs kept between frames and subpixel antialiasing.

use std::{ops::Range, rc::Rc, sync::Arc};

use anyhow::{Result, ensure};
use gpui::{
    AppContext as _, Bounds, Context, Div, GlyphRun, HighlightStyle, InteractiveElement as _,
    IntoElement, ParentElement as _, PathBuilder, Pixels, Point, Render, Role, ShapedLine,
    SharedString, StatefulInteractiveElement as _, Styled as _, StyledText, TextAlign,
    TextRenderingMode, TextRun, Window, canvas, div, fill, font, point, px, rgb, size, svg,
};

use crate::{
    cells::{labeled_row, painted, scene_root},
    render::{MONO_FONT, UI_FONT, fallback_fonts},
    scene::{Frame, FrameContext, Palette, SceneSpec, element_view},
    scenes::images,
};

pub(crate) fn rtl_mirror() -> SceneSpec {
    SceneSpec::new(
        "rtl_mirror",
        "One panel, painted left to right and then in a window mirrored for a right-to-left \
         locale. Mirrored, the sidebar with its accent bar moves to the right edge, the card's \
         square corner moves from the bottom left to the bottom right, and its shadow falls to \
         the left. Text, paths such as the triangles, and the arrow icon move whole to their \
         mirrored places, so they still read and point as before. The code block, painted with \
         `with_unmirrored`, moves as one block and keeps its own left-to-right layout. In the \
         hover frame the pointer is over the button as it is shown, on the left, which must \
         turn accent colored.",
        size(px(480.), px(260.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                div()
                    .size_full()
                    .flex()
                    .child(sidebar(&palette))
                    .child(content(&palette))
            })
        },
    )
    .with_frames(vec![
        Frame::new("left_to_right", |_| Ok(())),
        Frame::new("right_to_left", |frame| {
            frame.update_window(|window, _| window.set_layout_mirrored(true))
        }),
        Frame::new("right_to_left_hover", |frame| {
            // The button is laid out near the right edge, and shown as far from the left one.
            frame.move_mouse(point(px(56.), px(168.)))
        }),
    ])
}

fn sidebar(palette: &Palette) -> Div {
    let accent = palette.accent;
    div()
        .w(px(120.))
        .h_full()
        .flex_none()
        .bg(palette.surface)
        .border_l_4()
        .border_color(accent)
        .p_2()
        .flex()
        .flex_col()
        .gap_2()
        .children(["Home", "שולחן עבודה", "Trash"].map(|name| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .size(px(10.))
                        .flex_none()
                        .child(painted(move |bounds, window, _| {
                            paint_triangle(bounds, accent, window)
                        })),
                )
                .child(name)
        }))
}

/// Paints a triangle that points right.
fn paint_triangle(bounds: Bounds<Pixels>, color: gpui::Hsla, window: &mut Window) {
    let mut path = PathBuilder::fill();
    path.move_to(bounds.origin);
    path.line_to(point(bounds.right(), bounds.center().y));
    path.line_to(bounds.bottom_left());
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn content(palette: &Palette) -> Div {
    let accent = palette.accent;
    let accent_text = palette.accent_text;
    let text = palette.text;
    div()
        .flex_1()
        .min_w_0()
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .p_3()
                .bg(palette.raised)
                .border_1()
                .border_color(palette.border)
                .rounded_tl(px(12.))
                .rounded_tr(px(12.))
                .rounded_br(px(12.))
                .shadow(vec![
                    gpui::BoxShadow::new(px(6.), px(6.), palette.shadow).blur_radius(px(4.)),
                ])
                .flex()
                .items_center()
                .gap_2()
                .child(
                    svg()
                        .data(images::POINTER_SVG)
                        .size(px(16.))
                        .flex_none()
                        .text_color(accent),
                )
                .child("Move 3 files to תמונות"),
        )
        .child(code_block(palette))
        .child(
            div().flex().justify_end().child(
                div()
                    .id("confirm")
                    .role(Role::Button)
                    .aria_label("Move")
                    .w(px(80.))
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .bg(palette.surface)
                    .text_color(text)
                    .hover(move |style| style.bg(accent).text_color(accent_text))
                    .child("Move"),
            ),
        )
}

/// Three bars that step right, with a line of code under them, painted unmirrored.
fn code_block(palette: &Palette) -> impl IntoElement {
    let palette = *palette;
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            window.paint_quad(fill(bounds, palette.surface));
            window.with_unmirrored(bounds, |window| {
                for step in 0..3 {
                    let bar = Bounds::new(
                        bounds.origin
                            + point(px(8. + 16. * step as f32), px(8. + 10. * step as f32)),
                        size(px(120.), px(6.)),
                    );
                    window.paint_quad(fill(bar, palette.syntax.keyword));
                }
                let line = shape("let x = 1;", MONO_FONT, px(13.), palette.text, window);
                line.paint(
                    bounds.origin + point(px(8.), px(40.)),
                    px(20.),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                )
                .expect("painting the code");
            });
        },
    )
    .w_full()
    .h(px(68.))
}

fn shape(
    text: &'static str,
    family: &'static str,
    text_size: Pixels,
    color: gpui::Hsla,
    window: &Window,
) -> ShapedLine {
    let mut font = font(family);
    font.fallbacks = Some(fallback_fonts(&[]));
    window.text_system().shape_line(
        text.into(),
        text_size,
        &[TextRun {
            len: text.len(),
            font,
            color,
            ..Default::default()
        }],
        None,
    )
}

/// Paragraphs of the `text_bidi_wrap` scene, labelled with their base direction.
pub const BIDI_PARAGRAPHS: [(&str, &str); 3] = [
    (
        "right to left",
        "העתק את הקובץ report.pdf אל תיקיית Documents לפני הפגישה היום",
    ),
    (
        "left to right",
        "Copy the folder תמונות מהחופשה to the drive before 17:30 today",
    ),
    ("only Hebrew", "כל הקבצים הועתקו בהצלחה אל הכונן החיצוני"),
];

pub(crate) fn text_bidi_wrap() -> SceneSpec {
    SceneSpec::new(
        "text_bidi_wrap",
        "Three paragraphs, each wrapped at three widths (columns). A row holds the paragraph's \
         words in reading order: the first row of a right-to-left paragraph starts at its right \
         end with the paragraph's first word, and each row is reordered on its own, so no word \
         appears on a row before one that precedes it. Latin names and 17:30 read left to right \
         on every row. Rows sit at the left edge, as `text_left` asks, except in the last \
         column, which is `text_right`. The highlight covers one range of the paragraph's \
         characters, from the third word to the sixth; where the range crosses a change of \
         direction it is drawn in separate pieces, which must cover exactly the same words at \
         every width.",
        size(px(760.), px(420.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let columns: [(&str, f32, TextAlign); 3] = [
                    ("240 px", 240., TextAlign::Left),
                    ("150 px", 150., TextAlign::Left),
                    ("150 px, right", 150., TextAlign::Right),
                ];
                let rows = BIDI_PARAGRAPHS.map(|(name, text)| {
                    let highlight = HighlightStyle {
                        background_color: Some(palette.selection),
                        ..HighlightStyle::default()
                    };
                    labeled_row(
                        &palette,
                        name,
                        div().flex().gap_4().items_start().children(columns.map(
                            |(_, width, align)| {
                                div()
                                    .w(px(width))
                                    .flex_none()
                                    .bg(palette.surface)
                                    .text_size(px(16.))
                                    .text_align(align)
                                    .child(
                                        StyledText::new(text)
                                            .with_highlights([(words(text, 2..6), highlight)]),
                                    )
                            },
                        )),
                    )
                });
                scene_root(&palette, "text_bidi_wrap · 240 px / 150 px / 150 px, right")
                    .children(rows)
            })
        },
    )
}

/// The bytes of `text` from the start of word `words.start` to the end of word `words.end - 1`.
fn words(text: &str, words: Range<usize>) -> Range<usize> {
    let mut spans = text.split(' ').scan(0, |start, word| {
        let span = *start..*start + word.len();
        *start = span.end + 1;
        Some(span)
    });
    let first = spans.nth(words.start).expect("the text has enough words");
    let last = spans
        .nth(words.len() - 2)
        .expect("the text has enough words");
    first.start..last.end
}

/// How far apart the two halves of [`text_hanging_spaces`] and [`glyph_run_reuse`] are: the same
/// content painted in two ways, which must give the same pixels.
pub const HALF_WIDTH: Pixels = px(240.);

pub(crate) fn text_hanging_spaces() -> SceneSpec {
    SceneSpec::new(
        "text_hanging_spaces",
        "The same words in 112 px boxes, with one space between words on the left half and four \
         spaces at each place the text wraps on the right half. Spaces that don't fit after a \
         word hang past the row's end instead of starting the next row, so both halves must be \
         identical: every row starts with a word, and right-aligned and centered rows line up \
         by their words, not by the spaces. The last row is Hebrew, whose spaces hang to the \
         left.",
        size(HALF_WIDTH * 2., px(400.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let half = |spaces: &'static str| {
                    let card = |align: TextAlign, words: [&str; 3]| {
                        div()
                            .w(px(112.))
                            .bg(palette.surface)
                            .text_size(px(16.))
                            .text_align(align)
                            .child(SharedString::from(words.join(spaces)))
                    };
                    let latin = ["hanging spaces", "never start a", "row of text"];
                    div()
                        .w(HALF_WIDTH)
                        .flex_none()
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(card(TextAlign::Left, latin))
                        .child(card(TextAlign::Center, latin))
                        .child(card(TextAlign::Right, latin))
                        .child(card(
                            TextAlign::Right,
                            ["הרווחים תלויים", "ואינם מתחילים", "שורה חדשה"],
                        ))
                };
                div()
                    .size_full()
                    .flex()
                    .child(half(" "))
                    .child(half("    "))
            })
        },
    )
}

/// How far [`glyph_run_reuse`] moves its lines right: an amount that puts no glyph halfway between
/// two subpixel variants at any scale factor, where rounding would depend on the glyph's distance
/// from the window's edge.
const SHIFT: Pixels = px(0.30025);

pub(crate) fn glyph_run_reuse() -> SceneSpec {
    SceneSpec::new(
        "glyph_run_reuse",
        "Four lines painted from glyph runs that live as long as the scene on the left half, and \
         from runs made for each frame on the right half. The halves must be identical in every \
         frame. The first frame looks up each glyph's atlas tile; the second paints the kept \
         runs again without a lookup; the third moves the lines down by 9.5 px, which still \
         needs none; the fourth moves them right by about a third of a pixel, which \
         picks other subpixel variants, so the kept runs must look their tiles up again. The last line is \
         made of color glyphs.",
        size(HALF_WIDTH * 2., px(168.)),
        |palette, window, cx| {
            let palette = *palette;
            let kept = Rc::new(shape_runs(&RUN_LINES, palette.text, window));
            cx.new(|_| GlyphRuns {
                palette,
                kept,
                origin: point(px(16.), px(32.)),
            })
            .into()
        },
    )
    .with_frames(vec![
        Frame::new("first", |_| Ok(())),
        Frame::new("again", |frame| check_lookups(frame, 0, |_| ())),
        Frame::new("moved_down", |frame| {
            check_lookups(frame, 0, |view| view.origin.y += px(9.5))
        }),
        Frame::new("moved_right", |frame| {
            check_lookups(frame, 1, |view| view.origin.x += SHIFT)
        }),
    ])
}

/// Applies `change`, paints twice, and fails unless each kept run looked its tiles up `expected`
/// times.
fn check_lookups(
    frame: &mut FrameContext,
    expected: usize,
    change: fn(&mut GlyphRuns),
) -> Result<()> {
    let lookups = |view: &GlyphRuns| view.kept.iter().map(GlyphRun::resolves).collect::<Vec<_>>();
    let mut before = Vec::new();
    frame.update_view(|view: &mut GlyphRuns, _, cx| {
        before = lookups(view);
        change(view);
        cx.notify();
    })?;
    let mut after = Vec::new();
    frame.update_view(|view: &mut GlyphRuns, _, cx| {
        after = lookups(view);
        cx.notify();
    })?;
    for (before, after) in before.into_iter().zip(after) {
        ensure!(
            after - before == expected,
            "a kept glyph run looked its tiles up {} times instead of {expected}",
            after - before
        );
    }
    Ok(())
}

fn shape_runs(
    lines: &[(&'static str, &'static str, f32)],
    color: gpui::Hsla,
    window: &Window,
) -> Vec<GlyphRun> {
    lines
        .iter()
        .map(|(text, family, text_size)| {
            GlyphRun::new(Arc::clone(&shape(
                text,
                family,
                px(*text_size),
                color,
                window,
            )))
        })
        .collect()
}

const RUN_LINES: [(&str, &str, f32); 4] = [
    ("Glyph runs keep their tiles", UI_FONT, 14.),
    ("fn paint_glyph_run()", MONO_FONT, 13.),
    ("שלום Hello 123", UI_FONT, 18.),
    ("AAA", "GpuiTestColor", 20.),
];

/// The view of [`glyph_run_reuse`].
struct GlyphRuns {
    palette: Palette,
    kept: Rc<Vec<GlyphRun>>,
    origin: Point<Pixels>,
}

impl Render for GlyphRuns {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let color = self.palette.text;
        let kept = self.kept.clone();
        let origin = self.origin;
        let half = |runs: Option<Rc<Vec<GlyphRun>>>| {
            div()
                .w(HALF_WIDTH)
                .h_full()
                .flex_none()
                .child(painted(move |bounds, window, _| {
                    let made;
                    let runs = match &runs {
                        Some(kept) => &**kept,
                        None => {
                            made = shape_runs(&RUN_LINES, color, window);
                            &made
                        }
                    };
                    for (row, run) in runs.iter().enumerate() {
                        let baseline = bounds.origin + origin + point(px(0.), px(32. * row as f32));
                        window
                            .paint_glyph_run(baseline, run, color)
                            .expect("painting a glyph run");
                    }
                }))
        };
        div()
            .size_full()
            .flex()
            .child(half(Some(kept)))
            .child(half(None))
    }
}

pub(crate) fn text_antialiasing() -> SceneSpec {
    SceneSpec::new(
        "text_antialiasing",
        "The same text with grayscale and then with subpixel antialiasing, for a display whose \
         pixels are red, green and blue stripes from left to right. Rows: body text, the same \
         at half opacity, monospaced text, right-to-left text, colored text and text on an \
         accent background. The grayscale frame has no colored edges. In the subpixel frame, \
         stems have colored fringes, reddish on one side and bluish on the other, while glyph \
         positions, line breaks and backgrounds stay the same. Color glyphs, in the last row, \
         look the same in both frames.",
        size(px(420.), px(280.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let sample = "Illusion mill: 1l|";
                let red: gpui::Hsla = rgb(0xdc2626).into();
                let rows: [(&str, Div); 7] = [
                    ("body", div().child(sample)),
                    ("50%", div().opacity(0.5).child(sample)),
                    ("monospaced", div().font_family(MONO_FONT).child(sample)),
                    ("right to left", div().child("שלום עולם")),
                    ("colored", div().text_color(red).child(sample)),
                    (
                        "on accent",
                        div()
                            .px_1()
                            .bg(palette.accent)
                            .text_color(palette.accent_text)
                            .child(sample),
                    ),
                    (
                        "color glyphs",
                        div().font_family("GpuiTestColor").child("AAA"),
                    ),
                ];
                scene_root(&palette, "text_antialiasing").gap_2().children(
                    rows.map(|(name, row)| labeled_row(&palette, name, row.text_size(px(15.)))),
                )
            })
        },
    )
    .with_frames(vec![
        Frame::new("grayscale", |frame| {
            frame.set_text_rendering_mode(TextRenderingMode::Grayscale)
        }),
        Frame::new("subpixel", |frame| {
            frame.set_text_rendering_mode(TextRenderingMode::Subpixel)
        }),
    ])
}
