//! Snapshots of a window's accessibility tree, and what changed between two of them.

use std::collections::BTreeMap;

use accesskit::{NodeId, Toggled, TreeUpdate};
use gpui::{Bounds, NodeDebugInfo, Pixels, ScaledPixels, point, px, size};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::semantics::{Semantics, actions};

/// A rectangle in logical pixels from the top left corner of the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[allow(missing_docs, reason = "named after what they hold")]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub(crate) fn right(self) -> f32 {
        self.x + self.width
    }

    pub(crate) fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub(crate) fn center(self) -> (f32, f32) {
        (self.x + self.width / 2., self.y + self.height / 2.)
    }

    pub(crate) fn contains(self, (x, y): (f32, f32)) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub(crate) fn area(self) -> f32 {
        self.width.max(0.) * self.height.max(0.)
    }

    pub(crate) fn intersect(self, other: Self) -> Self {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        Self {
            x,
            y,
            width: (self.right().min(other.right()) - x).max(0.),
            height: (self.bottom().min(other.bottom()) - y).max(0.),
        }
    }

    /// Whether every edge is within `tolerance` of the same edge of `other`.
    pub(crate) fn is_close_to(self, other: Self, tolerance: f32) -> bool {
        self.farthest_edge(other) <= tolerance
    }

    /// The largest distance between an edge and the same edge of `other`.
    pub(crate) fn farthest_edge(self, other: Self) -> f32 {
        [
            self.x - other.x,
            self.y - other.y,
            self.right() - other.right(),
            self.bottom() - other.bottom(),
        ]
        .into_iter()
        .fold(0., |farthest, distance| farthest.max(distance.abs()))
    }

    pub(crate) fn is_finite(self) -> bool {
        [self.x, self.y, self.width, self.height]
            .into_iter()
            .all(f32::is_finite)
    }

    pub(crate) fn scaled(self, factor: f32) -> Self {
        Self {
            x: self.x * factor,
            y: self.y * factor,
            width: self.width * factor,
            height: self.height * factor,
        }
    }

    pub(crate) fn from_scaled(bounds: Bounds<ScaledPixels>) -> Self {
        Self {
            x: bounds.origin.x.as_f32(),
            y: bounds.origin.y.as_f32(),
            width: bounds.size.width.as_f32(),
            height: bounds.size.height.as_f32(),
        }
    }
}

impl From<Bounds<Pixels>> for Rect {
    fn from(bounds: Bounds<Pixels>) -> Self {
        Self {
            x: bounds.origin.x.as_f32(),
            y: bounds.origin.y.as_f32(),
            width: bounds.size.width.as_f32(),
            height: bounds.size.height.as_f32(),
        }
    }
}

impl From<Rect> for Bounds<Pixels> {
    fn from(rect: Rect) -> Self {
        Bounds::new(
            point(px(rect.x), px(rect.y)),
            size(px(rect.width), px(rect.height)),
        )
    }
}

/// A node of the accessibility tree.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs, reason = "named after the properties they hold")]
pub struct NodeSnapshot {
    /// The AccessKit id in decimal, as a string because it doesn't fit a JSON number.
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<Rect>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub focused: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    /// `true`, `false` or `mixed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toggled: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub numeric_value: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<String>,
    /// The id of the element that made the node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub element_id: Option<String>,
    /// The type of the view that rendered the element.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view: Option<&'static str>,
    /// Where the element was constructed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// The accessibility tree of a frame.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TreeSnapshot {
    /// The id of the window's node.
    pub root: String,
    /// Every node, each parent before its children.
    pub nodes: Vec<NodeSnapshot>,
}

