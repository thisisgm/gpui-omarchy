use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{LintConfig, Suppression};
use crate::Rect;

/// Something a frame can get wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Rule {
    /// A control has no accessible name.
    UnnamedControl,
    /// A node takes focus or clicks although its role only presents something, or a control
    /// can't take the focus.
    FocusRoleMismatch,
    /// A control is too small to hit, and too close to another one.
    SmallTarget,
    /// An image has neither a name nor a description.
    UnnamedImage,
    /// The text on a control isn't part of its accessible name, so voice control can't find it.
    LabelInNameMismatch,
    /// Two controls beside each other have the same role, name and description.
    DuplicateSiblingName,
    /// A node refers to a node that isn't in the tree.
    DanglingControls,
    /// Something was painted, or placed, at a position that isn't a finite number.
    NonFiniteDraw,
    /// Something reacts to input but has no area.
    ZeroSizeInteractive,
    /// A line of text is cut through its glyphs from above or below.
    ClipSlice,
    /// Text or a control is cut off at a side, or clipped away.
    ClipViolation,
    /// Two controls beside each other cover each other.
    SiblingOverlap,
    /// An opaque rectangle is painted over by another one in the same place.
    RedundantOverdraw,
    /// Something moves when the pointer hovers a control.
    HoverLayoutShift,
    /// Text or an icon has too little contrast with what is behind it.
    LowContrast,
}

impl Rule {
    /// Every rule.
    pub const ALL: [Self; 15] = [
        Self::UnnamedControl,
        Self::FocusRoleMismatch,
        Self::SmallTarget,
        Self::UnnamedImage,
        Self::LabelInNameMismatch,
        Self::DuplicateSiblingName,
        Self::DanglingControls,
        Self::NonFiniteDraw,
        Self::ZeroSizeInteractive,
        Self::ClipSlice,
        Self::ClipViolation,
        Self::SiblingOverlap,
        Self::RedundantOverdraw,
        Self::HoverLayoutShift,
        Self::LowContrast,
    ];

    /// The rules of an accessibility audit.
    pub const ACCESSIBILITY: [Self; 8] = [
        Self::UnnamedControl,
        Self::FocusRoleMismatch,
        Self::SmallTarget,
        Self::UnnamedImage,
        Self::LabelInNameMismatch,
        Self::DuplicateSiblingName,
        Self::DanglingControls,
        Self::LowContrast,
    ];

    /// The WCAG 2.2 success criterion, of level A or AA, that a violation usually fails. For
    /// [`Self::LowContrast`] it is the one about text, and a finding about an icon has 1.4.11.
    pub fn wcag(self) -> Option<&'static str> {
        Some(match self {
            Self::UnnamedControl | Self::FocusRoleMismatch => "4.1.2",
            Self::SmallTarget => "2.5.8",
            Self::UnnamedImage => "1.1.1",
            Self::LabelInNameMismatch => "2.5.3",
            Self::DuplicateSiblingName => "2.4.6",
            Self::DanglingControls => "1.3.1",
            Self::LowContrast => "1.4.3",
            _ => return None,
        })
    }
}

/// How bad a finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Worth a look.
    Warning,
    /// Wrong. Makes a report fail.
    Error,
}

/// The accessibility node a finding is about.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs, reason = "the same as in `NodeSnapshot`")]
pub struct NodeRef {
    pub id: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub element_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// A violation of a rule.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Finding {
    /// The rule.
    pub rule: Rule,
    /// How bad it is.
    pub severity: Severity,
    /// The WCAG 2.2 success criterion it usually fails.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wcag: Option<&'static str>,
    /// What is wrong, in a sentence.
    pub message: String,
    /// The node it is about, or the smallest one around it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeRef>,
    /// The painted text it is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Where it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<Rect>,
    /// What was measured. The keys depend on the rule.
    pub details: Value,
}

/// A finding that a [`Suppression`] accepts.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SuppressedFinding {
    /// Why it is accepted.
    pub reason: String,
    /// The finding.
    pub finding: Finding,
}

/// A rule that was enabled but couldn't run.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SkippedRule {
    /// The rule.
    pub rule: Rule,
    /// What was missing.
    pub reason: String,
}

/// The outcome of checking a frame.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LintReport {
    /// Whether nothing with [`Severity::Error`] was found.
    pub passed: bool,
    /// The rules that ran.
    pub checked: Vec<Rule>,
    /// The enabled rules that couldn't run. They neither pass nor fail.
    pub skipped: Vec<SkippedRule>,
    /// What is wrong, errors first.
    pub findings: Vec<Finding>,
    /// What is wrong but accepted.
    pub suppressed: Vec<SuppressedFinding>,
    /// Suppressions of rules that ran and that accepted nothing. They can be deleted, unless they
    /// only lack a reason.
    pub unused_suppressions: Vec<Suppression>,
}

impl LintReport {
    pub(super) fn new(
        found: Vec<Finding>,
        checked: Vec<Rule>,
        skipped: Vec<SkippedRule>,
        config: &LintConfig,
    ) -> Self {
        let mut used = vec![false; config.suppressions.len()];
        let mut findings = Vec::new();
        let mut suppressed = Vec::new();
        for mut finding in found {
            if let Some(severity) = config.severity.get(&finding.rule) {
                finding.severity = *severity;
            }
            let accepted = config
                .suppressions
                .iter()
                .position(|suppression| suppression.matches(&finding));
            match accepted {
                Some(index) => {
                    used[index] = true;
                    suppressed.push(SuppressedFinding {
                        reason: config.suppressions[index].reason.clone(),
                        finding,
                    });
                }
                None => findings.push(finding),
            }
        }
        findings.sort_by_key(|finding| (std::cmp::Reverse(finding.severity), finding.rule));
        Self {
            passed: findings
                .iter()
                .all(|finding| finding.severity != Severity::Error),
            unused_suppressions: config
                .suppressions
                .iter()
                .zip(used)
                .filter(|(suppression, used)| !used && checked.contains(&suppression.rule))
                .map(|(suppression, _)| suppression.clone())
                .collect(),
            checked,
            skipped,
            findings,
            suppressed,
        }
    }

    /// The findings of one rule.
    pub fn of(&self, rule: Rule) -> impl Iterator<Item = &Finding> {
        self.findings
            .iter()
            .filter(move |finding| finding.rule == rule)
    }
}
