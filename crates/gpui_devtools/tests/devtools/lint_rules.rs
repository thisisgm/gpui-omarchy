//! Every rule reports a page that breaks it, and accepts the same page once it is fixed.

use crate::common::{Fixture, even_text, host, open};
use accesskit::NodeId;
use anyhow::{Result, ensure};
use gpui::{
    Bounds, Div, ElementId, InteractiveElement as _, ParentElement as _, Pixels, Role,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, canvas, div, fill, point,
    px, rgb, size,
};
use gpui_devtools::{
    HeadlessBackend, Host, LintScope,
    lint::{Finding, LintConfig, LintReport, Rule, Severity},
};

fn control(id: impl Into<ElementId>, width: f32, height: f32) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .focusable()
        .flex_none()
        .w(px(width))
        .h(px(height))
        .on_click(|_, _, _| {})
}

fn button(name: impl Into<SharedString>) -> Stateful<Div> {
    let name = name.into();
    control(name.clone(), 80., 32.).aria_label(name)
}

fn page() -> Div {
    div()
        .size_full()
        .p_4()
        .flex()
        .flex_col()
        .gap_2()
        .text_size(px(16.))
        .line_height(px(20.))
}

fn lint(host: &mut Host, fixture: Fixture, scale: f32) -> Result<LintReport> {
    lint_with(host, fixture, scale, &LintConfig::default())
}

fn lint_with(
    host: &mut Host,
    fixture: Fixture,
    scale: f32,
    config: &LintConfig,
) -> Result<LintReport> {
    let window = open(host, fixture, scale)?;
    let report = host.lint(window, config, LintScope::FrameAndHover);
    host.close(window)?;
    report
}

struct Case {
    rule: Rule,
    severity: Severity,
    broken: Fixture,
    fixed: Fixture,
}

fn case(rule: Rule, severity: Severity, broken: Fixture, fixed: Fixture) -> Case {
    Case {
        rule,
        severity,
        broken,
        fixed,
    }
}

