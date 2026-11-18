//! Deterministic session-local observation graph. Temporal edges are not causes.
use super::{PublicSource, display_fact};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::experience::SettingContext;

type Sources = BTreeMap<String, PublicSource>;
#[derive(Default)]
pub(super) struct ObservationGraph {
    view_roots: BTreeMap<String, usize>,
    settings: BTreeMap<String, SettingContext>,
    settings_blocked: bool,
    transitions: Vec<ViewTransition>,
    last_scope: Option<String>,
    actions_at_observation: usize,
    views: BTreeMap<String, Region>,
    current_scope: Option<String>,
    parents: BTreeMap<usize, usize>,
    objects: BTreeMap<String, usize>,
    actions: Vec<Action>,
    baselines: BTreeMap<String, (u64, usize, Sources)>,
    intervals: Vec<Interval>,
    last_observed: Option<(String, u64, usize, Sources)>,
    pending_readback: Option<(usize, String, u64, Sources)>,
    // Only public action labels, never text values or state, for rediscovery.
    discovered: BTreeMap<String, BTreeMap<String, BTreeSet<String>>>,
}
struct ViewTransition {
    from: String,
    to: String,
    observation: u64,
    actions: Vec<usize>,
}
struct Region {
    label: String,
    objects: Vec<usize>,
    children: Vec<Region>,
}
struct Action {
    settings_context: Vec<SettingContext>,
    object: usize,
    name: String,
    delivery: &'static str,
    finished: bool,
}
struct Delta {
    object: usize,
    field: String,
    before: Value,
    after: Value,
}
struct Interval {
    evidence_kind: &'static str,
    before: u64,
    after: u64,
    actions: Vec<usize>,
    deltas: Vec<Delta>,
}
impl ObservationGraph {
    pub(super) fn hierarchy(
        &mut self,
        scope: &str,
        document: &crate::transcompile::document::TuiDocument,
        sources: &Sources,
    ) {
        use crate::transcompile::SemanticRegion;
        // Conservatively retire discovery terms when the visible document has
        // a protected boundary. Never use history to recover redacted names.
        if document
            .nodes
            .values()
            .any(|node| node.text_input_kind == Some(crate::semantic::TextInputKind::Password))
        {
            self.discovered.clear();
            self.settings.clear();
            self.settings_blocked = true;
            for action in &mut self.actions {
                action.settings_context.clear();
            }
        }
        fn region(
            g: &mut ObservationGraph,
            r: &SemanticRegion,
            doc: &crate::transcompile::document::TuiDocument,
            sources: &Sources,
        ) -> Region {
            let objects: Vec<_> = r
                .source_nodes
                .iter()
                .filter_map(|id| doc.nodes.get(id))
                .filter_map(|n| {
                    let key = n.backend_locator.encode();
                    sources.contains_key(&key).then(|| g.object(&key))
                })
                .collect();
            let label = if !objects.is_empty() && objects.len() == r.source_nodes.len() {
                r.label.clone().unwrap_or_else(|| r.kind.to_string())
            } else {
                r.kind.to_string()
            };
            Region {
                label,
                objects,
                children: r
                    .children
                    .iter()
                    .map(|r| region(g, r, doc, sources))
                    .collect(),
            }
        }
        let hierarchy = region(self, &document.regions.root, document, sources);
        if let Some(root) = document.nodes.get(&document.readable_scope.0) {
            let key = root.backend_locator.encode();
            if sources.contains_key(&key) {
                let id = self.object(&key);
                self.view_roots.insert(scope.into(), id);
            }
        }
        for (key, source) in sources {
            if !matches!(
                source.facts.get("role").and_then(Value::as_str),
                Some("Button" | "CheckBox" | "RadioButton" | "ToggleButton" | "MenuItem" | "Tab")
            ) {
                continue;
            }
            let mut groups = BTreeSet::new();
            let mut at = document
                .nodes
                .values()
                .find(|n| n.backend_locator.encode() == *key)
                .and_then(|n| n.parent);
            let mut seen = BTreeSet::new();
            while let Some(id) = at {
                if !seen.insert(id) {
                    break;
                }
                let Some(node) = document.nodes.get(&id) else {
                    break;
                };
                if let Some(parent) = sources.get(&node.backend_locator.encode()) {
                    if matches!(
                        parent.facts.get("role").and_then(Value::as_str),
                        Some("Container" | "Tab")
                    ) {
                        if let Some(name) = node.name.as_ref().filter(|s| !s.is_empty()) {
                            groups.insert(name.clone());
                        }
                    }
                }
                at = node.parent;
            }
            for operation in &source.operations {
                if let Some((label, _)) = operation.split_once(" — ") {
                    self.discovered
                        .entry(scope.into())
                        .or_default()
                        .entry(label.into())
                        .or_default()
                        .extend(groups.iter().cloned());
                }
            }
        }
        self.views.insert(scope.into(), hierarchy);
        self.current_scope = Some(scope.into());
        self.parents.clear();
        for (id, node) in &document.nodes {
            let key = node.backend_locator.encode();
            if !sources.contains_key(&key) {
                continue;
            }
            let object = self.object(&key);
            if let Some(parent) = node.parent.and_then(|p| document.nodes.get(&p)) {
                let key = parent.backend_locator.encode();
                if sources.contains_key(&key) {
                    let parent = self.object(&key);
                    self.parents.insert(object, parent);
                }
            }
            let _ = id;
        }
    }
    fn paths(&self) -> BTreeMap<usize, Vec<String>> {
        fn visit(region: &Region, path: &[String], paths: &mut BTreeMap<usize, Vec<String>>) {
            let mut path = path.to_vec();
            path.push(region.label.clone());
            for id in &region.objects {
                paths.insert(*id, path.clone());
            }
            for child in &region.children {
                visit(child, &path, paths);
            }
        }
        let mut paths = BTreeMap::new();
        if let Some(view) = self.current_scope.as_ref().and_then(|s| self.views.get(s)) {
            visit(view, &[], &mut paths);
        }
        // Sources not promoted to a region retain their exact public ancestry.
        for id in self.objects.values() {
            if paths.contains_key(id) {
                continue;
            }
            let mut at = *id;
            let mut seen = BTreeSet::new();
            while let Some(parent) = self.parents.get(&at) {
                if !seen.insert(at) {
                    break;
                }
                if let Some(path) = paths.get(parent).cloned() {
                    paths.insert(*id, path);
                    break;
                }
                at = *parent;
            }
        }
        paths
    }
    pub(super) fn portable(&self, current: &Sources) -> super::experience::Experience {
        use super::experience::{Discovery, Experience, NamedAction, Observation, StateChange};
        let public: BTreeMap<_, _> = self
            .objects
            .iter()
            .filter_map(|(key, id)| current.get(key).map(|s| (*id, s)))
            .collect();
        let named = |a: &Action| -> Option<NamedAction> {
            let source = public.get(&a.object)?;
            let role = source.facts.get("role")?.as_str()?;
            Some(NamedAction {
                label: source.label.clone(),
                role: role.into(),
                action: a.name.clone(),
                delivery: a.delivery.into(),
            })
        };
        let mut archive = Experience::default();
        for interval in &self.intervals {
            let actions: Vec<_> = interval
                .actions
                .iter()
                .filter_map(|id| named(&self.actions[*id]))
                .collect();
            let changes: Vec<_> = interval
                .deltas
                .iter()
                .filter_map(|d| {
                    if !matches!(d.field.as_str(), "checked_state" | "showing_state")
                        || d.before["status"] != "known"
                        || d.after["status"] != "known"
                    {
                        return None;
                    }
                    let source = public.get(&d.object)?;
                    Some(StateChange {
                        label: source.label.clone(),
                        role: source.facts.get("role")?.as_str()?.into(),
                        field: d.field.clone(),
                        before: d.before["value"].as_bool()?,
                        after: d.after["value"].as_bool()?,
                    })
                })
                .collect();
            if !actions.is_empty() && !changes.is_empty() {
                archive.observations.push(Observation {
                    settings_context: interval
                        .actions
                        .first()
                        .map(|id| self.actions[*id].settings_context.clone())
                        .unwrap_or_default(),
                    actions,
                    changes,
                    recorded_actions: interval.actions.len(),
                    evidence_kind: interval.evidence_kind.into(),
                });
            }
        }
        for transition in &self.transitions {
            if let Some(controls) = self.discovered.get(&transition.to) {
                for id in &transition.actions {
                    if let Some(entrance) = named(&self.actions[*id]) {
                        archive.discoveries.push(Discovery {
                            entrance,
                            controls: controls.keys().cloned().collect(),
                        });
                    }
                }
            }
        }
        archive
    }
    pub(super) fn summary(&self) -> Value {
        json!({"version":"gui2tui.relation-memory.v1","storage":"local_session","query_action":"find_relations","views":self.views.len(),"objects":self.objects.len(),"actions":self.actions.len(),"scope_transitions":self.transitions.len(),"intervals":self.intervals.len(),"execution_authority":false})
    }
    pub(super) fn current_attempts(&self, current: &Sources, label: &str, name: &str) -> usize {
        let operation = format!("{label} — {name}");
        let objects: BTreeSet<_> = current
            .iter()
            .filter(|(_, source)| source.operations.contains(&operation))
            .filter_map(|(key, _)| self.objects.get(key).copied())
            .collect();
        self.actions
            .iter()
            .filter(|a| a.name == name && objects.contains(&a.object))
            .count()
    }
    pub(super) fn query_lines(&self, current: &Sources, query: &str, exact: bool) -> Vec<String> {
        self.query(current, query, exact).0
    }
    pub(super) fn query_candidates(
        &self,
        current: &Sources,
        query: &str,
        exact: bool,
    ) -> Vec<Value> {
        self.query(current, query, exact).1
    }
    fn query(&self, current: &Sources, query: &str, exact: bool) -> (Vec<String>, Vec<Value>) {
        let mut candidates = Vec::new();
        use crate::transcompile::command::matches_public_text;
        let public: BTreeMap<usize, &PublicSource> = self
            .objects
            .iter()
            .filter_map(|(key, id)| current.get(key).map(|s| (*id, s)))
            .collect();
        let paths = self.paths();
        let matched: BTreeSet<_> = public
            .iter()
            .filter(|(id, s)| {
                matches_public_text(&s.label, query, exact)
                    || s.operations.iter().any(|op| {
                        matches_public_text(
                            op.split_once(" — ").map_or(op.as_str(), |v| v.0),
                            query,
                            exact,
                        )
                    })
                    || s.facts
                        .get("role")
                        .and_then(Value::as_str)
                        .is_some_and(|r| matches_public_text(r, query, exact))
                    || (!exact
                        && paths.get(id).is_some_and(|p| {
                            p.iter().any(|v| matches_public_text(v, query, false))
                        }))
            })
            .map(|(id, _)| *id)
            .collect();
        let mut relevant: Vec<_> = self
            .intervals
            .iter()
            .enumerate()
            .filter(|(_, i)| {
                i.deltas.iter().any(|d| matched.contains(&d.object))
                    || i.actions
                        .iter()
                        .any(|a| matched.contains(&self.actions[*a].object))
            })
            .collect();
        // Reverse iteration below yields actual matched-target changes first,
        // then unchanged records; every interval remains in the detail view.
        relevant.sort_by_key(|(_, i)| {
            (
                i.deltas
                    .iter()
                    .any(|d| matched.contains(&d.object) && d.before != d.after),
                i.evidence_kind == "single_action_readback",
            )
        });
        let mut lines=vec![format!("Relations: {query} · {} current matches · {} observation intervals",matched.len(),relevant.len()),
            "Scope: current public names/roles/TUI regions + session history. No match ≠ no capability.".into(),
            "Coverage: matching session records only; unobserved/AX-unexposed relations unknown. Scroll for all recorded details; protected/missing details withheld.".into(),
            "Inspect related candidates first, not exclusively. Other paths remain: open_actions / Human F3 browses all current public operations.".into()];
        // A target-centred index of temporal links, shared by Human F8 and Agent.
        // Never infer an effect or promote historical IDs to execution authority.
        for target in &matched {
            let source = public[target];
            lines.push(format!("Target: {}", source.label));
            for field in ["checked_state", "showing_state"] {
                if let Some(value) = source.facts.get(field).filter(|v| v["status"] == "known") {
                    lines.push(format!("  Current {field}={}", display_fact(Some(value))));
                }
            }
            let mut listed = BTreeSet::new();
            let interval_count = relevant
                .iter()
                .filter(|(_, i)| i.deltas.iter().any(|d| d.object == *target))
                .count();
            lines.push(format!("  Recorded target intervals: {interval_count}; candidate index deduplicates operations, full interval details below retain every recorded link."));
            for (interval_id, interval) in relevant.iter().rev() {
                let target_deltas: Vec<_> = interval
                    .deltas
                    .iter()
                    .filter(|d| d.object == *target)
                    .collect();
                if target_deltas.is_empty() {
                    continue;
                }
                let linked: BTreeSet<_> = interval
                    .deltas
                    .iter()
                    .filter(|d| d.object != *target && d.before != d.after)
                    .map(|d| d.object)
                    .chain(
                        interval
                            .actions
                            .iter()
                            .map(|a| self.actions[*a].object)
                            .filter(|id| id != target),
                    )
                    .collect();
                for object in linked {
                    let Some(candidate) = public.get(&object) else {
                        continue;
                    };
                    for operation in &candidate.operations {
                        if !listed.insert((object, operation)) {
                            continue;
                        }
                        let name = operation
                            .rsplit_once(" — ")
                            .map_or(operation.as_str(), |v| v.1);
                        let attempts: Vec<_> = self
                            .actions
                            .iter()
                            .enumerate()
                            .filter(|(_, a)| a.object == object && a.name == name)
                            .collect();
                        let (label, action) = operation
                            .rsplit_once(" — ")
                            .unwrap_or((candidate.label.as_str(), operation.as_str()));
                        let acted = interval.actions.iter().any(|a| {
                            self.actions[*a].object == object && self.actions[*a].name == name
                        });
                        let link_kind = if acted {
                            "recorded_action"
                        } else {
                            "co_observed_operation"
                        };
                        candidates.push(json!({"label":label,"action":action,"link_kind":link_kind,"attempts":attempts.len(),"execution_authority":false,"observed_state_change":target_deltas.iter().any(|d| d.before != d.after),"evidence_kind":interval.evidence_kind,"interval_action_count":interval.actions.len()}));
                        lines.push(format!("  Related operation candidate: {operation}"));
                        lines.push(format!(
                            "    Interval evidence: {} · {} recorded actions; no causal claim",
                            interval.evidence_kind,
                            interval.actions.len()
                        ));
                        lines.push(format!("    Link: {} in target interval i{interval_id} ({}→{}); observation, not proven cause", if acted { "recorded action" } else { "co-observed source operation" }, interval.before, interval.after));
                        for delta in interval
                            .deltas
                            .iter()
                            .filter(|d| d.object == object && d.before != d.after)
                        {
                            lines.push(format!(
                                "    Source {}: {} → {}",
                                delta.field,
                                display_fact(Some(&delta.before)),
                                display_fact(Some(&delta.after))
                            ));
                        }
                        if attempts.is_empty() {
                            lines.push(
                                "    Attempts: none recorded in this session; not yet tried here"
                                    .into(),
                            );
                        } else {
                            lines.push(format!("    Attempts: {} recorded in this session; not permission to repeat", attempts.len()));
                            for (id, action) in attempts {
                                lines.push(format!(
                                    "      a{id}: delivery {} (not task completion)",
                                    action.delivery
                                ));
                                for observed in
                                    self.intervals.iter().filter(|i| i.actions.contains(&id))
                                {
                                    for d in observed.deltas.iter().filter(|d| d.object == *target)
                                    {
                                        lines.push(format!(
                                            "      Target observed {}: {} → {} ({}→{}; not causal)",
                                            d.field,
                                            display_fact(Some(&d.before)),
                                            display_fact(Some(&d.after)),
                                            observed.before,
                                            observed.after
                                        ));
                                    }
                                }
                            }
                        }
                        for d in &target_deltas {
                            lines.push(format!(
                                "    Target in linked interval {}: {} → {}",
                                d.field,
                                display_fact(Some(&d.before)),
                                display_fact(Some(&d.after))
                            ));
                        }
                    }
                }
            }
        }
        lines.push("Inspect candidates with find_action / Human F3 using their public labels; only fresh current bindings execute. No link proves an effect or exhausts other routes.".into());
        // Historical UI labels and public group context are explicitly stale;
        // never republish old values, state or executable identifiers.
        for (scope, labels) in &self.discovered {
            if !labels
                .keys()
                .any(|label| matches_public_text(label, query, exact))
            {
                continue;
            }
            let mut pending = vec![scope.as_str()];
            let mut visited = BTreeSet::new();
            let mut entrances = BTreeSet::new();
            while let Some(destination) = pending.pop() {
                if !visited.insert(destination) {
                    continue;
                }
                for transition in self.transitions.iter().filter(|t| t.to == destination) {
                    for action in &transition.actions {
                        let action = &self.actions[*action];
                        if let Some(source) = public.get(&action.object) {
                            entrances.extend(source.operations.iter().cloned());
                        }
                    }
                    pending.push(&transition.from);
                }
            }
            let same_scope = self.last_scope.as_ref() == Some(scope);
            if !entrances.is_empty() || same_scope {
                lines.push("Historical discovery: previously public control labels and ancestor groups; may be stale, not current state or effect.".into());
                for (label, groups) in labels
                    .iter()
                    .filter(|(label, _)| matches_public_text(label, query, exact))
                {
                    lines.push(format!("  Previously observed control: {label}"));
                    if !groups.is_empty() {
                        lines.push(format!(
                            "  Observed public ancestor groups: {}",
                            groups.iter().cloned().collect::<Vec<_>>().join(" / ")
                        ));
                    }
                }
                if same_scope {
                    lines.push("  Already in the recorded scope. A search on another page does not exhaust this scope; inspect current page controls and search after switching pages.".into());
                }
                for entrance in entrances {
                    lines.push(format!("  Historical entrance: {entrance} (rediscovery only; not a new/untried route or effect claim)."));
                }
                lines.push("  Use this entrance only to rediscover historical controls when useful; inspect other related candidates or browse all public actions too. Fresh bindings required; no automatic replay.".into());
            }
        }
        for id in &matched {
            let s = public[id];
            let path = paths
                .get(id)
                .map(|p| p.join(" / "))
                .unwrap_or_else(|| "public source (ungrouped)".into());
            lines.push(format!("Match o{id}: {} · {path}", s.label));
            for field in ["checked_state", "showing_state"] {
                if let Some(value) = s.facts.get(field).filter(|v| v["status"] == "known") {
                    lines.push(format!("  Current {field}={}", display_fact(Some(value))));
                }
            }
        }
        for (id, action) in self
            .actions
            .iter()
            .enumerate()
            .filter(|(_, a)| matched.contains(&a.object))
            .rev()
        {
            let source = public[&action.object];
            lines.push(format!(
                "Attempt a{id}: o{} {} / {} · delivery {} (not effect confirmation)",
                action.object, source.label, action.name, action.delivery
            ));
        }
        for transition in self.transitions.iter().rev().filter(|t| {
            self.view_roots
                .get(&t.to)
                .is_some_and(|id| matched.contains(id))
                || t.actions
                    .iter()
                    .any(|a| matched.contains(&self.actions[*a].object))
        }) {
            let root = self.view_roots.get(&transition.to);
            let label = root
                .and_then(|id| public.get(id))
                .map(|s| s.label.as_str())
                .unwrap_or("not currently public");
            let origin = self
                .view_roots
                .get(&transition.from)
                .map(|id| format!("o{id}"))
                .unwrap_or_else(|| "unknown".into());
            lines.push(format!(
                "Scope transition @{}: {origin} → {} {label}; actions {:?} (observed, not causal)",
                transition.observation,
                root.map(|id| format!("o{id}"))
                    .unwrap_or_else(|| "unknown".into()),
                transition.actions
            ));
        }
        for (id, i) in relevant.into_iter().rev() {
            lines.push(format!(
                "Interval i{id}: observations {}→{} · {} (not causality)",
                i.before, i.after, i.evidence_kind
            ));
            for a in &i.actions {
                let action = &self.actions[*a];
                let source = public.get(&action.object);
                lines.push(format!(
                    "  During: a{a} · o{} {} / {} · {}",
                    action.object,
                    source
                        .map(|s| s.label.as_str())
                        .unwrap_or("not currently public"),
                    source.map(|_| action.name.as_str()).unwrap_or("withheld"),
                    action.delivery
                ));
            }
            for delta in &i.deltas {
                let Some(source) = public.get(&delta.object) else {
                    continue;
                };
                lines.push(format!(
                    "  {} o{} {} · {}: {} → {}",
                    if matched.contains(&delta.object) {
                        "Observed:"
                    } else {
                        "Co-observed:"
                    },
                    delta.object,
                    source.label,
                    delta.field,
                    display_fact(Some(&delta.before)),
                    display_fact(Some(&delta.after))
                ));
                // Current public capabilities are discovery material, never old IDs.
                for operation in &source.operations {
                    lines.push(format!("    Current public action: {operation}"));
                }
            }
            let withheld = i
                .deltas
                .iter()
                .filter(|d| !public.contains_key(&d.object))
                .count();
            if withheld > 0 {
                lines.push(format!("  {withheld} historical sources currently unavailable; details withheld (not deletion)."));
            }
        }
        (lines, candidates)
    }

