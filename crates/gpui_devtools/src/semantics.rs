//! What the nodes of an accessibility tree mean: their parents, names, and whether they are
//! controls.

use std::collections::HashMap;

use accesskit::{Action, Node, NodeId, TreeUpdate};
use gpui::Role;

use crate::Rect;

/// An accessibility tree with its nodes indexed.
pub(crate) struct Semantics<'a> {
    nodes: &'a [(NodeId, Node)],
    index: HashMap<NodeId, usize>,
    parents: HashMap<NodeId, NodeId>,
    scale_factor: f32,
}

impl<'a> Semantics<'a> {
    pub fn new(tree: &'a TreeUpdate, scale_factor: f32) -> Self {
        let mut index = HashMap::with_capacity(tree.nodes.len());
        let mut parents = HashMap::with_capacity(tree.nodes.len());
        for (position, (id, node)) in tree.nodes.iter().enumerate() {
            index.insert(*id, position);
            for child in node.children() {
                parents.insert(*child, *id);
            }
        }
        Self {
            nodes: &tree.nodes,
            index,
            parents,
            scale_factor,
        }
    }

    pub fn nodes(&self) -> impl Iterator<Item = (NodeId, &'a Node)> + use<'a> {
        self.nodes.iter().map(|(id, node)| (*id, node))
    }

    pub fn get(&self, id: NodeId) -> Option<&'a Node> {
        self.index.get(&id).map(|position| &self.nodes[*position].1)
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.parents.get(&id).copied()
    }

    /// The ancestors of `id`, nearest first.
    pub fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        // A tree can't be deeper than it has nodes, which also ends a malformed cycle.
        std::iter::successors(self.parent(id), |id| self.parent(*id)).take(self.nodes.len())
    }

    /// Bounds in logical pixels of the window.
    pub fn bounds(&self, node: &Node) -> Option<Rect> {
        let bounds = node.bounds()?;
        let scale = f64::from(self.scale_factor);
        Some(Rect {
            x: (bounds.x0 / scale) as f32,
            y: (bounds.y0 / scale) as f32,
            width: ((bounds.x1 - bounds.x0) / scale) as f32,
            height: ((bounds.y1 - bounds.y0) / scale) as f32,
        })
    }

    /// The accessible name: the label, the labelling nodes, or for roles that are named by what
    /// they contain, the text inside.
    pub fn name(&self, id: NodeId) -> Option<String> {
        let node = self.get(id)?;
        let named = |text: &str| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
        if let Some(name) = node.label().and_then(named) {
            return Some(name);
        }
        if node.role() == Role::Label {
            return node.value().and_then(named);
        }
        let from: Vec<&str> = if !node.labelled_by().is_empty() {
            node.labelled_by()
                .iter()
                .filter_map(|id| self.get(*id))
                .filter_map(own_text)
                .collect()
        } else if is_named_by_content(node.role()) {
            let mut texts = Vec::new();
            self.collect_texts(node, &mut texts, 0);
            texts
        } else {
            Vec::new()
        };
        named(&from.join(" "))
    }

    fn collect_texts(&self, node: &'a Node, texts: &mut Vec<&'a str>, depth: usize) {
        if depth > self.nodes.len() {
            return;
        }
        for child in node.children().iter().filter_map(|id| self.get(*id)) {
            match child.role() {
                Role::Label | Role::Image | Role::TextRun => texts.extend(own_text(child)),
                _ => self.collect_texts(child, texts, depth + 1),
            }
        }
    }
}

fn own_text(node: &Node) -> Option<&str> {
    node.label().or_else(|| node.value())
}

/// The actions a node supports.
pub(crate) fn actions(node: &Node) -> impl Iterator<Item = Action> + '_ {
    (0..)
        .map_while(Action::n)
        .filter(|action| node.supports_action(*action))
}

/// The action with the name that a snapshot gives it.
pub(crate) fn action_named(name: &str) -> Option<Action> {
    (0..)
        .map_while(Action::n)
        .find(|action| format!("{action:?}") == name)
}

/// Whether the user can operate the node: a control, or anything that takes clicks.
pub(crate) fn is_interactive(node: &Node) -> bool {
    !node.is_disabled()
        && !node.is_hidden()
        && (is_control(node.role()) || node.supports_action(Action::Click))
}

/// Whether nodes with this role exist to be operated.
pub(crate) fn is_control(role: Role) -> bool {
    is_standalone_control(role)
        || matches!(
            role,
            Role::MenuItem
                | Role::MenuItemCheckBox
                | Role::MenuItemRadio
                | Role::MenuListOption
                | Role::ListBoxOption
                | Role::RadioButton
                | Role::Tab
                | Role::TreeItem
        )
}

/// Whether nodes with this role take keyboard focus themselves. Items of a menu, list box, tab
/// list or tree may leave the focus on their container.
pub(crate) fn is_standalone_control(role: Role) -> bool {
    is_text_field(role)
        || matches!(
            role,
            Role::Button
                | Role::DefaultButton
                | Role::CheckBox
                | Role::ColorWell
                | Role::ComboBox
                | Role::DisclosureTriangle
                | Role::Link
                | Role::Slider
                | Role::SpinButton
                | Role::Switch
        )
}

fn is_text_field(role: Role) -> bool {
    matches!(
        role,
        Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::DateInput
            | Role::DateTimeInput
            | Role::WeekInput
            | Role::MonthInput
            | Role::TimeInput
            | Role::EmailInput
            | Role::NumberInput
            | Role::PasswordInput
            | Role::PhoneNumberInput
            | Role::UrlInput
            | Role::EditableComboBox
    )
}

/// Whether the text inside a node with this role names it.
pub(crate) fn is_named_by_content(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::DefaultButton
            | Role::CheckBox
            | Role::DisclosureTriangle
            | Role::Link
            | Role::ListBoxOption
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::MenuListOption
            | Role::RadioButton
            | Role::Switch
            | Role::Tab
            | Role::TreeItem
    )
}

/// Whether a role only presents something, so that focus or clicks on it would surprise.
pub(crate) fn is_static(role: Role) -> bool {
    matches!(
        role,
        Role::Unknown
            | Role::Caption
            | Role::Emphasis
            | Role::GraphicsSymbol
            | Role::Heading
            | Role::Image
            | Role::Label
            | Role::Legend
            | Role::LineBreak
            | Role::ListMarker
            | Role::Meter
            | Role::Paragraph
            | Role::ProgressIndicator
            | Role::Status
            | Role::Strong
            | Role::TextRun
            | Role::Time
            | Role::Tooltip
    )
}
