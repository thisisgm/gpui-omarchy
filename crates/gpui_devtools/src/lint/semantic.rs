//! Rules about what the accessibility tree says.

use std::collections::HashMap;

use accesskit::{Action, Node, NodeId};
use gpui::Role;
use serde_json::json;

use super::{Pass, Rule, Severity};
use crate::{
    Rect,
    semantics::{
        is_control, is_interactive, is_named_by_content, is_standalone_control, is_static,
    },
};

pub(super) fn unnamed_control(pass: &mut Pass) {
    for (id, node) in pass.semantics.nodes() {
        if is_interactive(node) && pass.semantics.name(id).is_none() {
            let message = match node.placeholder() {
                Some(_) => "the control has a placeholder but no accessible name",
                None => "the control has no accessible name",
            };
            pass.report_node(
                Rule::UnnamedControl,
                Severity::Error,
                id,
                message.into(),
                json!({ "placeholder": node.placeholder() }),
            );
        }
    }
}

pub(super) fn focus_role_mismatch(pass: &mut Pass) {
    for (id, node) in pass.semantics.nodes() {
        if node.is_disabled() || node.is_hidden() {
            continue;
        }
        let role = node.role();
        let (focus, click) = (
            node.supports_action(Action::Focus),
            node.supports_action(Action::Click),
        );
        if is_static(role) && (focus || click) {
            let takes = if focus { "the focus" } else { "clicks" };
            pass.report_node(
                Rule::FocusRoleMismatch,
                Severity::Error,
                id,
                format!("the node takes {takes}, but {role:?} is not the role of a control"),
                json!({ "takes_focus": focus, "takes_clicks": click }),
            );
        } else if is_standalone_control(role)
            && !focus
            && !pass
                .semantics
                .ancestors(id)
                .filter_map(|id| pass.semantics.get(id))
                .any(|node| node.supports_action(Action::Focus))
        {
            pass.report_node(
                Rule::FocusRoleMismatch,
                Severity::Warning,
                id,
                format!("the {role:?} can't take the keyboard focus, nor can anything around it"),
                json!({ "takes_focus": false, "takes_clicks": click }),
            );
        }
    }
}

pub(super) fn small_target(pass: &mut Pass) {
    let targets: Vec<(NodeId, Rect)> = pass
        .semantics
        .nodes()
        .filter(|(_, node)| is_interactive(node))
        .filter(|(id, node)| !is_inline_link(pass, *id, node))
        .filter_map(|(id, node)| Some((id, pass.semantics.bounds(node)?)))
        .filter(|(_, bounds)| bounds.is_finite() && bounds.area() > 0.)
        .collect();
    // Node bounds are on whole device pixels, which may take half of one from a control.
    let tolerance = 0.5 / pass.input.scale_factor;
    let min = pass.config.min_target;
    let is_small = |bounds: &Rect| bounds.width.min(bounds.height) < min - tolerance;
    for (id, bounds) in &targets {
        if !is_small(bounds) {
            continue;
        }
        let center = bounds.center();
        let crowding = targets.iter().find(|(other, around)| {
            other != id
                && !is_related(pass, *id, *other)
                && (distance(center, *around) < min / 2. - tolerance
                    || is_small(around)
                        && (center.0 - around.center().0).hypot(center.1 - around.center().1)
                            < min - tolerance)
        });
        let size = format!("{} by {}", bounds.width, bounds.height);
        let (severity, message) = match crowding {
            _ if !pass.config.allow_spaced_targets => (
                Severity::Error,
                format!("the control is {size} pixels, under {min}"),
            ),
            Some((other, _)) => (
                Severity::Error,
                format!(
                    "the control is {size} pixels, under {min}, and too close to {}",
                    pass.semantics
                        .name(*other)
                        .map_or("another control".into(), |name| format!("{name:?}"))
                ),
            ),
            None if bounds.width.min(bounds.height) < pass.config.strict_target - tolerance => (
                Severity::Warning,
                format!(
                    "the control is {size} pixels, under {}",
                    pass.config.strict_target
                ),
            ),
            None => continue,
        };
        let details = json!({
            "width": bounds.width,
            "height": bounds.height,
            "min_target": min,
            "strict_target": pass.config.strict_target,
            "too_close_to": crowding.map(|(id, _)| id.0.to_string()),
        });
        pass.report_node(Rule::SmallTarget, severity, *id, message, details);
    }
}

/// WCAG exempts links in a sentence, whose height the line decides.
fn is_inline_link(pass: &Pass, id: NodeId, node: &Node) -> bool {
    node.role() == Role::Link
        && pass
            .semantics
            .parent(id)
            .and_then(|parent| pass.semantics.get(parent))
            .is_some_and(|parent| matches!(parent.role(), Role::Paragraph | Role::Label))
}

fn is_related(pass: &Pass, a: NodeId, b: NodeId) -> bool {
    pass.semantics.ancestors(a).any(|id| id == b) || pass.semantics.ancestors(b).any(|id| id == a)
}

/// The distance from a point to the nearest point of a rectangle.
fn distance((x, y): (f32, f32), rect: Rect) -> f32 {
    let dx = (rect.x - x).max(x - rect.right()).max(0.);
    let dy = (rect.y - y).max(y - rect.bottom()).max(0.);
    dx.hypot(dy)
}

pub(super) fn unnamed_image(pass: &mut Pass) {
    for (id, node) in pass.semantics.nodes() {
        if matches!(
            node.role(),
            Role::Image | Role::GraphicsSymbol | Role::Figure | Role::SvgRoot
        ) && !node.is_hidden()
            && pass.semantics.name(id).is_none()
            && node.description().is_none_or(|text| text.trim().is_empty())
        {
            pass.report_node(
                Rule::UnnamedImage,
                Severity::Error,
                id,
                "the image has no name; describe it, or give a decorative image no role".into(),
                json!({}),
            );
        }
    }
}

