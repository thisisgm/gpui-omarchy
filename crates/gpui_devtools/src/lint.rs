//! Checks a frame after it was drawn, from what the window recorded: its accessibility tree,
//! scene, hitboxes and text, and its pixels if there are any.
//!
//! [`FrameLinter::lint`] is a function of its [`LintInput`] alone. [`Host::lint`](crate::Host::lint)
//! gathers the input from a window, and moves the pointer over each control for
//! [`Rule::HoverLayoutShift`], which compares two frames.

mod clip;
mod config;
mod contrast;
mod geometry;
mod hover;
mod report;
mod semantic;

use std::collections::HashMap;

use accesskit::{NodeId, TreeUpdate};
use anyhow::{Context as _, Result};
use gpui::{NodeDebugInfo, PaintedText, Scene, Window};
use image::RgbaImage;

pub use config::{LintConfig, Suppression};
pub(crate) use hover::targets as hover_targets;
pub use hover::{HoverProbe, LayoutSnapshot};
pub use report::{Finding, LintReport, NodeRef, Rule, Severity, SkippedRule, SuppressedFinding};

use crate::{Rect, semantics::Semantics};

/// A region that reacts to the pointer, as painted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitArea {
    /// The whole region.
    pub bounds: Rect,
    /// What it is clipped to.
    pub clip: Rect,
}

/// What a window drew, for [`FrameLinter::lint`].
pub struct LintInput<'a> {
    /// The accessibility tree, with every node and bounds in device pixels.
    pub tree: &'a TreeUpdate,
    /// What made each node, if known.
    pub node_info: HashMap<NodeId, &'a NodeDebugInfo>,
    /// The painted scene.
    pub scene: &'a Scene,
    /// The hitboxes, back to front.
    pub hit_areas: Vec<HitArea>,
    /// The painted text, back to front.
    pub texts: &'a [PaintedText],
    /// The size of the window in logical pixels, at the origin.
    pub viewport: Rect,
    /// Device pixels for each logical pixel.
    pub scale_factor: f32,
    /// The rendered frame in device pixels. Without it, contrast isn't checked.
    pub pixels: Option<&'a RgbaImage>,
}

impl<'a> LintInput<'a> {
    /// Reads the frame that `window` drew last.
    ///
    /// Fails if [`Window::set_a11y_inspected`] wasn't on for that frame.
    pub fn from_window(window: &'a Window, pixels: Option<&'a RgbaImage>) -> Result<Self> {
        let update = window
            .last_a11y_update()
            .filter(|_| window.is_a11y_active())
            .context("the window drew no accessibility tree; turn on set_a11y_inspected first")?;
        let size = window.viewport_size();
        let viewport = Rect {
            width: size.width.as_f32(),
            height: size.height.as_f32(),
            ..Rect::default()
        };
        // Hitboxes keep their logical place, which a mirrored window reflects when it paints.
        let painted = |rect: Rect| {
            if window.layout_mirrored() {
                Rect {
                    x: viewport.width - rect.right(),
                    ..rect
                }
            } else {
                rect
            }
        };
        Ok(Self {
            tree: update.tree,
            node_info: update
                .tree
                .nodes
                .iter()
                .filter_map(|(id, _)| Some((*id, update.node_info(*id)?)))
                .collect(),
            scene: window.rendered_scene(),
            hit_areas: window
                .rendered_hitboxes()
                .iter()
                .map(|hitbox| HitArea {
                    bounds: painted(hitbox.bounds.into()),
                    clip: painted(hitbox.content_mask.bounds.into()),
                })
                .collect(),
            texts: window.rendered_texts(),
            viewport,
            scale_factor: window.scale_factor(),
            pixels,
        })
    }
}

/// Checks frames against a [`LintConfig`].
#[derive(Clone, Debug, Default)]
pub struct FrameLinter {
    config: LintConfig,
}

/// What each rule reads and where it reports.
struct Pass<'a> {
    input: &'a LintInput<'a>,
    semantics: Semantics<'a>,
    config: &'a LintConfig,
    findings: Vec<Finding>,
}

impl FrameLinter {
    /// Makes a linter with `config`.
    pub fn new(config: LintConfig) -> Self {
        Self { config }
    }

    /// The configuration.
    pub fn config(&self) -> &LintConfig {
        &self.config
    }