/// `LowContrast` needs pixels, so `contrast.rs` tests it.
fn cases() -> Vec<Case> {
    use Severity::{Error, Warning};
    vec![
        case(
            Rule::UnnamedControl,
            Error,
            Fixture::new(|| page().child(control("close", 32., 32.))),
            Fixture::new(|| page().child(control("close", 32., 32.).aria_label("Close"))),
        ),
        case(
            Rule::FocusRoleMismatch,
            Error,
            Fixture::new(|| page().child(button("Photo").role(Role::Image))),
            Fixture::new(|| page().child(button("Photo"))),
        ),
        case(
            Rule::FocusRoleMismatch,
            Warning,
            Fixture::new(|| {
                page().child(
                    div()
                        .id("save")
                        .role(Role::Button)
                        .aria_label("Save")
                        .size(px(32.))
                        .on_click(|_, _, _| {}),
                )
            }),
            Fixture::new(|| page().child(button("Save"))),
        ),
        case(
            Rule::SmallTarget,
            Error,
            Fixture::new(|| {
                page().child(
                    div()
                        .flex()
                        .gap(px(2.))
                        .child(control("up", 14., 14.).aria_label("Up"))
                        .child(control("down", 14., 14.).aria_label("Down")),
                )
            }),
            Fixture::new(|| {
                page().child(
                    div()
                        .flex()
                        .gap(px(2.))
                        .child(control("up", 24., 24.).aria_label("Up"))
                        .child(control("down", 24., 24.).aria_label("Down")),
                )
            }),
        ),
        case(
            Rule::SmallTarget,
            Warning,
            Fixture::new(|| page().child(control("close", 12., 12.).aria_label("Close"))),
            // Far from any other control, a target may be smaller than 24 pixels.
            Fixture::new(|| page().child(control("close", 18., 18.).aria_label("Close"))),
        ),
        case(
            Rule::UnnamedImage,
            Error,
            Fixture::new(|| page().child(div().id("chart").role(Role::Image).size(px(40.)))),
            Fixture::new(|| {
                page().child(
                    div()
                        .id("chart")
                        .role(Role::Image)
                        .aria_label("Sales by month")
                        .size(px(40.)),
                )
            }),
        ),
        case(
            Rule::LabelInNameMismatch,
            Error,
            Fixture::new(|| page().child(button("Submit").child("Send"))),
            Fixture::new(|| page().child(button("Send the form").child("Send"))),
        ),
        case(
            Rule::DuplicateSiblingName,
            Warning,
            Fixture::new(|| {
                page()
                    .child(control("a", 80., 32.).aria_label("Delete"))
                    .child(control("b", 80., 32.).aria_label("Delete"))
            }),
            Fixture::new(|| {
                page()
                    .child(control("a", 80., 32.).aria_label("Delete a.txt"))
                    .child(control("b", 80., 32.).aria_label("Delete b.txt"))
            }),
        ),
        case(
            Rule::DanglingControls,
            Error,
            Fixture::new(|| {
                page().child(button("Menu").a11y_synthetic_children(|builder| {
                    builder.parent_node().push_controlled(NodeId(404));
                }))
            }),
            Fixture::new(|| {
                page().child(button("Menu").a11y_synthetic_children(|builder| {
                    let menu = builder.synthetic_node_id("menu");
                    builder.push_child(menu, accesskit::Node::new(Role::Menu));
                    builder.parent_node().push_controlled(menu);
                }))
            }),
        ),
        case(
            Rule::NonFiniteDraw,
            Error,
            Fixture::new(|| page().child(bar(0., f32::INFINITY))),
            Fixture::new(|| page().child(bar(0., 100.))),
        ),
        case(
            Rule::NonFiniteDraw,
            Error,
            Fixture::new(|| page().child(bar(f32::NAN, 100.))),
            Fixture::new(|| page().child(bar(0., 100.))),
        ),
        case(
            Rule::ZeroSizeInteractive,
            Error,
            Fixture::new(|| page().child(control("save", 80., 0.).aria_label("Save"))),
            Fixture::new(|| page().child(control("save", 80., 32.).aria_label("Save"))),
        ),
        case(
            Rule::ClipSlice,
            Error,
            Fixture::new(|| page().child(div().h(px(10.)).overflow_hidden().child("Cut"))),
            Fixture::new(|| page().child(div().h(px(20.)).overflow_hidden().child("Cut"))),
        ),
        case(
            Rule::ClipViolation,
            Error,
            Fixture::new(|| page().child(narrow().child("A long file name"))),
            Fixture::new(|| page().child(narrow().text_ellipsis().child("A long file name"))),
        ),
        case(
            Rule::SiblingOverlap,
            Error,
            Fixture::new(|| page().child(pair(60.))),
            Fixture::new(|| page().child(pair(80.))),
        ),
        case(
            Rule::RedundantOverdraw,
            Warning,
            Fixture::new(|| {
                page().child(
                    div()
                        .size(px(64.))
                        .bg(rgb(0xffffff))
                        .child(div().size_full().bg(rgb(0x3355aa))),
                )
            }),
            Fixture::new(|| {
                page().child(
                    div()
                        .size(px(64.))
                        .child(div().size_full().bg(rgb(0x3355aa))),
                )
            }),
        ),
        case(
            Rule::HoverLayoutShift,
            Error,
            Fixture::new(|| {
                page().child(
                    div()
                        .flex()
                        .child(button("Open").hover(|style| style.w(px(90.))))
                        .child("a.txt"),
                )
            }),
            Fixture::new(|| {
                page().child(
                    div()
                        .flex()
                        .child(button("Open").hover(|style| style.bg(rgb(0xdddddd))))
                        .child("a.txt"),
                )
            }),
        ),
    ]
}

/// A bar painted by hand, `x` from the left of its element.
fn bar(x: f32, width: f32) -> impl gpui::IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, (), window, _| {
            window.paint_quad(fill(
                Bounds::new(
                    bounds.origin + point(px(x), px(0.)),
                    size(px(width), px(4.)),
                ),
                rgb(0x3355aa),
            ));
        },
    )
    .h(px(4.))
}

fn narrow() -> Div {
    div().w(px(60.)).overflow_hidden().whitespace_nowrap()
}

/// Two buttons 80 pixels wide, the second of which starts at `x`.
fn pair(x: f32) -> Div {
    div()
        .relative()
        .h(px(32.))
        .child(button("Back").absolute().left_0())
        .child(button("Forward").absolute().left(px(x)))
}

