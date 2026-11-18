//! Portable, read-only observations. No locators, tickets, text payloads or
//! executable IDs cross a session boundary. Similarity never grants authority.
use super::PublicSource;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NamedAction {
    pub label: String,
    pub role: String,
    pub action: String,
    pub delivery: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StateChange {
    pub label: String,
    pub role: String,
    pub field: String,
    pub before: bool,
    pub after: bool,
}
/// Last public observation before the recorded action, not a causal precondition.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SettingContext {
    pub label: String,
    pub role: String,
    pub checked: bool,
    pub observed_at: u64,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Observation {
    #[serde(default = "historical_kind")]
    pub evidence_kind: String,
    #[serde(default)]
    pub settings_context: Vec<SettingContext>,
    pub actions: Vec<NamedAction>,
    pub changes: Vec<StateChange>,
    pub recorded_actions: usize,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Discovery {
    pub entrance: NamedAction,
    pub controls: Vec<String>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Experience {
    pub version: String,
    pub observations: Vec<Observation>,
    pub discoveries: Vec<Discovery>,
}
fn historical_kind() -> String {
    "historical_interval".into()
}
impl Default for Experience {
    fn default() -> Self {
        Self {
            version: "gui2tui.read-only-experience.v8".into(),
            observations: vec![],
            discoveries: vec![],
        }
    }
}
impl Experience {
    pub(super) fn parse(value: Value) -> Result<Self, String> {
        if value.to_string().len() > 16 * 1024 * 1024 {
            return Err("Experience exceeds 16 MiB; no partial import".into());
        }
        let result: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        if !matches!(
            result.version.as_str(),
            "gui2tui.read-only-experience.v1"
                | "gui2tui.read-only-experience.v2"
                | "gui2tui.read-only-experience.v3"
                | "gui2tui.read-only-experience.v4"
                | "gui2tui.read-only-experience.v5"
                | "gui2tui.read-only-experience.v6"
                | "gui2tui.read-only-experience.v7"
                | "gui2tui.read-only-experience.v8"
        ) {
            return Err("Unsupported experience version".into());
        }
        for o in &result.observations {
            for c in &o.settings_context {
                if c.label.len() > 4096
                    || !matches!(
                        c.role.as_str(),
                        "CheckBox" | "RadioButton" | "ToggleButton" | "MenuItem"
                    )
                {
                    return Err("Invalid public settings context".into());
                }
            }
            if !matches!(
                o.evidence_kind.as_str(),
                "historical_interval" | "single_action_readback"
            ) || (o.evidence_kind == "single_action_readback"
                && (o.recorded_actions != 1 || o.actions.len() != 1))
            {
                return Err("Invalid readback evidence kind or action count".into());
            }
            for a in &o.actions {
                if !valid_action(a) {
                    return Err("Invalid historical action".into());
                }
            }
            for d in &o.changes {
                if !matches!(d.field.as_str(), "checked_state" | "showing_state")
                    || d.label.len() > 4096
                    || d.role.len() > 128
                {
                    return Err("Invalid historical state field".into());
                }
            }
        }
        for d in &result.discoveries {
            if !valid_action(&d.entrance) || d.controls.iter().any(|s| s.len() > 4096) {
                return Err("Invalid discovery".into());
            }
        }
        Ok(result)
    }
    /// Exact record deduplication only; differing conditions/directions survive.
    pub(super) fn merge(&mut self, other: Self) {
        fn append<T: Serialize>(into: &mut Vec<T>, from: Vec<T>) {
            let mut seen: std::collections::BTreeSet<_> = into
                .iter()
                .map(|v| serde_json::to_string(v).unwrap())
                .collect();
            for value in from {
                if seen.insert(serde_json::to_string(&value).unwrap()) {
                    into.push(value);
                }
            }
        }
        self.version = "gui2tui.read-only-experience.v8".into();
        append(&mut self.observations, other.observations);
        append(&mut self.discoveries, other.discoveries);
        // Progress is owned by the live explorer, never merged as effect evidence.
    }
    pub(super) fn summary(&self) -> Value {
        json!({"observations":self.observations.len(),"discoveries":self.discoveries.len(),"execution_authority":false,"current_state_claim":false,"origin":"prior exploration; environment reset; historical conditions may differ"})
    }
    pub(super) fn query(
        &self,
        current: &BTreeMap<String, PublicSource>,
        query: &str,
        exact: bool,
    ) -> (Vec<String>, Vec<Value>) {
        use crate::transcompile::command::matches_public_text as matches;
        let public_action = |a: &NamedAction| {
            current.values().any(|s| {
                s.facts.get("role").and_then(Value::as_str) == Some(a.role.as_str())
                    && s.operations
                        .iter()
                        .any(|op| op == &format!("{} — {}", a.label, a.action))
            })
        };
        let public_target = |d: &StateChange| {
            current.values().any(|s| {
                s.label == d.label
                    && s.facts.get("role").and_then(Value::as_str) == Some(d.role.as_str())
            })
        };
        let mut lines = vec![];
        let mut candidates = vec![];
        let mut observations: Vec<_> = self
            .observations
            .iter()
            .enumerate()
            .map(|(index, o)| {
                let changes: Vec<_> = o
                    .changes
                    .iter()
                    .filter(|d| {
                        public_target(d)
                            && (matches(&d.label, query, exact) || matches(&d.role, query, exact))
                    })
                    .collect();
                (index, o, changes)
            })
            .filter(|(_, _, changes)| !changes.is_empty())
            .collect();
        // Stable partition, not filtering: all intervals retain original IDs.
        observations.sort_by_key(|(_, o, changes)| {
            (
                !changes.iter().any(|d| d.before != d.after),
                o.evidence_kind != "single_action_readback",
            )
        });
        let mut section = None;
        for (index, o, changes) in observations {
            let actions: Vec<_> = o.actions.iter().filter(|a| public_action(a)).collect();
            if actions.is_empty() {
                continue;
            }
            let changed = changes.iter().any(|d| d.before != d.after);
            if section != Some(changed) {
                lines.push(
                    if changed {
                        "Observed state changes · associated operations first"
                    } else {
                        "Unchanged observations · retained, not evidence of an effect"
                    }
                    .into(),
                );
                section = Some(changed);
            }
            lines.push(format!("Prior p{index}: {} recorded actions; temporal association, not proven cause; historical context reset",o.recorded_actions));
            lines.push(format!("  Evidence: {} · not causality; unchanged means no change observed in this readback", o.evidence_kind));
            for d in &changes {
                lines.push(format!(
                    "  {} · {}: {} → {} (historical)",
                    d.label, d.field, d.before, d.after
                ));
            }
            let evidence: Vec<_> = changes
                .iter()
                .map(|d| json!({"label":d.label,"field":d.field,"before":d.before,"after":d.after}))
                .collect();
            for a in actions {
                lines.push(format!(
                    "  Associated: {} — {} · delivery {}",
                    a.label, a.action, a.delivery
                ));
                candidates.push(json!({"label":a.label,"action":a.action,"link_kind":"recorded_action","attempts":0,"prior_experience":true,"execution_authority":false,
                    "observed_state_change":changed,"target_observations":evidence,"interval":format!("p{index}"),"interval_action_count":o.recorded_actions,"causality":"unconfirmed","evidence_kind":o.evidence_kind}));
            }
            let target_role = changes.first().map(|d| d.role.as_str()).unwrap_or("");
            lines.extend(super::effect_query::context_lines(o, self, current, target_role).0);
        }
        for d in &self.discoveries {
            let labels: Vec<_> = d
                .controls
                .iter()
                .filter(|label| matches(label, query, exact))
                .collect();
            if !labels.is_empty() && public_action(&d.entrance) {
                lines.push(format!("Prior discovery via {} — {}: {}. Historical labels only; inspect the current entrance, no automatic replay.",d.entrance.label,d.entrance.action,labels.iter().map(|s|s.as_str()).collect::<Vec<_>>().join("; ")));
            }
        }
        if !lines.is_empty() {
            lines.insert(0,"Prior exploration memory · new session: labels/roles match only; fresh bindings required. Historical conditions may differ after reset.".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        candidates.retain(|candidate| {
            seen.insert((
                candidate["label"].to_string(),
                candidate["action"].to_string(),
            ))
        });
        (lines, candidates)
    }
}
fn valid_action(a: &NamedAction) -> bool {
    a.label.len() <= 4096
        && a.role.len() <= 128
        && a.action.len() <= 256
        && matches!(a.delivery.as_str(), "accepted" | "unknown" | "rejected")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn merge_keeps_old_records_and_different_conditions_without_duplication() {
        let v = json!({"version":"gui2tui.read-only-experience.v2","discoveries":[],"observations":[{"actions":[{"label":"Open","role":"Link","action":"Press","delivery":"accepted"}],"changes":[{"label":"Result","role":"Dialog","field":"showing_state","before":false,"after":true}],"recorded_actions":1,"evidence_kind":"single_action_readback"}]});
        let old = Experience::parse(v.clone()).unwrap();
        let mut combined = Experience::default();
        combined.merge(old.clone());
        combined.merge(old);
        assert_eq!(combined.observations.len(), 1);
        let mut different = v;
        different["observations"][0]["changes"][0]["after"] = json!(false);
        combined.merge(Experience::parse(different).unwrap());
        assert_eq!(combined.observations.len(), 2);
        Experience::parse(serde_json::to_value(combined).unwrap()).unwrap();
    }
    #[test]
    fn actual_changes_precede_unchanged_without_losing_intervals_or_actions() {
        let observation = |before, after| Observation {
            evidence_kind: historical_kind(),
            settings_context: vec![],
            actions: vec![NamedAction {
                label: "Control".into(),
                role: "Button".into(),
                action: "Press".into(),
                delivery: "accepted".into(),
            }],
            changes: vec![StateChange {
                label: "Panel".into(),
                role: "StatusBar".into(),
                field: "showing_state".into(),
                before,
                after,
            }],
            recorded_actions: 3,
        };
        let e = Experience {
            observations: vec![
                observation(true, true),
                observation(true, false),
                observation(false, false),
            ],
            ..Experience::default()
        };
        let current = BTreeMap::from([
            (
                "control".into(),
                PublicSource {
                    label: "Control".into(),
                    facts: BTreeMap::from([("role".into(), json!("Button"))]),
                    operations: vec!["Control — Press".into()],
                },
            ),
            (
                "panel".into(),
                PublicSource {
                    label: "Panel".into(),
                    facts: BTreeMap::from([("role".into(), json!("StatusBar"))]),
                    operations: vec![],
                },
            ),
        ]);
        let (lines, candidates) = e.query(&current, "StatusBar", true);
        let text = lines.join("\n");
        assert!(text.find("Prior p1:").unwrap() < text.find("Prior p0:").unwrap());
        assert!(text.find("Prior p0:").unwrap() < text.find("Prior p2:").unwrap());
        assert_eq!(text.matches("Associated: Control — Press").count(), 3);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0]["observed_state_change"], true);
        assert_eq!(candidates[0]["interval_action_count"], 3);
        assert_eq!(candidates[0]["causality"], "unconfirmed");
    }
    #[test]
    fn legacy_archive_stays_historical_and_multiple_actions_cannot_claim_single_readback() {
        let record = json!({"actions":[],"changes":[],"recorded_actions":2});
        let mut archive = serde_json::to_value(Experience::default()).unwrap();
        archive["observations"] = json!([record]);
        assert_eq!(
            Experience::parse(archive.clone()).unwrap().observations[0].evidence_kind,
            "historical_interval"
        );
        archive["observations"][0]["evidence_kind"] = json!("single_action_readback");
        assert!(Experience::parse(archive).is_err());
    }
    #[test]
    fn rejects_authority_and_body_fields() {
        let mut v = serde_json::to_value(Experience::default()).unwrap();
        v["locator"] = json!("old");
        assert!(Experience::parse(v).is_err());
        let mut v = serde_json::to_value(Experience::default()).unwrap();
        v["observations"] = json!([{"actions":[],"changes":[{"label":"x","role":"Text","field":"text","before":true,"after":false}],"recorded_actions":0}]);
        assert!(Experience::parse(v).is_err());
    }
    #[test]
    fn missing_current_source_cannot_republish_experience() {
        let e = Experience {
            observations: vec![Observation {
                evidence_kind: historical_kind(),
                settings_context: vec![],
                actions: vec![NamedAction {
                    label: "Control".into(),
                    role: "Button".into(),
                    action: "Press".into(),
                    delivery: "accepted".into(),
                }],
                changes: vec![StateChange {
                    label: "Panel".into(),
                    role: "Sidebar".into(),
                    field: "showing_state".into(),
                    before: true,
                    after: false,
                }],
                recorded_actions: 1,
            }],
            ..Experience::default()
        };
        let (lines, candidates) = e.query(&BTreeMap::new(), "Sidebar", true);
        assert!(lines.is_empty() && candidates.is_empty());
    }
}
