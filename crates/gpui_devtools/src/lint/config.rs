use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize, de::Error as _};

use super::{Finding, Rule, Severity};

/// Which rules run and what they accept. The default follows WCAG 2.2 level AA.
///
/// Lengths are in logical pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LintConfig {
    /// Rules that don't run.
    pub disabled: BTreeSet<Rule>,
    /// Severities that replace a rule's own.
    pub severity: BTreeMap<Rule, Severity>,
    /// Findings that are accepted.
    pub suppressions: Vec<Suppression>,
    /// The width and height a control needs, 24 by default.
    pub min_target: f32,
    /// Whether a smaller control passes if a circle of [`Self::min_target`] around it touches no
    /// other control, as WCAG allows. On by default.
    pub allow_spaced_targets: bool,
    /// The size under which even a spaced control is reported, as a warning. 16 by default.
    pub strict_target: f32,
    /// The contrast ratio text needs, 4.5 by default.
    pub text_contrast: f32,
    /// The font size from which [`Self::large_text_contrast`] is enough, 24 by default.
    pub large_text_size: f32,
    /// The contrast ratio large text needs, 3 by default.
    pub large_text_contrast: f32,
    /// The contrast ratio an icon needs, 3 by default.
    pub icon_contrast: f32,
    /// How far controls may cover each other, 1 by default.
    pub overlap_tolerance: f32,
    /// How much of a line or control may be cut off, 1 by default.
    pub clip_tolerance: f32,
    /// How far an edge may move on hover, 0.5 by default.
    pub hover_tolerance: f32,
    /// How many controls [`Host::lint`](crate::Host::lint) hovers, 64 by default.
    pub max_hovered: usize,
    /// The smallest area whose overdraw is reported, 1024 by default.
    pub min_overdraw_area: f32,
}

impl Default for LintConfig {
    fn default() -> Self {
        Self {
            disabled: BTreeSet::new(),
            severity: BTreeMap::new(),
            suppressions: Vec::new(),
            min_target: 24.,
            allow_spaced_targets: true,
            strict_target: 16.,
            text_contrast: 4.5,
            large_text_size: 24.,
            large_text_contrast: 3.,
            icon_contrast: 3.,
            overlap_tolerance: 1.,
            clip_tolerance: 1.,
            hover_tolerance: 0.5,
            max_hovered: 64,
            min_overdraw_area: 1024.,
        }
    }
}

impl LintConfig {
    /// Runs only `rules`.
    pub fn only(mut self, rules: impl IntoIterator<Item = Rule>) -> Self {
        let rules: BTreeSet<Rule> = rules.into_iter().collect();
        self.disabled
            .extend(Rule::ALL.into_iter().filter(|rule| !rules.contains(rule)));
        self
    }

    /// Accepts findings of `rule` on elements whose id contains `element_id`. A blank `reason`
    /// accepts nothing.
    pub fn suppress(mut self, rule: Rule, element_id: &str, reason: &str) -> Self {
        self.suppressions.push(Suppression {
            rule,
            element_id: Some(element_id.to_owned()),
            name: None,
            text: None,
            reason: reason.to_owned(),
        });
        self
    }

    /// Whether `rule` runs.
    pub fn is_enabled(&self, rule: Rule) -> bool {
        !self.disabled.contains(&rule)
    }
}

/// Accepts findings of a rule that match everything given here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Suppression {
    /// The rule.
    pub rule: Rule,
    /// A part of the id of the element.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_id: Option<String>,
    /// The accessible name of the node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The painted text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Why the finding is accepted. A suppression with a blank reason accepts nothing, and can't be
    /// read from JSON.
    #[serde(deserialize_with = "read_reason")]
    pub reason: String,
}

fn read_reason<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let reason = String::deserialize(deserializer)?;
    if reason.trim().is_empty() {
        return Err(D::Error::custom("a suppression needs a reason"));
    }
    Ok(reason)
}

impl Suppression {
    pub(super) fn matches(&self, finding: &Finding) -> bool {
        let node = finding.node.as_ref();
        !self.reason.trim().is_empty()
            && self.rule == finding.rule
            && self.element_id.as_deref().is_none_or(|part| {
                node.and_then(|node| node.element_id.as_deref())
                    .is_some_and(|id| id.contains(part))
            })
            && (self.name.is_none() || self.name == node.and_then(|node| node.name.clone()))
            && (self.text.is_none() || self.text == finding.text)
    }
}
