//! The rule that compares a frame with the one drawn while the pointer hovers a control.

use std::collections::HashMap;

use accesskit::NodeId;
use anyhow::Result;
use gpui::Window;
use serde_json::json;

use super::{LintInput, Pass, Rule, Severity, semantic};
use crate::{Rect, semantics::Semantics};

/// Where everything is in a frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutSnapshot {
    /// The bounds of each accessibility node.
    pub nodes: Vec<(NodeId, Rect)>,
    /// The bounds of each painted line of text.
    pub texts: Vec<(String, Rect)>,
}

impl LayoutSnapshot {
    /// Reads where everything is in the frame that `window` drew last.
    pub fn from_window(window: &Window) -> Result<Self> {
        let input = LintInput::from_window(window, None)?;
        let semantics = Semantics::new(input.tree, input.scale_factor);
        Ok(Self {
            nodes: semantics
                .nodes()
                .filter_map(|(id, node)| Some((id, semantics.bounds(node)?)))
                .collect(),
            texts: input
                .texts
                .iter()
                .flat_map(|text| {
                    text.rows
                        .iter()
                        .map(|row| (text.text.to_string(), Rect::from(*row)))
                })
                .collect(),
        })
    }

    /// The node or text that moved farthest from here to `other`, and by how many pixels: the
    /// largest change of any of its edges. What only one of them has is left out, such as a
    /// tooltip.
    pub fn farthest_shift(&self, other: &Self) -> Option<(String, f32)> {
        let nodes: HashMap<NodeId, Rect> = other.nodes.iter().copied().collect();
        let moved_nodes = self.nodes.iter().filter_map(|(id, bounds)| {
            let distance = bounds.farthest_edge(*nodes.get(id)?);
            Some((format!("node {}", id.0), distance))
        });
        // Equal lines are told apart by their order.
        let mut texts: HashMap<&str, Vec<Rect>> = HashMap::new();
        for (text, bounds) in other.texts.iter().rev() {
            texts.entry(text).or_default().push(*bounds);
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (text, _) in &self.texts {
            *seen.entry(text).or_default() += 1;
        }
        let moved_texts = self.texts.iter().filter_map(|(text, bounds)| {
            let after = texts.get_mut(text.as_str())?;
            // With another number of equal lines, nothing tells which is which.
            if after.is_empty() || seen.get(text.as_str()) != Some(&after.len()) {
                return None;
            }
            if let Some(count) = seen.get_mut(text.as_str()) {
                *count -= 1;
            }
            Some((format!("text {text:?}"), bounds.farthest_edge(after.pop()?)))
        });
        moved_nodes
            .chain(moved_texts)
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
    }
}

/// The layout before and while the pointer hovers a control.
#[derive(Clone, Debug)]
pub struct HoverProbe {
    /// The control.
    pub node: NodeId,
    /// The layout with the pointer elsewhere.
    pub before: LayoutSnapshot,
    /// The layout with the pointer on the control.
    pub after: LayoutSnapshot,
}

/// The controls to hover, with their bounds.
pub(crate) fn targets(input: &LintInput) -> Vec<(NodeId, Rect)> {
    let config = super::LintConfig::default();
    semantic::hoverable(&Pass {
        input,
        semantics: Semantics::new(input.tree, input.scale_factor),
        config: &config,
        findings: Vec::new(),
    })
}

pub(super) fn hover_layout_shift(pass: &mut Pass, probes: &[HoverProbe]) {
    for probe in probes {
        let Some((moved, distance)) = probe.before.farthest_shift(&probe.after) else {
            continue;
        };
        if distance > pass.config.hover_tolerance {
            pass.report_node(
                Rule::HoverLayoutShift,
                Severity::Error,
                probe.node,
                format!("hovering the control moves {moved} by {distance} pixels"),
                json!({ "moved": moved, "distance": distance }),
            );
        }
    }
}