pub(super) fn label_in_name_mismatch(pass: &mut Pass) {
    let controls: Vec<(NodeId, Rect)> = pass
        .semantics
        .nodes()
        .filter(|(_, node)| is_interactive(node))
        .filter_map(|(id, node)| Some((id, pass.semantics.bounds(node)?)))
        .collect();
    let mut texts: HashMap<NodeId, Vec<&str>> = HashMap::new();
    for text in pass.input.texts {
        let visible = text
            .rows
            .first()
            .map(|row| Rect::from(*row).intersect(text.clip.into()));
        let Some(visible) = visible.filter(|visible| visible.area() > 0.) else {
            continue;
        };
        let around = controls
            .iter()
            .filter(|(_, bounds)| bounds.contains(visible.center()))
            .min_by(|(_, a), (_, b)| a.area().total_cmp(&b.area()));
        if let Some((id, _)) = around {
            texts.entry(*id).or_default().push(&text.text);
        }
    }
    for (id, _) in controls {
        let named_by_content = pass
            .semantics
            .get(id)
            .is_some_and(|node| is_named_by_content(node.role()));
        let (true, Some(name), Some(texts)) =
            (named_by_content, pass.semantics.name(id), texts.get(&id))
        else {
            continue;
        };
        let spoken = spoken_words(&name);
        let labels: Vec<Vec<String>> = texts
            .iter()
            .map(|text| spoken_words(text))
            .filter(|words| !words.is_empty())
            .collect();
        // A shortcut or a count beside the label needn't be in the name.
        let matches = |label: &Vec<String>| spoken.windows(label.len()).any(|part| part == label);
        if !labels.is_empty() && !labels.iter().any(matches) {
            pass.report_node(
                Rule::LabelInNameMismatch,
                Severity::Error,
                id,
                format!("the accessible name {name:?} lacks the text on the control"),
                json!({ "name": name, "visible_text": texts }),
            );
        }
    }
}

/// The words of a label in lower case, without punctuation, icons, or a word that an ellipsis
/// cuts.
fn spoken_words(text: &str) -> Vec<String> {
    let text = match text.split_once(['\u{2026}']) {
        Some((shown, _)) => shown
            .rsplit_once(char::is_whitespace)
            .map_or(shown, |(whole, _)| whole),
        None => text,
    };
    text.to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(super) fn duplicate_sibling_name(pass: &mut Pass) {
    let mut first: HashMap<(Option<NodeId>, Role, String, Option<String>), NodeId> = HashMap::new();
    for (id, node) in pass.semantics.nodes() {
        if !is_interactive(node) {
            continue;
        }
        let Some(name) = pass.semantics.name(id) else {
            continue;
        };
        let key = (
            pass.semantics.parent(id),
            node.role(),
            name.clone(),
            node.description().map(str::to_owned),
        );
        let earlier = *first.entry(key).or_insert(id);
        if earlier != id {
            pass.report_node(
                Rule::DuplicateSiblingName,
                Severity::Warning,
                id,
                format!("another {:?} beside it is also named {name:?}", node.role()),
                json!({ "same_as": earlier.0.to_string() }),
            );
        }
    }
}

pub(super) fn dangling_controls(pass: &mut Pass) {
    for (id, node) in pass.semantics.nodes() {
        for (property, targets) in references(node) {
            let missing: Vec<String> = targets
                .iter()
                .filter(|target| pass.semantics.get(**target).is_none())
                .map(|target| target.0.to_string())
                .collect();
            if !missing.is_empty() {
                let message = format!(
                    "{property} refers to {} that the tree doesn't have",
                    match missing.len() {
                        1 => "a node".into(),
                        count => format!("{count} nodes"),
                    }
                );
                let details = json!({ "property": property, "missing": missing });
                pass.report_node(
                    Rule::DanglingControls,
                    Severity::Error,
                    id,
                    message,
                    details,
                );
            }
        }
    }
}

/// The properties of a node that hold ids of other nodes, except its children.
fn references(node: &Node) -> impl Iterator<Item = (&'static str, Vec<NodeId>)> + '_ {
    [
        ("controls", node.controls().to_vec()),
        ("details", node.details().to_vec()),
        ("described_by", node.described_by().to_vec()),
        ("flow_to", node.flow_to().to_vec()),
        ("labelled_by", node.labelled_by().to_vec()),
        ("owns", node.owns().to_vec()),
        ("radio_group", node.radio_group().to_vec()),
        (
            "active_descendant",
            node.active_descendant().into_iter().collect(),
        ),
        ("error_message", node.error_message().into_iter().collect()),
        (
            "in_page_link_target",
            node.in_page_link_target().into_iter().collect(),
        ),
        ("member_of", node.member_of().into_iter().collect()),
        ("popup_for", node.popup_for().into_iter().collect()),
    ]
    .into_iter()
    .filter(|(_, targets)| !targets.is_empty())
}

/// The controls whose hover state [`Rule::HoverLayoutShift`] compares, with their bounds.
pub(super) fn hoverable(pass: &Pass) -> Vec<(NodeId, Rect)> {
    pass.semantics
        .nodes()
        .filter(|(_, node)| is_control(node.role()) || node.supports_action(Action::Click))
        .filter_map(|(id, node)| Some((id, pass.semantics.bounds(node)?)))
        .filter(|(_, bounds)| bounds.is_finite())
        .filter(|(_, bounds)| pass.input.viewport.contains(bounds.center()))
        .collect()
}
