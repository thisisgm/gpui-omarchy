//! Contrast is measured in the pixels that a software renderer drew.

use std::{borrow::Cow, sync::Arc};

use crate::common::{Fixture, host, open};
use anyhow::{Context as _, Result};
use gpui::{
    AssetSource, Div, InteractiveElement as _, ParentElement as _, PlatformTextSystem, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, linear_color_stop,
    linear_gradient, px, rgb, rgba, svg,
};
use gpui_devtools::{
    HeadlessBackend, Host, HostOptions, LintScope,
    lint::{Finding, LintConfig, Rule, Severity},
};
use gpui_renderer_wgpu::CosmicTextSystem;

pub fn text_system() -> Result<Arc<dyn PlatformTextSystem>> {
    let text_system = CosmicTextSystem::new_without_system_fonts("IBM Plex Sans");
    text_system.add_fonts(vec![Cow::Borrowed(include_bytes!(
        "../../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf"
    ))])?;
    Ok(Arc::new(text_system))
}

struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok((path == "square.svg").then_some(Cow::Borrowed(
            br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M3 3h10v10H3z"/></svg>"#,
        )))
    }

    fn list(&self, _: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

fn page(background: u32) -> Div {
    div()
        .size_full()
        .p_4()
        .font_family("IBM Plex Sans")
        .text_size(px(14.))
        .bg(rgb(background))
}

fn low_contrast(host: &mut Host, fixture: Fixture, scale: f32) -> Result<Vec<Finding>> {
    let window = open(host, fixture, scale)?;
    let config = LintConfig::default().only([Rule::LowContrast]);
    let report = host.lint(window, &config, LintScope::Frame)?;
    host.close(window)?;
    assert_eq!(report.checked, [Rule::LowContrast]);
    Ok(report.findings)
}

fn ratio(finding: &Finding) -> Result<f64> {
    finding.details["ratio"]
        .as_f64()
        .context("the finding has no ratio")
}

/// Text of `color` on `background`, with the ratio that WCAG's formula gives.
const PAIRS: [(u32, u32, f64); 8] = [
    (0x777777, 0xffffff, 4.48),
    (0x767676, 0xffffff, 4.54),
    (0xaaaaaa, 0xffffff, 2.32),
    (0x000000, 0xffffff, 21.),
    (0x5c6370, 0x282c34, 2.32),
    (0xabb2bf, 0x282c34, 6.60),
    (0xff0000, 0xffffff, 4.),
    (0xffffff, 0x1f5fbf, 6.15),
];

#[test]
fn text_is_measured_against_what_is_behind_it() -> Result<()> {
    let mut host = host(text_system()?, HeadlessBackend::Software);
    for scale in [1., 2.] {
        for (color, background, expected) in PAIRS {
            let findings = low_contrast(
                &mut host,
                Fixture::new(move || {
                    page(background)
                        .text_color(rgb(color))
                        .child("Thin strokes, il.")
                }),
                scale,
            )?;
            let name = format!("#{color:06x} on #{background:06x} at {scale}x");
            if expected >= 4.5 {
                assert!(findings.is_empty(), "{name}: {findings:?}");
                println!("GREEN {name}");
                continue;
            }
            let [finding] = findings.as_slice() else {
                panic!("{name}: {findings:?}");
            };
            assert_eq!(finding.severity, Severity::Error);
            assert_eq!(finding.wcag, Some("1.4.3"));
            assert_eq!(finding.text.as_deref(), Some("Thin strokes, il."));
            assert_eq!(finding.details["foreground"], format!("#{color:06x}"));
            assert_eq!(finding.details["background"], format!("#{background:06x}"));
            assert!((ratio(finding)? - expected).abs() < 0.03, "{finding:?}");
            println!("RED   {name}: {}", finding.message);
        }
    }
    Ok(())
}

#[test]
fn small_black_text_passes() -> Result<()> {
    let mut host = host(text_system()?, HeadlessBackend::Software);
    for scale in [1., 1.25, 1.5, 2.] {
        for font_size in [8., 9., 10., 11., 12., 13.] {
            let findings = low_contrast(
                &mut host,
                Fixture::new(move || {
                    page(0xffffff).text_size(px(font_size)).children(
                        ["i", "l - .", "Iliad: 1:1 -- it's."]
                            .map(|text| div().text_color(rgb(0x595959)).child(text)),
                    )
                }),
                scale,
            )?;
            assert!(findings.is_empty(), "{font_size} at {scale}: {findings:?}");
        }
    }
    Ok(())
}

#[test]
fn large_text_and_icons_need_less() -> Result<()> {
    let mut host = Host::new(HostOptions {
        text_system: text_system()?,
        assets: Arc::new(Icons),
        backend: HeadlessBackend::Software,
    });
    let text = |font_size, color| {
        Fixture::new(move || {
            page(0xffffff)
                .text_size(px(font_size))
                .text_color(rgb(color))
                .child("Title")
        })
    };
    // 3.36 to 1.
    assert!(low_contrast(&mut host, text(24., 0x8c8c8c), 1.)?.is_empty());
    assert_eq!(low_contrast(&mut host, text(23., 0x8c8c8c), 1.)?.len(), 1);
    // 2.32 to 1.
    assert_eq!(low_contrast(&mut host, text(24., 0xaaaaaa), 1.)?.len(), 1);

    let icon = |color| {
        Fixture::new(move || {
            page(0xffffff).child(
                svg()
                    .path("square.svg")
                    .size(px(16.))
                    .text_color(rgb(color)),
            )
        })
    };
    assert!(low_contrast(&mut host, icon(0x8c8c8c), 2.)?.is_empty());
    let findings = low_contrast(&mut host, icon(0xaaaaaa), 2.)?;
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].severity, Severity::Warning);
    assert_eq!(findings[0].wcag, Some("1.4.11"));
    assert_eq!(findings[0].text, None);
    Ok(())
}

