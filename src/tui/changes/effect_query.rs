//! Explicit read-only state-transition lookup; no natural-language GUI inference.
use super::{PublicSource, experience::Experience};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) struct EffectQuery {
    role: String,
    field: &'static str,
    desired: bool,
}
impl EffectQuery {
    pub(super) fn parse(query: &str) -> Option<Result<Self, String>> {
        if !query.trim().starts_with("role:") {
            return None;
        }
        let parts: Vec<_> = query.split_whitespace().collect();
        let invalid = || {
            "Effect query syntax: role:<public-role> showing:true|false OR checked:true|false; no label matching".to_owned()
        };
        if parts.len() != 2 || parts[0].len() <= 5 {
            return Some(Err(invalid()));
        }
        let Some((field, value)) = parts[1].split_once(':') else {
            return Some(Err(invalid()));
        };
        let field = match field {
            "showing" => "showing_state",
            "checked" => "checked_state",
            _ => return Some(Err(invalid())),
        };
        let desired = match value {
            "true" => true,
            "false" => false,
            _ => return Some(Err(invalid())),
        };
        Some(Ok(Self {
            role: parts[0][5..].into(),
            field,
            desired,
        }))
    }
    pub(super) fn search(
        &self,
        memory: &Experience,
        current: &BTreeMap<String, PublicSource>,
        origin: &str,
    ) -> (Vec<String>, Vec<Value>) {
        let mut records: Vec<_> = memory
            .observations
            .iter()
            .enumerate()
            .filter_map(|(i, o)| {
                let targets: Vec<_> = o
                    .changes
                    .iter()
                    .filter(|d| {
                        d.role.eq_ignore_ascii_case(&self.role)
                            && d.field == self.field
                            && d.before != d.after
                            && d.after == self.desired
                    })
                    .collect();
                (!targets.is_empty()).then_some((i, o, targets))
            })
            .collect();
        records.sort_by_key(|(_, o, _)| o.evidence_kind != "single_action_readback");
        let mut lines = Vec::new();
        let mut candidates = Vec::new();
        for (index, o, targets) in records {
            lines.push(format!("Observed desired transition · {origin} · record {index} · {} · {} recorded actions; not causality",o.evidence_kind,o.recorded_actions));
            for d in &targets {
                lines.push(format!(
                    "  Target {} [{}] · {}: {} → {} (historical)",
                    d.label, d.role, d.field, d.before, d.after
                ));
            }
            // Keep the effect and its operation adjacent, then show the historical
            // context. Context is observational, never an execution prerequisite.
            for action in &o.actions {
                let available = current.values().any(|s| {
                    s.facts.get("role").and_then(Value::as_str) == Some(action.role.as_str())
                        && s.operations
                            .iter()
                            .any(|op| op == &format!("{} — {}", action.label, action.action))
                });
                lines.push(format!("  Associated: {} — {} · delivery {} · {}",action.label,action.action,action.delivery,
                    if available { "currently discoverable; find_action before execution" } else { "historical only; not currently discoverable; change/return scope via CURRENT public operations, then find_action" }));
                candidates.push(json!({"label":action.label,"action":action.action,"link_kind":"recorded_action","attempts":0,"execution_authority":false,
                    "currently_discoverable":available,"evidence_kind":o.evidence_kind,"interval_action_count":o.recorded_actions,
                    "observed_state_change":true,"origin":origin,"causality":"unconfirmed",
                    "target_observations":targets.iter().map(|d|json!({"role":d.role,"label":d.label,"field":d.field,"before":d.before,"after":d.after})).collect::<Vec<_>>() }));
            }
            let (context_lines, _) = context_lines(o, memory, current, &self.role);
            lines.extend(context_lines);
        }
        (lines, candidates)
    }
}
pub(super) fn context_lines(
    observation: &super::experience::Observation,
    memory: &Experience,
    current: &BTreeMap<String, PublicSource>,
    target_role: &str,
) -> (Vec<String>, Vec<Value>) {
    if observation.settings_context.is_empty() {
        return (
            vec!["  Settings context: not recorded (unknown), not an unconditional effect.".into()],
            vec![],
        );
    }
    let normalize = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let target = normalize(target_role);
    let mut rows: Vec<_> = observation
        .settings_context
        .iter()
        .map(|c| {
            let matching: Vec<_> = current
                .values()
                .filter(|s| {
                    s.label == c.label
                        && s.facts.get("role").and_then(Value::as_str) == Some(c.role.as_str())
                })
                .collect();
            let value = if matching.len() == 1 {
                matching[0]
                    .facts
                    .get("checked_state")
                    .filter(|v| v["status"] == "known")
                    .and_then(|v| v["value"].as_bool())
            } else {
                None
            };
            let comparison = match value {
                Some(v) if v == c.checked => "matches",
                Some(_) => "differs",
                None => "unknown (not uniquely readable in current scope)",
            };
            let relevant = !target.is_empty() && normalize(&c.label).contains(&target);
            (c, value, comparison, relevant)
        })
        .collect();
    // Ranking only. Every observed setting remains in the pageable view.
    rows.sort_by_key(|(_, value, comparison, relevant)| {
        (!*relevant, *comparison == "matches", value.is_none())
    });
    let mut lines = vec!["  Context before action: last-observed checked settings; incomplete, possibly stale; NOT proven prerequisites. Compare/re-read before assuming the same outcome.".into()];
    let mut values = vec![];
    for (c, value, comparison, _) in rows {
        lines.push(format!(
            "    {} [{}]: historical checked={} (observation {}); current checked={} · {}",
            c.label,
            c.role,
            c.checked,
            c.observed_at,
            value
                .map(|v| v.to_string())
                .unwrap_or_else(|| "unknown".into()),
            comparison
        ));
        if comparison != "matches" {
            lines.push(format!("      Inspect exact public control: find_action {:?}; do not infer absence from the viewport.",c.label));
            let mut seen = std::collections::BTreeSet::new();
            for d in &memory.discoveries {
                if d.controls.contains(&c.label)
                    && seen.insert((d.entrance.label.clone(), d.entrance.action.clone()))
                {
                    lines.push(format!("      Observed entry: {} — {}; historical route only, rediscover current entrance then exact control. Not an automatic replay.",d.entrance.label,d.entrance.action));
                }
            }
        }
        values.push(json!({"label":c.label,"role":c.role,"historical_checked":c.checked,"observed_at":c.observed_at,"current_checked":value,"comparison":comparison,"proven_prerequisite":false}));
    }
    (lines, values)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn context_compares_known_states_and_keeps_ambiguous_or_absent_unknown() {
        use super::super::experience::{Observation, SettingContext};
        let o = Observation {
            evidence_kind: "single_action_readback".into(),
            settings_context: vec![SettingContext {
                label: "Keep sidebar visible".into(),
                role: "CheckBox".into(),
                checked: false,
                observed_at: 7,
            }],
            actions: vec![],
            changes: vec![],
            recorded_actions: 1,
        };
        let m = Experience::default();
        let (lines, rows) = context_lines(&o, &m, &BTreeMap::new(), "Sidebar");
        assert!(rows[0]["current_checked"].is_null());
        assert!(lines.join("\n").contains("NOT proven prerequisites"));
        let source = PublicSource {
            label: "Keep sidebar visible".into(),
            facts: BTreeMap::from([
                ("role".into(), json!("CheckBox")),
                (
                    "checked_state".into(),
                    json!({"status":"known","value":true}),
                ),
            ]),
            operations: vec![],
        };
        let mut current = BTreeMap::from([("one".into(), source.clone())]);
        assert_eq!(
            context_lines(&o, &m, &current, "Sidebar").1[0]["comparison"],
            "differs"
        );
        current.insert("two".into(), source);
        assert!(context_lines(&o, &m, &current, "Sidebar").1[0]["current_checked"].is_null());
        let mut old = serde_json::to_value(&o).unwrap();
        old.as_object_mut().unwrap().remove("settings_context");
        let old: Observation = serde_json::from_value(old).unwrap();
        assert!(context_lines(&old, &m, &current, "Sidebar").0[0].contains("not recorded"));
    }
    #[test]
    fn role_and_desired_value_exclude_similar_names_unchanged_and_reverse_edges() {
        let mut memory = serde_json::to_value(Experience::default()).unwrap();
        let record = |role: &str, before: bool, after: bool| json!({"actions":[{"label":"Control","role":"MenuItem","action":"Press","delivery":"accepted"}],"changes":[{"label":"Always show status bar","role":role,"field":"showing_state","before":before,"after":after}],"recorded_actions":1,"evidence_kind":"single_action_readback"});
        memory["observations"] = json!([
            record("CheckBox", true, false),
            record("StatusBar", false, true),
            record("StatusBar", true, true),
            record("StatusBar", true, false)
        ]);
        let memory = Experience::parse(memory).unwrap();
        let q = EffectQuery::parse("role:StatusBar showing:false")
            .unwrap()
            .unwrap();
        let (lines, candidates) = q.search(&memory, &BTreeMap::new(), "prior scope not recorded");
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0]["currently_discoverable"], false);
        assert_eq!(candidates[0]["execution_authority"], false);
        assert!(lines.join("\n").contains("historical only"));
        let current = BTreeMap::from([(
            "new identity".into(),
            PublicSource {
                label: "Control".into(),
                facts: BTreeMap::from([("role".into(), json!("MenuItem"))]),
                operations: vec!["Control — Press".into()],
            },
        )]);
        let (_, candidates) = q.search(&memory, &current, "prior scope");
        assert_eq!(candidates[0]["currently_discoverable"], true);
        assert!(candidates[0].get("operation_id").is_none());
    }
    #[test]
    fn malformed_effect_query_never_falls_back_to_fuzzy_label_search() {
        assert!(EffectQuery::parse("Status Bar").is_none());
        for q in [
            "role:StatusBar showing:unknown",
            "role:StatusBar",
            "role: showing:false",
            "role:StatusBar showing:false extra",
        ] {
            assert!(EffectQuery::parse(q).unwrap().is_err());
        }
    }
}