    /// Runs every enabled rule that needs a single frame, and [`Rule::HoverLayoutShift`] on
    /// `probes`.
    pub fn lint(&self, input: &LintInput, probes: &[HoverProbe]) -> LintReport {
        let mut pass = Pass {
            input,
            semantics: Semantics::new(input.tree, input.scale_factor),
            config: &self.config,
            findings: Vec::new(),
        };
        let mut checked = Vec::new();
        let mut skipped = Vec::new();
        for rule in Rule::ALL {
            if !self.config.is_enabled(rule) {
                continue;
            }
            let missing = match rule {
                Rule::LowContrast if input.pixels.is_none() => Some("the frame has no pixels"),
                Rule::HoverLayoutShift if probes.is_empty() => Some("no control was hovered"),
                _ => None,
            };
            if let Some(reason) = missing {
                skipped.push(SkippedRule {
                    rule,
                    reason: reason.into(),
                });
                continue;
            }
            checked.push(rule);
            match rule {
                Rule::UnnamedControl => semantic::unnamed_control(&mut pass),
                Rule::FocusRoleMismatch => semantic::focus_role_mismatch(&mut pass),
                Rule::SmallTarget => semantic::small_target(&mut pass),
                Rule::UnnamedImage => semantic::unnamed_image(&mut pass),
                Rule::LabelInNameMismatch => semantic::label_in_name_mismatch(&mut pass),
                Rule::DuplicateSiblingName => semantic::duplicate_sibling_name(&mut pass),
                Rule::DanglingControls => semantic::dangling_controls(&mut pass),
                Rule::NonFiniteDraw => geometry::non_finite_draw(&mut pass),
                Rule::ZeroSizeInteractive => geometry::zero_size_interactive(&mut pass),
                Rule::ClipSlice => clip::clip_slice(&mut pass),
                Rule::ClipViolation => clip::clip_violation(&mut pass),
                Rule::SiblingOverlap => geometry::sibling_overlap(&mut pass),
                Rule::RedundantOverdraw => geometry::redundant_overdraw(&mut pass),
                Rule::HoverLayoutShift => hover::hover_layout_shift(&mut pass, probes),
                Rule::LowContrast => contrast::low_contrast(&mut pass),
            }
        }
        LintReport::new(pass.findings, checked, skipped, &self.config)
    }
}

impl<'a> Pass<'a> {
    fn node_ref(&self, id: NodeId) -> NodeRef {
        let info = self.input.node_info.get(&id);
        NodeRef {
            id: id.0.to_string(),
            role: self
                .semantics
                .get(id)
                .map(|node| format!("{:?}", node.role()))
                .unwrap_or_default(),
            name: self.semantics.name(id),
            element_id: info.and_then(|info| info.element_id.clone()),
            view: info.and_then(|info| info.view),
            source: info
                .and_then(|info| info.source_location)
                .map(|location| location.to_string()),
        }
    }

    /// Reports a finding about the node `id`.
    fn report_node(
        &mut self,
        rule: Rule,
        severity: Severity,
        id: NodeId,
        message: String,
        details: serde_json::Value,
    ) {
        let bounds = self
            .semantics
            .get(id)
            .and_then(|node| self.semantics.bounds(node));
        let node = Some(self.node_ref(id));
        self.findings.push(Finding {
            rule,
            severity,
            wcag: rule.wcag(),
            message,
            node,
            text: None,
            bounds,
            details,
        });
    }

    /// Reports a finding about painted content, and the smallest node around it.
    fn report_painted(
        &mut self,
        rule: Rule,
        severity: Severity,
        text: Option<&str>,
        bounds: Rect,
        message: String,
        details: serde_json::Value,
    ) {
        let node = self
            .node_at(bounds.center())
            .filter(|id| self.semantics.parent(*id).is_some())
            .map(|id| self.node_ref(id));
        self.findings.push(Finding {
            rule,
            severity,
            wcag: match (rule, text) {
                // An icon falls under non-text contrast.
                (Rule::LowContrast, None) => Some("1.4.11"),
                _ => rule.wcag(),
            },
            message,
            node,
            text: text.map(str::to_owned),
            bounds: Some(bounds),
            details,
        });
    }

    /// The smallest node that contains a point.
    fn node_at(&self, position: (f32, f32)) -> Option<NodeId> {
        self.semantics
            .nodes()
            .filter_map(|(id, node)| Some((id, self.semantics.bounds(node)?)))
            .filter(|(_, bounds)| bounds.contains(position))
            .min_by(|(_, a), (_, b)| a.area().total_cmp(&b.area()))
            .map(|(id, _)| id)
    }

    /// Whether the edge that cuts `clip` belongs to a hit area that could scroll the rest into
    /// view. GPUI doesn't record what scrolls, but every scroll container has a hitbox.
    fn may_scroll(
        &self,
        clip: Rect,
        edge: impl Fn(Rect) -> f32,
        fits: impl Fn(Rect) -> bool,
    ) -> bool {
        let tolerance = 1. / self.input.scale_factor;
        self.input.hit_areas.iter().any(|area| {
            let visible = area.bounds.intersect(area.clip);
            (edge(visible) - edge(clip)).abs() <= tolerance
                && visible.intersect(clip).is_close_to(clip, tolerance)
                && fits(visible)
        })
    }
}