fn describe(findings: &[Finding]) -> String {
    findings
        .iter()
        .map(|finding| format!("{:?}: {}", finding.rule, finding.message))
        .collect::<Vec<_>>()
        .join("; ")
}

#[test]
fn every_rule_turns_from_red_to_green() -> Result<()> {
    let mut host = host(even_text(), HeadlessBackend::Noop);
    for scale in [1., 1.5, 2.] {
        for case in cases() {
            let name = format!("{:?} at {scale}x", case.rule);
            let broken = lint(&mut host, case.broken, scale)?;
            let found: Vec<&Finding> = broken.of(case.rule).collect();
            ensure!(
                found
                    .iter()
                    .any(|finding| finding.severity == case.severity),
                "{name} missed the mistake, and found {}",
                describe(&broken.findings)
            );
            ensure!(
                broken
                    .findings
                    .iter()
                    .all(|finding| finding.rule == case.rule),
                "{name} set off other rules: {}",
                describe(&broken.findings)
            );
            assert_eq!(broken.passed, case.severity == Severity::Warning, "{name}");
            let fixed = lint(&mut host, case.fixed, scale)?;
            ensure!(
                fixed.passed && fixed.findings.is_empty(),
                "{name} is fixed, but still has {}",
                describe(&fixed.findings)
            );
            println!("RED   {name}: {}", found[0].message);
            println!("GREEN {name}");
        }
    }
    assert!(host.windows().is_empty());
    Ok(())
}

#[test]
fn every_rule_has_a_case() {
    let tested: Vec<Rule> = cases().iter().map(|case| case.rule).collect();
    for rule in Rule::ALL {
        assert!(
            tested.contains(&rule) || rule == Rule::LowContrast,
            "{rule:?} is never tested"
        );
    }
}

#[test]
fn a_finding_says_what_where_and_why() -> Result<()> {
    let mut host = host(even_text(), HeadlessBackend::Noop);
    let report = lint(
        &mut host,
        Fixture::new(|| page().child(control("close", 32., 30.))),
        2.,
    )?;
    let json = serde_json::to_value(&report)?;
    let finding = &json["findings"][0];
    assert_eq!(finding["rule"], "UnnamedControl");
    assert_eq!(finding["severity"], "error");
    assert_eq!(finding["wcag"], "4.1.2");
    assert_eq!(finding["node"]["role"], "Button");
    assert!(
        finding["node"]["element_id"]
            .as_str()
            .is_some_and(|id| id.contains("close"))
    );
    assert!(
        finding["node"]["source"]
            .as_str()
            .is_some_and(|source| source.contains("lint_rules.rs"))
    );
    // In logical pixels, although the window has two device pixels for each.
    assert_eq!(
        finding["bounds"],
        serde_json::json!({ "x": 16., "y": 16., "width": 32., "height": 30. })
    );
    assert_eq!(json["passed"], false);
    assert_eq!(json["skipped"][0]["rule"], "LowContrast");
    Ok(())
}

#[test]
fn suppressions_accept_findings_and_report_when_they_are_stale() -> Result<()> {
    let mut host = host(even_text(), HeadlessBackend::Noop);
    let config = LintConfig::default()
        .suppress(Rule::UnnamedControl, "close", "named in the next release")
        .suppress(Rule::UnnamedControl, "gone", "was removed");
    let report = lint_with(
        &mut host,
        Fixture::new(|| {
            page()
                .child(control("close", 32., 32.))
                .child(control("open", 32., 32.))
        }),
        1.,
        &config,
    )?;
    assert_eq!(report.suppressed.len(), 1);
    assert_eq!(report.suppressed[0].reason, "named in the next release");
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.unused_suppressions.len(), 1);
    assert_eq!(report.unused_suppressions[0].reason, "was removed");
    Ok(())
}

#[test]
fn a_suppression_needs_a_reason() -> Result<()> {
    let mut host = host(even_text(), HeadlessBackend::Noop);
    for reason in ["", " \t\n"] {
        let config = LintConfig::default().suppress(Rule::UnnamedControl, "close", reason);
        let report = lint_with(
            &mut host,
            Fixture::new(|| page().child(control("close", 32., 32.))),
            1.,
            &config,
        )?;
        assert!(!report.passed && report.suppressed.is_empty(), "{reason:?}");
        assert_eq!(report.unused_suppressions, config.suppressions);
    }
    Ok(())
}