#[test]
fn what_covers_text_counts() -> Result<()> {
    let mut host = host(text_system()?, HeadlessBackend::Software);
    let covered = |cover: u32| {
        Fixture::new(move || {
            page(0xffffff).child(
                div()
                    .relative()
                    .text_color(rgb(0x000000))
                    .child("Behind a veil")
                    .child(div().absolute().inset_0().bg(rgba(cover))),
            )
        })
    };
    // The declared colors are black on white in every case.
    let findings = low_contrast(&mut host, covered(0xffffffc0), 2.)?;
    assert_eq!(findings.len(), 1);
    assert!(ratio(&findings[0])? < 2.);
    assert!(low_contrast(&mut host, covered(0xffffff10), 2.)?.is_empty());
    // Text that nobody can see has no contrast to speak of.
    assert!(low_contrast(&mut host, covered(0xffffffff), 2.)?.is_empty());
    Ok(())
}

#[test]
fn the_worst_part_of_a_gradient_counts() -> Result<()> {
    let mut host = host(text_system()?, HeadlessBackend::Software);
    let gradient = |end| {
        Fixture::new(move || {
            page(0xffffff).child(
                div()
                    .w(px(160.))
                    .bg(linear_gradient(
                        90.,
                        linear_color_stop(rgb(0x202020), 0.),
                        linear_color_stop(rgb(end), 1.),
                    ))
                    .text_color(rgb(0xffffff))
                    .whitespace_nowrap()
                    .child("From dark to light text"),
            )
        })
    };
    assert_eq!(low_contrast(&mut host, gradient(0xe0e0e0), 1.)?.len(), 1);
    assert!(low_contrast(&mut host, gradient(0x404040), 1.)?.is_empty());
    Ok(())
}

#[test]
fn disabled_controls_are_exempt() -> Result<()> {
    let mut host = host(text_system()?, HeadlessBackend::Software);
    let button = |is_disabled| {
        Fixture::new(move || {
            page(0xffffff).child(
                div()
                    .id("save")
                    .role(Role::Button)
                    .aria_label("Save")
                    .aria_disabled(is_disabled)
                    .text_color(rgb(0xaaaaaa))
                    .child("Save"),
            )
        })
    };
    assert_eq!(low_contrast(&mut host, button(false), 1.)?.len(), 1);
    assert!(low_contrast(&mut host, button(true), 1.)?.is_empty());
    Ok(())
}
