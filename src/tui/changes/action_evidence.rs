//! Read-only operation/state associations beside the current public action.
use super::{PublicSource, experience::Experience};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn summarize<'a>(
    source: &PublicSource,
    action: &str,
    memories: impl IntoIterator<Item = &'a Experience>,
    current: &BTreeMap<String, PublicSource>,
) -> Vec<String> {
    let role = source
        .facts
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut targets: BTreeMap<(String, String, String), BTreeSet<(bool, bool)>> = BTreeMap::new();
    for memory in memories {
        for o in &memory.observations {
            if o.evidence_kind != "single_action_readback"
                || o.recorded_actions != 1
                || o.actions.len() != 1
            {
                continue;
            }
            let a = &o.actions[0];
            if a.label != source.label || a.role != role || a.action != action {
                continue;
            }
            for d in &o.changes {
                if matches!(d.field.as_str(), "checked_state" | "showing_state") {
                    targets
                        .entry((d.label.clone(), d.role.clone(), d.field.clone()))
                        .or_default()
                        .insert((d.before, d.after));
                }
            }
        }
    }
    let mut lines = vec![];
    for ((label, role, field), directions) in targets {
        if !directions.iter().any(|(a, b)| a != b) {
            continue;
        }
        let matches: Vec<_> = current
            .values()
            .filter(|s| {
                s.label == label && s.facts.get("role").and_then(Value::as_str) == Some(&role)
            })
            .collect();
        let value = if matches.len() == 1 {
            matches[0]
                .facts
                .get(&field)
                .filter(|v| v["status"] == "known")
                .and_then(|v| v["value"].as_bool())
        } else {
            None
        };
        let values = directions
            .iter()
            .map(|(a, b)| format!("{a} -> {b}"))
            .collect::<Vec<_>>()
            .join("; ");
        lines.push(format!(
            "Observed {role}.{field}: {values}; current={}",
            value
                .map(|v| v.to_string())
                .unwrap_or_else(|| "unknown".into())
        ));
        lines.push(
            if directions.contains(&(false, true)) && directions.contains(&(true, false)) {
                "Both switching directions observed; not a guaranteed toggle.".into()
            } else {
                "One observed direction; reverse effect unverified.".into()
            },
        );
        lines.push(format!("Historical same-name/role operation; target {label}; single-operation readback. Not a promised effect; conditions may differ."));
        lines.push(format!("If the current outcome differs, inspect history/background with find_relations role:{role} {}:false (or true).", if field == "showing_state" {"showing"} else {"checked"}));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn direction_is_evidence_not_widget_type_and_multi_action_is_excluded() {
        let source = PublicSource {
            label: "Control".into(),
            facts: BTreeMap::from([("role".into(), json!("MenuItem"))]),
            operations: vec![],
        };
        let record = |before, after, kind, count| json!({"evidence_kind":kind,"recorded_actions":count,"actions":[{"label":"Control","role":"MenuItem","action":"Press","delivery":"accepted"}],"changes":[{"label":"Panel","role":"Dialog","field":"showing_state","before":before,"after":after}]});
        let mut wire = serde_json::to_value(Experience::default()).unwrap();
        wire["observations"] = json!([
            record(true, false, "single_action_readback", 1),
            record(false, true, "historical_interval", 2)
        ]);
        let memory = Experience::parse(wire.clone()).unwrap();
        let text = summarize(&source, "Press", [&memory], &BTreeMap::new()).join("\n");
        assert!(
            text.contains("true -> false")
                && text.contains("reverse effect unverified")
                && text.contains("current=unknown")
        );
        assert!(!text.contains("false -> true"));
        assert!(summarize(&source, "Toggle", [&memory], &BTreeMap::new()).is_empty());
        wire["observations"][1] = record(false, true, "single_action_readback", 1);
        let memory = Experience::parse(wire).unwrap();
        assert!(
            summarize(&source, "Press", [&memory], &BTreeMap::new())
                .join("\n")
                .contains("Both switching directions observed")
        );
    }
}