#[test]
fn a_suppression_in_json_needs_a_reason() -> Result<()> {
    let read = |reason: &str| {
        serde_json::from_value::<LintConfig>(serde_json::json!({
            "suppressions": [{ "rule": "UnnamedControl", "reason": reason }],
        }))
    };
    assert_eq!(read("not ready")?.suppressions[0].reason, "not ready");
    for reason in ["", " \t\n"] {
        let error = read(reason).expect_err("the reason is blank");
        assert!(error.to_string().contains("needs a reason"), "{error}");
    }
    Ok(())
}

#[test]
fn a_config_can_be_read_from_json() -> Result<()> {
    let config: LintConfig = serde_json::from_str(
        r#"{ "disabled": ["RedundantOverdraw"], "severity": { "UnnamedControl": "warning" },
             "min_target": 44, "allow_spaced_targets": false }"#,
    )?;
    assert!(!config.is_enabled(Rule::RedundantOverdraw));
    assert!(serde_json::from_str::<LintConfig>(r#"{ "min_targets": 44 }"#).is_err());

    let mut host = host(even_text(), HeadlessBackend::Noop);
    let report = lint_with(
        &mut host,
        Fixture::new(|| page().child(control("close", 32., 32.))),
        1.,
        &config,
    )?;
    let found: Vec<(Rule, Severity)> = report
        .findings
        .iter()
        .map(|finding| (finding.rule, finding.severity))
        .collect();
    assert_eq!(
        found,
        [
            (Rule::SmallTarget, Severity::Error),
            (Rule::UnnamedControl, Severity::Warning)
        ]
    );
    assert!(!report.checked.contains(&Rule::RedundantOverdraw));
    Ok(())
}

#[test]
fn content_that_scrolls_may_be_cut() -> Result<()> {
    let mut host = host(even_text(), HeadlessBackend::Noop);
    let list = |scrolls: bool| {
        Fixture::new(move || {
            let list = div().id("list").h(px(45.)).w(px(100.));
            let list = if scrolls {
                list.overflow_scroll()
            } else {
                list.overflow_hidden()
            };
            // Tall enough to cut the text of the second row, and to hide the third.
            page().child(list.children(
                ["One", "Two", "Three"].map(|name| button(name).h(px(32.)).w(px(140.)).child(name)),
            ))
        })
    };
    let report = lint(&mut host, list(true), 1.)?;
    assert_eq!(describe(&report.findings), "");
    let report = lint(&mut host, list(false), 1.)?;
    assert!(report.of(Rule::ClipSlice).count() > 0);
    assert!(report.of(Rule::ClipViolation).count() > 0);
    Ok(())
}

#[test]
fn mirrored_windows_are_checked_where_they_paint() -> Result<()> {
    let mut host = host(even_text(), HeadlessBackend::Noop);
    for case in cases() {
        for (fixture, is_broken) in [(case.broken, true), (case.fixed, false)] {
            let window = open(&mut host, fixture, 1.)?;
            host.set_mirrored(window, true)?;
            let report = host.lint(window, &LintConfig::default(), LintScope::FrameAndHover)?;
            host.close(window)?;
            assert_eq!(
                report.of(case.rule).count() > 0,
                is_broken,
                "{:?}: {}",
                case.rule,
                describe(&report.findings)
            );
            assert!(is_broken || report.findings.is_empty(), "{:?}", case.rule);
        }
    }
    Ok(())
}

#[test]
fn hovering_leaves_the_pointer_where_it_was() -> Result<()> {
    let mut host = host(even_text(), HeadlessBackend::Noop);
    let window = open(&mut host, Fixture::new(|| page().child(button("Open"))), 1.)?;
    host.input(
        window,
        &[gpui_devtools::InputEvent::MouseMove { x: 30., y: 30. }],
    )?;
    let config = LintConfig {
        max_hovered: 0,
        ..LintConfig::default()
    };
    let report = host.lint(window, &config, LintScope::FrameAndHover)?;
    assert!(
        report
            .skipped
            .iter()
            .any(|skipped| skipped.reason.contains("max_hovered"))
    );
    host.lint(window, &LintConfig::default(), LintScope::FrameAndHover)?;
    let position = host.update_window(window, |window, _| window.mouse_position())?;
    assert_eq!(position, point(px(30.), px(30.)));
    Ok(())
}