impl TreeSnapshot {
    /// Copies `tree`, whose bounds are in device pixels of a window with `scale_factor`.
    pub fn new<'a>(
        tree: &TreeUpdate,
        node_info: impl Fn(NodeId) -> Option<&'a NodeDebugInfo>,
        scale_factor: f32,
    ) -> Self {
        let semantics = Semantics::new(tree, scale_factor);
        let root = tree
            .tree
            .as_ref()
            .map(|tree| tree.root)
            .or_else(|| tree.nodes.first().map(|(id, _)| *id));
        let mut nodes = Vec::with_capacity(tree.nodes.len());
        let mut pending: Vec<NodeId> = root.into_iter().collect();
        while let Some(id) = pending.pop() {
            let Some(node) = semantics.get(id) else {
                continue;
            };
            // Never more than the tree holds, even if a malformed tree has a cycle.
            if nodes.len() == tree.nodes.len() {
                break;
            }
            pending.extend(node.children().iter().rev());
            let info = node_info(id);
            let text = |text: Option<&str>| text.map(str::to_owned);
            nodes.push(NodeSnapshot {
                id: id.0.to_string(),
                parent: semantics.parent(id).map(|id| id.0.to_string()),
                role: format!("{:?}", node.role()),
                name: semantics.name(id),
                description: text(node.description()),
                value: text(node.value()),
                placeholder: text(node.placeholder()),
                shortcut: text(node.keyboard_shortcut()),
                // JSON has no infinity, and a value that isn't a number never equals itself.
                bounds: semantics.bounds(node).filter(|bounds| bounds.is_finite()),
                focused: tree.focus == id,
                disabled: node.is_disabled(),
                selected: node.is_selected(),
                expanded: node.is_expanded(),
                toggled: node.toggled().map(|toggled| match toggled {
                    Toggled::False => "false",
                    Toggled::True => "true",
                    Toggled::Mixed => "mixed",
                }),
                numeric_value: node.numeric_value().filter(|value| value.is_finite()),
                actions: actions(node).map(|action| format!("{action:?}")).collect(),
                children: node.children().iter().map(|id| id.0.to_string()).collect(),
                element_id: info.and_then(|info| info.element_id.clone()),
                view: info.and_then(|info| info.view),
                source: info
                    .and_then(|info| info.source_location)
                    .map(|location| location.to_string()),
            });
        }
        Self {
            root: root.map(|id| id.0.to_string()).unwrap_or_default(),
            nodes,
        }
    }

    /// The nodes that match `selector`, in tree order.
    pub fn find(&self, selector: &Selector) -> Vec<&NodeSnapshot> {
        self.nodes
            .iter()
            .filter(|node| selector.matches(node))
            .collect()
    }

    /// What changed since `earlier`.
    pub fn diff(&self, earlier: &Self) -> TreeDiff {
        let before: BTreeMap<&str, &NodeSnapshot> = earlier
            .nodes
            .iter()
            .map(|node| (node.id.as_str(), node))
            .collect();
        let after: BTreeMap<&str, &NodeSnapshot> = self
            .nodes
            .iter()
            .map(|node| (node.id.as_str(), node))
            .collect();
        TreeDiff {
            added: self
                .nodes
                .iter()
                .filter(|node| !before.contains_key(node.id.as_str()))
                .cloned()
                .collect(),
            removed: earlier
                .nodes
                .iter()
                .filter(|node| !after.contains_key(node.id.as_str()))
                .map(|node| node.id.clone())
                .collect(),
            changed: self
                .nodes
                .iter()
                .filter_map(|node| {
                    let earlier = before.get(node.id.as_str())?;
                    let fields = changed_fields(earlier, node);
                    (!fields.is_empty()).then(|| Change {
                        id: node.id.clone(),
                        fields,
                    })
                })
                .collect(),
        }
    }
}

/// The properties that differ, each with its earlier and its current value.
fn changed_fields(earlier: &NodeSnapshot, current: &NodeSnapshot) -> Map<String, Value> {
    if earlier == current {
        return Map::new();
    }
    let properties = |node| match serde_json::to_value(node) {
        Ok(Value::Object(properties)) => properties,
        _ => Map::new(),
    };
    let (earlier, current) = (properties(earlier), properties(current));
    let mut fields = Map::new();
    for name in earlier.keys().chain(current.keys()) {
        let (from, to) = (earlier.get(name), current.get(name));
        if from != to {
            fields.insert(name.clone(), serde_json::json!({ "from": from, "to": to }));
        }
    }
    fields
}

/// What changed between two trees.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TreeDiff {
    /// Nodes that are new.
    pub added: Vec<NodeSnapshot>,
    /// The ids of nodes that are gone.
    pub removed: Vec<String>,
    /// Nodes that stayed, with the properties that changed.
    pub changed: Vec<Change>,
}

/// A node whose properties changed.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Change {
    /// The id of the node.
    pub id: String,
    /// The earlier value (`from`) and the current one (`to`) of each property that changed.
    pub fields: Map<String, Value>,
}

/// Chooses nodes. A node matches if it matches every property that is given.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Selector {
    /// The role, such as `Button`.
    pub role: Option<String>,
    /// The whole accessible name.
    pub name: Option<String>,
    /// A part of the accessible name.
    pub name_contains: Option<String>,
    /// A part of the value.
    pub value_contains: Option<String>,
    /// A part of the element id.
    pub element_id: Option<String>,
    /// Whether the node has the focus.
    pub focused: Option<bool>,
}

impl Selector {
    /// Whether no property is given.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn matches(&self, node: &NodeSnapshot) -> bool {
        let contains = |part: &Option<String>, text: &Option<String>| {
            part.as_deref()
                .is_none_or(|part| text.as_deref().is_some_and(|text| text.contains(part)))
        };
        self.role.as_ref().is_none_or(|role| *role == node.role)
            && (self.name.is_none() || self.name == node.name)
            && contains(&self.name_contains, &node.name)
            && contains(&self.value_contains, &node.value)
            && contains(&self.element_id, &node.element_id)
            && self.focused.is_none_or(|focused| focused == node.focused)
    }
}