    fn object(&mut self, locator: &str) -> usize {
        let next = self.objects.len();
        *self.objects.entry(locator.to_owned()).or_insert(next)
    }
    pub(super) fn begin(&mut self, locator: &str, name: &str) -> usize {
        let object = self.object(locator);
        let id = self.actions.len();
        self.pending_readback = self
            .last_observed
            .as_ref()
            .filter(|(_, _, count, _)| *count == id)
            .map(|(scope, serial, _, sources)| (id, scope.clone(), *serial, sources.clone()));
        self.actions.push(Action {
            settings_context: self.settings.values().cloned().collect(),
            object,
            name: name.into(),
            delivery: "unknown",
            finished: false,
        });
        id
    }
    pub(super) fn finish(&mut self, id: usize, delivery: &'static str) {
        if let Some(action) = self.actions.get_mut(id) {
            action.delivery = delivery;
            action.finished = true;
        }
    }
    pub(super) fn observe(&mut self, scope: &str, serial: u64, sources: &Sources) {
        // Snapshot only public checked controls. Absent sources remain last-observed
        // context; a present unknown reading invalidates the old known value.
        if !self.settings_blocked {
            for (key, source) in sources {
                self.settings.remove(key);
                let role = source
                    .facts
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !matches!(
                    role,
                    "CheckBox" | "RadioButton" | "ToggleButton" | "MenuItem"
                ) {
                    continue;
                }
                if let Some(v) = source
                    .facts
                    .get("checked_state")
                    .filter(|v| v["status"] == "known")
                    .and_then(|v| v["value"].as_bool())
                {
                    self.settings.insert(
                        key.clone(),
                        SettingContext {
                            label: source.label.clone(),
                            role: role.into(),
                            checked: v,
                            observed_at: serial,
                        },
                    );
                }
            }
        }
        let discovered = self.discovered.entry(scope.into()).or_default();
        for source in sources.values() {
            // Input fields can carry user text in their accessible names. They
            // are not retained as historical discovery terms.
            if !matches!(
                source.facts.get("role").and_then(Value::as_str),
                Some("Button" | "CheckBox" | "RadioButton" | "ToggleButton" | "MenuItem" | "Tab")
            ) {
                continue;
            }
            for operation in &source.operations {
                if let Some((label, _)) = operation.split_once(" — ") {
                    discovered.entry(label.into()).or_default();
                }
            }
        }
        if let Some(previous) = self.last_scope.as_ref().filter(|s| s.as_str() != scope) {
            self.transitions.push(ViewTransition {
                from: previous.clone(),
                to: scope.into(),
                observation: serial,
                actions: (self.actions_at_observation..self.actions.len()).collect(),
            });
        }
        self.last_scope = Some(scope.into());
        self.actions_at_observation = self.actions.len();
        for locator in sources.keys() {
            self.object(locator);
        }
        // A completed delivery plus the first following same-scope public observation.
        // No intervening operation or scope excursion may be called a single-action readback.
        if self
            .pending_readback
            .as_ref()
            .is_some_and(|(id, _, _, _)| self.actions[*id].finished)
        {
            let (id, old_scope, before, previous) = self.pending_readback.take().unwrap();
            if old_scope == scope && id + 1 == self.actions.len() {
                let deltas = self.compare(&previous, sources, true, Some(self.actions[id].object));
                self.intervals.push(Interval {
                    evidence_kind: "single_action_readback",
                    before,
                    after: serial,
                    actions: vec![id],
                    deltas,
                });
            }
        }
        if self
            .pending_readback
            .as_ref()
            .is_some_and(|(_, old_scope, _, _)| old_scope != scope)
        {
            self.pending_readback = None;
        }
        self.last_observed = Some((scope.into(), serial, self.actions.len(), sources.clone()));
        let Some((before, action_start, previous)) = self.baselines.get(scope).cloned() else {
            self.baselines
                .insert(scope.into(), (serial, self.actions.len(), sources.clone()));
            return;
        };
        let deltas = self.compare(&previous, sources, false, None);
        if !deltas.is_empty() {
            // Do not duplicate a span already represented by its single-action readback.
            let duplicate = self.intervals.last().is_some_and(|i| {
                i.evidence_kind == "single_action_readback"
                    && i.before == before
                    && i.after == serial
                    && i.actions == (action_start..self.actions.len()).collect::<Vec<_>>()
            });
            if !duplicate {
                self.intervals.push(Interval {
                    evidence_kind: "historical_interval",
                    before,
                    after: serial,
                    actions: (action_start..self.actions.len()).collect(),
                    deltas,
                });
            }
            self.baselines
                .insert(scope.into(), (serial, self.actions.len(), sources.clone()));
        }
        // Keep the baseline through unchanged reads: actions with delayed visible
        // changes must remain in the interval. No finite wait proves no effect.
    }
    fn compare(
        &self,
        previous: &Sources,
        sources: &Sources,
        include_unchanged: bool,
        target: Option<usize>,
    ) -> Vec<Delta> {
        let mut deltas = Vec::new();
        for (locator, source) in sources {
            let object = self.objects[locator];
            let old = previous.get(locator);
            if old.is_none() {
                deltas.push(Delta {
                    object,
                    field: "observed_in_scope".into(),
                    before: Value::Null,
                    after: json!(true),
                });
            }
            for field in [
                "checked_state",
                "showing_state",
                "partial",
                "text_fingerprint",
            ] {
                let a = old.and_then(|s| s.facts.get(field));
                let b = source.facts.get(field);
                if a != b && (field != "text_fingerprint" || a.is_some() && b.is_some()) {
                    deltas.push(Delta {
                        object,
                        field: field.into(),
                        before: a.cloned().unwrap_or(Value::Null),
                        after: b.cloned().unwrap_or(Value::Null),
                    });
                }
            }
            if old.is_some_and(|s| s.operations != source.operations) {
                deltas.push(Delta {
                    object,
                    field: "advertised_operations".into(),
                    before: json!(old.unwrap().operations),
                    after: json!(source.operations),
                });
            }
        }
        for locator in previous.keys().filter(|k| !sources.contains_key(*k)) {
            deltas.push(Delta {
                object: self.objects[locator],
                field: "observed_in_scope".into(),
                before: json!(true),
                after: Value::Null,
            });
        }
        if include_unchanged || !deltas.is_empty() {
            // Include unchanged known surfaces when an observation interval changes.
            for (locator, source) in sources {
                let object = self.objects[locator];
                if matches!(
                    source.facts.get("role").and_then(Value::as_str),
                    Some("StatusBar" | "Toolbar" | "Sidebar")
                ) && !deltas
                    .iter()
                    .any(|d| d.object == object && d.field == "showing_state")
                    && let Some(value) = source
                        .facts
                        .get("showing_state")
                        .filter(|v| v["status"] == "known")
                {
                    deltas.push(Delta {
                        object,
                        field: "showing_state".into(),
                        before: previous
                            .get(locator)
                            .and_then(|s| s.facts.get("showing_state"))
                            .cloned()
                            .unwrap_or(Value::Null),
                        after: value.clone(),
                    });
                }
            }
        }
        if include_unchanged {
            if let Some(target) = target {
                for (locator, source) in sources {
                    if self.objects[locator] != target {
                        continue;
                    }
                    for field in ["checked_state", "showing_state"] {
                        if deltas
                            .iter()
                            .any(|d| d.object == target && d.field == field)
                        {
                            continue;
                        }
                        if let Some(value) =
                            source.facts.get(field).filter(|v| v["status"] == "known")
                        {
                            deltas.push(Delta {
                                object: target,
                                field: field.into(),
                                before: previous
                                    .get(locator)
                                    .and_then(|s| s.facts.get(field))
                                    .cloned()
                                    .unwrap_or(Value::Null),
                                after: value.clone(),
                            });
                        }
                    }
                }
            }
        }
        deltas
    }
    #[cfg(test)]
    pub(super) fn export(&self, current: &Sources) -> Value {
        let public: BTreeMap<usize, &PublicSource> = self
            .objects
            .iter()
            .filter_map(|(k, id)| current.get(k).map(|s| (*id, s)))
            .collect();
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        let used: BTreeSet<_> = self
            .actions
            .iter()
            .map(|a| a.object)
            .chain(
                self.intervals
                    .iter()
                    .flat_map(|i| i.deltas.iter().map(|d| d.object)),
            )
            .collect();
        for id in used {
            nodes.push(json!({"id":format!("o{id}"),"kind":"object","label":public.get(&id).map(|s|&s.label),"currently_public":public.contains_key(&id)}));
        }
        for (id, action) in self.actions.iter().enumerate() {
            nodes.push(json!({"id":format!("a{id}"),"kind":"action","name":public.contains_key(&action.object).then_some(&action.name),"delivery":action.delivery}));
            edges.push(
                json!({"from":format!("a{id}"),"to":format!("o{}",action.object),"type":"target"}),
            );
        }
        for (id, interval) in self.intervals.iter().enumerate() {
            nodes.push(json!({"id":format!("i{id}"),"kind":"observation_interval","evidence_kind":interval.evidence_kind,"before":interval.before,"after":interval.after}));
            for action in &interval.actions {
                edges.push(
                    json!({"from":format!("a{action}"),"to":format!("i{id}"),"type":"during"}),
                );
            }
            for (index, delta) in interval.deltas.iter().enumerate() {
                let visible = public.contains_key(&delta.object);
                let d = format!("d{id}_{index}");
                nodes.push(json!({"id":d,"kind":"observation","field":delta.field,"before":visible.then_some(&delta.before),"after":visible.then_some(&delta.after),"currently_public":visible}));
                edges.push(json!({"from":format!("i{id}"),"to":d,"type":"observed"}));
                edges.push(json!({"from":d,"to":format!("o{}",delta.object),"type":"subject"}));
            }
        }
        json!({"version":"gui2tui.operation-observation-graph.v1","execution_authority":false,"causal_claim":false,"coverage":"public Action delivery; scoped AX checked/showing/partial/complete-text-fingerprint/advertised-operations; session-local",
            "nodes":nodes,"edges":edges})
    }
    #[cfg(test)]
    pub(super) fn lines(&self, current: &Sources, latest_only: bool) -> Vec<String> {
        let graph = self.export(current);
        let nodes: BTreeMap<_, _> = graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| (n["id"].as_str().unwrap(), n))
            .collect();
        let mut lines = Vec::new();
        let start = if latest_only {
            self.intervals.len().saturating_sub(1)
        } else {
            0
        };
        for (id, interval) in self.intervals.iter().enumerate().skip(start) {
            let actions = interval
                .actions
                .iter()
                .map(|a| {
                    let action = &self.actions[*a];
                    let key = format!("o{}", action.object);
                    let name = nodes[format!("a{a}").as_str()]["name"]
                        .as_str()
                        .unwrap_or("unavailable");
                    let label = nodes[key.as_str()]["label"]
                        .as_str()
                        .unwrap_or("unavailable");
                    format!("a{a} {label}/{name} ({})", action.delivery)
                })
                .collect::<Vec<_>>()
                .join(" + ");
            lines.push(format!(
                "[i{id} @{}→{}] ←during─ [{}]",
                interval.before, interval.after, actions
            ));
            for delta in &interval.deltas {
                let key = format!("o{}", delta.object);
                let object = nodes[key.as_str()];
                let label = object["label"].as_str().unwrap_or("unavailable");
                let (a, b) = if object["currently_public"] == true {
                    (
                        display_fact(Some(&delta.before)),
                        display_fact(Some(&delta.after)),
                    )
                } else {
                    ("unknown".into(), "unknown".into())
                };
                lines.push(format!(
                    "  ├─observed→ [{key} {label}] {}: {a} → {b}",
                    delta.field
                ));
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sources(showing: bool) -> Sources {
        [
            (
                "control".into(),
                PublicSource {
                    label: "Control".into(),
                    facts: BTreeMap::new(),
                    operations: vec!["Press".into()],
                },
            ),
            (
                "surface".into(),
                PublicSource {
                    label: "Surface".into(),
                    facts: BTreeMap::from([
                        ("role".into(), json!("StatusBar")),
                        (
                            "showing_state".into(),
                            json!({"status":"known","value":showing}),
                        ),
                    ]),
                    operations: vec![],
                },
            ),
        ]
        .into()
    }
    #[test]
    fn action_context_is_frozen_before_action_across_scopes_and_unknown_invalidates() {
        let setting = |value| PublicSource {
            label: "Keep panel visible".into(),
            facts: BTreeMap::from([
                ("role".into(), json!("CheckBox")),
                ("checked_state".into(), value),
            ]),
            operations: vec!["Keep panel visible — Toggle".into()],
        };
        let mut g = ObservationGraph::default();
        g.observe(
            "settings",
            1,
            &BTreeMap::from([(
                "setting".into(),
                setting(json!({"status":"known","value":false})),
            )]),
        );
        g.observe("main", 2, &Sources::new());
        let id = g.begin("operation", "Press");
        assert_eq!(g.actions[id].settings_context.len(), 1);
        assert!(!g.actions[id].settings_context[0].checked);
        assert_eq!(g.actions[id].settings_context[0].observed_at, 1);
        g.observe(
            "settings",
            3,
            &BTreeMap::from([(
                "setting".into(),
                setting(json!({"status":"known","value":true})),
            )]),
        );
        assert!(!g.actions[id].settings_context[0].checked);
        let next = g.begin("operation", "Press");
        assert!(g.actions[next].settings_context[0].checked);
        g.observe(
            "settings",
            4,
            &BTreeMap::from([("setting".into(), setting(json!({"status":"unavailable"})))]),
        );
        let next = g.begin("operation", "Press");
        assert!(g.actions[next].settings_context.is_empty());
    }
    #[test]
    fn portable_roundtrip_preserves_observation_without_rebinding_identity() {
        let state = |showing| {
            let mut s = sources(showing);
            s.get_mut("control")
                .unwrap()
                .facts
                .insert("role".into(), json!("Button"));
            s.get_mut("control").unwrap().operations = vec!["Control — Press".into()];
            s
        };
        let mut g = ObservationGraph::default();
        g.observe("main", 1, &state(true));
        let id = g.begin("control", "Press");
        g.finish(id, "accepted");
        g.observe("main", 2, &state(false));
        let wire = serde_json::to_value(g.portable(&state(false))).unwrap();
        assert!(!wire.to_string().contains("locator"));
        assert!(!wire.to_string().contains("operation_id"));
        let prior = super::super::experience::Experience::parse(wire).unwrap();
        let restored = state(true);
        let (lines, candidates) = prior.query(&restored, "StatusBar", true);
        assert!(lines.join("\n").contains("true → false"));
        assert!(!candidates.is_empty());
        assert_eq!(candidates[0]["execution_authority"], false);
        assert_eq!(restored["surface"].facts["showing_state"]["value"], true);
    }
    #[test]
    fn delayed_observation_accumulates_temporal_edges_without_causal_or_execution_ids() {
        let mut g = ObservationGraph::default();
        let before = sources(true);
        g.observe("main", 1, &before);
        let id = g.begin("control", "Press");
        g.finish(id, "accepted");
        g.observe("main", 2, &before);
        assert_eq!(g.intervals.len(), 1);
        assert_eq!(g.intervals[0].evidence_kind, "single_action_readback");
        assert!(g.intervals[0].deltas.iter().all(|d| d.before == d.after));
        let after = sources(false);
        g.observe("main", 3, &after);
        let wire = g.export(&after);
        assert_eq!(wire["causal_claim"], false);
        assert_eq!(wire["execution_authority"], false);
        assert_eq!(g.intervals[0].actions, vec![id]);
        assert_eq!(g.intervals[0].before, 1);
        assert_eq!(g.intervals[1].evidence_kind, "historical_interval");
        assert_eq!(g.intervals[1].actions, vec![id]);
        assert!(
            g.lines(&after, false)
                .join("\n")
                .contains("showing_state: true → false")
        );
        assert!(!wire.to_string().contains("operation_id"));
    }
    #[test]
    fn unchanged_action_does_not_pollute_next_single_action_readback() {
        let mut g = ObservationGraph::default();
        g.observe("main", 1, &sources(true));
        let first = g.begin("control", "First");
        g.finish(first, "accepted");
        g.observe("main", 2, &sources(true));
        let second = g.begin("control", "Second");
        g.finish(second, "accepted");
        g.observe("main", 3, &sources(false));
        let direct: Vec<_> = g
            .intervals
            .iter()
            .filter(|i| i.evidence_kind == "single_action_readback")
            .collect();
        assert_eq!(direct.len(), 2);
        assert_eq!(direct[1].actions, vec![second]);
        assert_eq!(direct[1].before, 2);
        assert!(direct[1].deltas.iter().any(|d| d.field == "showing_state"
            && d.before["value"] == true
            && d.after["value"] == false));
        assert!(
            g.intervals
                .iter()
                .any(|i| i.evidence_kind == "historical_interval"
                    && i.actions == vec![first, second])
        );
    }
    #[test]
    fn scope_return_and_unobserved_action_batch_are_not_single_action_evidence() {
        let mut g = ObservationGraph::default();
        g.observe("main", 1, &sources(true));
        let open = g.begin("control", "Open");
        g.finish(open, "unknown");
        g.observe("dialog", 2, &Sources::new());
        let close = g.begin("close", "Close");
        g.finish(close, "accepted");
        g.observe("main", 3, &sources(false));
        assert!(
            g.intervals
                .iter()
                .all(|i| i.evidence_kind == "historical_interval")
        );
        assert_eq!(g.intervals[0].actions, vec![open, close]);
        let a = g.begin("control", "First");
        g.finish(a, "accepted");
        let b = g.begin("control", "Second");
        g.finish(b, "accepted");
        g.observe("main", 4, &sources(true));
        assert!(
            g.intervals
                .iter()
                .all(|i| i.evidence_kind == "historical_interval")
        );
    }
    #[test]
    fn unknown_delivery_and_unknown_target_read_remain_distinct() {
        let mut g = ObservationGraph::default();
        g.observe("main", 1, &sources(true));
        let a = g.begin("control", "Press");
        g.finish(a, "unknown");
        let mut unknown = sources(true);
        unknown
            .get_mut("surface")
            .unwrap()
            .facts
            .insert("showing_state".into(), json!({"status":"unavailable"}));
        g.observe("main", 2, &unknown);
        assert_eq!(g.actions[a].delivery, "unknown");
        assert_eq!(g.intervals[0].evidence_kind, "single_action_readback");
        let d = g.intervals[0]
            .deltas
            .iter()
            .find(|d| d.field == "showing_state")
            .unwrap();
        assert_eq!(d.after["status"], "unavailable");
        assert!(d.after.get("value").is_none());
        assert!(g.portable(&unknown).observations.is_empty());
    }
    #[test]
    fn scope_return_preserves_all_intervening_actions_not_just_last_close() {
        let mut g = ObservationGraph::default();
        g.observe("main", 1, &sources(true));
        let first = g.begin("control", "Open");
        g.observe("dialog", 2, &Sources::new());
        let second = g.begin("checkbox", "Toggle");
        let third = g.begin("close", "Press");
        g.observe("main", 5, &sources(false));
        assert_eq!(
            g.intervals.last().unwrap().actions,
            vec![first, second, third]
        );
    }
    #[test]
    fn protected_or_missing_objects_cannot_republish_labels_values_or_action_names() {
        let mut g = ObservationGraph::default();
        let mut before = sources(true);
        before.get_mut("control").unwrap().label = "PRIVATE_LABEL".into();
        g.observe("main", 1, &before);
        g.begin("control", "PRIVATE_ACTION");
        g.observe("main", 2, &sources(false));
        let mut now = sources(false);
        now.remove("control");
        now.remove("surface");
        g.observe("main", 3, &now);
        let wire = g.export(&now).to_string();
        let lines = g.lines(&now, false).join("\n");
        assert!(!wire.contains("PRIVATE"));
        assert!(!lines.contains("PRIVATE"));
        assert!(!wire.contains("\"value\":true"));
        assert!(wire.contains("\"currently_public\":false"));
    }
    #[test]
    fn query_uses_public_roles_and_includes_co_observed_changes_without_full_export() {
        let mut g = ObservationGraph::default();
        let before = sources(true);
        g.observe("main", 1, &before);
        let action = g.begin("control", "Press");
        g.finish(action, "accepted");
        let mut after = sources(false);
        after
            .get_mut("control")
            .unwrap()
            .operations
            .push("Inspect".into());
        g.observe("main", 2, &after);
        let lines = g.query_lines(&after, "status bar", false).join("\n");
        assert!(lines.contains("1 current matches"));
        assert!(lines.contains("showing_state: true → false"));
        assert!(lines.contains("Co-observed:"));
        assert!(lines.contains("Current public action: Inspect"));
        assert!(g.query_lines(&after, "UNSEEN", false)[0].contains("0 current matches"));
        assert!(!g.summary().to_string().contains("Control"));
        assert!(!g.summary().to_string().contains("nodes"));
        let empty = Sources::new();
        assert!(
            !g.query_lines(&empty, "Control", false)
                .join("\n")
                .contains("Press")
        );
    }
    #[test]
    fn candidate_link_kind_matches_exact_executed_operation() {
        let mut g = ObservationGraph::default();
        let mut before = sources(true);
        before
            .get_mut("control")
            .unwrap()
            .operations
            .push("Inspect".into());
        g.observe("main", 1, &before);
        let action = g.begin("control", "Press");
        g.finish(action, "accepted");
        let mut after = before.clone();
        after.get_mut("surface").unwrap().facts.insert(
            "showing_state".into(),
            json!({"status":"known","value":false}),
        );
        g.observe("main", 2, &after);
        let candidates = g.query_candidates(&after, "StatusBar", false);
        let press = candidates.iter().find(|c| c["action"] == "Press").unwrap();
        let inspect = candidates
            .iter()
            .find(|c| c["action"] == "Inspect")
            .unwrap();
        assert_eq!(press["link_kind"], "recorded_action");
        assert_eq!(inspect["link_kind"], "co_observed_operation");
        assert_eq!(inspect["attempts"], 0);
        assert_eq!(inspect["execution_authority"], false);
        let lines = g.query_lines(&after, "StatusBar", false).join("\n");
        let inspect_lines = lines
            .split("Related operation candidate: Inspect")
            .nth(1)
            .unwrap();
        assert!(inspect_lines.contains("Link: co-observed source operation"));
    }

    #[test]
    fn target_candidate_index_tracks_attempts_without_claiming_effects_or_leaking_missing_sources()
    {
        let mut g = ObservationGraph::default();
        let before = sources(true);
        g.observe("main", 1, &before);
        let mut changed = before.clone();
        changed.get_mut("control").unwrap().facts.insert(
            "checked_state".into(),
            json!({"status":"known","value":false}),
        );
        g.observe("main", 2, &changed);
        let lines = g.query_lines(&changed, "StatusBar", false).join("\n");
        assert!(lines.contains("Related operation candidate: Press"));
        assert!(lines.contains("none recorded in this session"));
        let candidates = g.query_candidates(&changed, "StatusBar", false);
        assert_eq!(candidates[0]["label"], "Control");
        assert_eq!(candidates[0]["attempts"], 0);
        assert_eq!(candidates[0]["execution_authority"], false);
        assert!(lines.contains("Target in linked interval showing_state: true → true"));
        assert!(
            lines.find("Related operation candidate").unwrap() < lines.find("Interval i").unwrap()
        );
        let attempt = g.begin("control", "Press");
        g.finish(attempt, "unknown");
        let mut after = changed.clone();
        after.get_mut("surface").unwrap().facts.insert(
            "showing_state".into(),
            json!({"status":"known","value":false}),
        );
        g.observe("main", 3, &after);
        let lines = g.query_lines(&after, "StatusBar", false).join("\n");
        assert!(lines.contains("1 recorded in this session; not permission to repeat"));
        assert!(lines.contains("delivery unknown"));
        assert!(lines.contains("Target observed showing_state: true → false"));
        after.remove("control");
        assert!(
            !g.query_lines(&after, "StatusBar", false)
                .join("\n")
                .contains("Related operation candidate: Press")
        );
    }

    #[test]
    fn recorded_action_links_survive_unchanged_source_and_summary_deduplication() {
        let mut g = ObservationGraph::default();
        let before = sources(true);
        g.observe("main", 1, &before);
        let a = g.begin("control", "Press");
        g.finish(a, "unknown");
        g.observe("main", 2, &sources(false));
        let a = g.begin("control", "Press");
        g.finish(a, "accepted");
        g.observe("main", 3, &before);
        let lines = g.query_lines(&before, "StatusBar", false).join("\n");
        assert_eq!(
            lines.matches("Related operation candidate: Press").count(),
            1
        );
        assert!(lines.contains("Link: recorded action"));
        assert!(lines.contains("Recorded target intervals: 2"));
        assert!(lines.contains("Interval i0: observations 1→2"));
        assert!(lines.contains("Interval i1: observations 2→3"));
        assert!(lines.contains("delivery unknown"));
        assert!(lines.contains("showing_state: true → false"));
        assert!(lines.contains("showing_state: false → true"));
        assert!(lines.contains("not exclusively"));
        assert!(lines.contains("Other paths remain: open_actions"));
    }

    #[test]
    fn public_operation_label_is_a_query_alias_even_for_exact_search() {
        let mut g = ObservationGraph::default();
        let mut current = sources(true);
        let control = current.get_mut("control").unwrap();
        control.label = "CheckBox".into();
        control.operations = vec!["Unnamed CheckBox — Toggle".into()];
        g.observe("main", 1, &current);
        assert!(g.query_lines(&current, "Unnamed CheckBox", true)[0].contains("1 current matches"));
    }

    #[test]
    fn historical_child_discovery_returns_only_current_entrance_and_no_old_state() {
        let mut g = ObservationGraph::default();
        let mut main = sources(true);
        let entrance = main.get_mut("control").unwrap();
        entrance.facts.insert("role".into(), json!("MenuItem"));
        entrance.operations = vec!["Public Preferences — Press".into()];
        g.observe("main", 1, &main);
        g.begin("control", "Press");
        let mut dialog = Sources::new();
        dialog.insert(
            "setting".into(),
            PublicSource {
                label: "Historical status bar setting".into(),
                facts: BTreeMap::from([
                    ("role".into(), json!("CheckBox")),
                    (
                        "checked_state".into(),
                        json!({"status":"known","value":true}),
                    ),
                ]),
                operations: vec!["Historical status bar setting — Toggle".into()],
            },
        );
        g.observe("dialog", 2, &dialog);
        // A later tab does not erase discovery of earlier controls.
        g.observe("dialog", 3, &Sources::new());
        g.begin("close", "Press");
        g.observe("main", 4, &main);
        let lines = g.query_lines(&main, "status bar", false).join("\n");
        assert!(lines.contains("Historical discovery:"));
        assert!(lines.contains("Public Preferences — Press"));
        assert!(lines.contains("Previously observed control: Historical status bar setting"));
        assert!(!lines.contains("checked_state"));
        assert!(!lines.contains("operation_id"));
        assert!(
            !g.query_lines(&Sources::new(), "status bar", false)
                .join("\n")
                .contains("Historical discovery:")
        );
    }
}
