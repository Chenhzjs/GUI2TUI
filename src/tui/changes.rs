//! Shared, read-only presentation of changes between public observations.
//! Exact locators stay local. No inferred effects or executable historical IDs.
#[path = "changes/action_evidence.rs"]
mod action_evidence;
#[path = "changes/effect_query.rs"]
mod effect_query;
#[path = "changes/experience.rs"]
mod experience;
#[path = "changes/graph.rs"]
mod graph;
#[path = "changes/store.rs"]
mod store;

use crate::transcompile::document::{TuiDocument, wire};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq)]
struct PublicSource {
    label: String,
    facts: BTreeMap<String, Value>,
    operations: Vec<String>,
}

#[derive(Default)]
pub struct Changes {
    store: Option<store::Store>,
    storage_error: Option<String>,
    graph: graph::ObservationGraph,
    experience: experience::Experience,
    effect_history: BTreeMap<String, (String, experience::Experience)>,
    effect_search_blocked: bool,
    owner: Option<String>,
    context: Vec<String>,
    pub(crate) receipts: Vec<String>,
    inspection: BTreeMap<String, Vec<String>>,
    namespace: Option<String>,
    scopes: BTreeMap<String, (u64, BTreeMap<String, PublicSource>)>,
    previous: BTreeMap<String, PublicSource>,
    rows: Vec<(String, String)>,
    interval: Option<(u64, u64)>,
    observation: u64,
    sequence: u64,
    pub relation_query: Option<(String, bool)>,
    pub query_input: Option<String>,
    pub visible: bool,
    pub scroll: usize,
    pub scroll_limit: usize,
}

fn display_fact(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return "unavailable".into();
    };
    if let Some(status) = value.get("status").and_then(Value::as_str) {
        return if status == "known" {
            value["value"].to_string()
        } else {
            status.to_owned()
        };
    }
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
}

impl Changes {
    pub fn update(&mut self, document: &TuiDocument) {
        // Reuse the canonical public serialization, including read knownness.
        let wire = wire::to_public_document(document);
        let namespace = format!(
            "{:?}/{:?}",
            document.observation.session, document.observation.generation
        );
        if self.namespace.as_ref() != Some(&namespace) {
            self.receipts.clear();
            self.effect_history.clear();
            self.effect_search_blocked = false;
            self.graph = graph::ObservationGraph::default();
            self.experience = experience::Experience::default();
            // A live application generation change requires explicit reattachment.
            if self.namespace.is_some() {
                self.store = None;
            }
            self.relation_query = None;
            self.query_input = None;
            self.scopes.clear();
            self.previous.clear();
            self.owner = None;
            self.namespace = Some(namespace);
        }
        let owner = format!(
            "{:?}/{:?}/{:?}",
            document.observation.session,
            document.observation.generation,
            document
                .nodes
                .get(&document.readable_scope.0)
                .map(|n| &n.backend_locator)
        );
        if document
            .nodes
            .values()
            .any(|n| n.text_input_kind == Some(crate::semantic::TextInputKind::Password))
        {
            self.experience = experience::Experience::default();
            self.effect_history.clear();
            self.receipts.clear();
            self.effect_search_blocked = true;
            if self.store.take().is_some() {
                self.storage_error = Some(
                    "Protected observation: archive detached, explicit reattachment required"
                        .into(),
                );
            }
        }
        self.context.clear();
        if document
            .nodes
            .get(&document.readable_scope.0)
            .is_some_and(|node| matches!(node.role, crate::semantic::SemanticRole::Dialog))
        {
            self.context.push(
                "Current scope: dialog. Other window surfaces are not confirmed by this view."
                    .into(),
            );
        }
        let mut operations_by_source = BTreeMap::<u64, Vec<String>>::new();
        for operation in wire["operations"].as_array().into_iter().flatten() {
            if let Some(target) = operation["target"].as_u64() {
                operations_by_source
                    .entry(target)
                    .or_default()
                    .push(format!(
                        "{} — {}",
                        operation["label"].as_str().unwrap_or("Unnamed object"),
                        operation["name"]
                            .as_str()
                            .or_else(|| operation["kind"].as_str())
                            .unwrap_or("operation")
                    ));
            }
        }
        let mut sources = BTreeMap::new();
        for node in wire["nodes"].as_array().into_iter().flatten() {
            let Some(id) = node["id"].as_u64() else {
                continue;
            };
            let Some(source) = document.nodes.get(&crate::semantic::RuntimeNodeId::new(id)) else {
                continue;
            };
            if node["boundary_only"] == true || node["text_input_kind"] == "Password" {
                continue;
            }
            let label = node["label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    operations_by_source
                        .get(&id)?
                        .first()?
                        .split_once(" — ")
                        .map(|v| v.0)
                })
                .unwrap_or_else(|| node["role"].as_str().unwrap_or("Unnamed object"))
                .to_owned();
            if matches!(
                node["role"].as_str(),
                Some("StatusBar" | "Toolbar" | "Sidebar")
            ) {
                let mut ancestor = Some(source.runtime_id);
                let mut seen = BTreeSet::new();
                let mut in_scope = false;
                while let Some(id) = ancestor {
                    if !seen.insert(id) {
                        break;
                    }
                    if id == document.readable_scope.0 {
                        in_scope = true;
                        break;
                    }
                    ancestor = document.nodes.get(&id).and_then(|n| n.parent);
                }
                if in_scope && node["showing_state"]["status"] == "known" {
                    let mut line = format!(
                        "Current {} · {} · AX Showing={}",
                        node["role"].as_str().unwrap_or("surface"),
                        label,
                        node["showing_state"]["value"]
                    );
                    if source.role == crate::semantic::SemanticRole::StatusBar
                        && node["showing_state"]["value"] == true
                    {
                        let labels: Vec<_> = source
                            .children
                            .iter()
                            .filter_map(|id| {
                                let child = document.nodes.get(id)?;
                                if document.boundary_nodes.contains(id)
                                    || child.role != crate::semantic::SemanticRole::Label
                                    || child.text_input_kind
                                        == Some(crate::semantic::TextInputKind::Password)
                                    || crate::semantic::showing_state_readback(
                                        &child.states,
                                        &child.truncations,
                                        &child.debug.interfaces,
                                    )
                                    .1 != Some(true)
                                {
                                    return None;
                                }
                                child.name.as_deref().filter(|s| !s.trim().is_empty())
                            })
                            .collect();
                        if !labels.is_empty() {
                            line.push_str(" · AX labels: ");
                            line.push_str(&labels.join(" · "));
                        }
                    }
                    self.context.push(line);
                }
            }
            let mut facts: BTreeMap<String, Value> = [
                "role",
                "description",
                "checked_state",
                "showing_state",
                "partial",
                "truncations",
            ]
            .into_iter()
            .filter_map(|key| node.get(key).map(|value| (key.to_owned(), value.clone())))
            .chain(std::iter::once((
                "states".into(),
                serde_json::json!(
                    source
                        .states
                        .iter()
                        .filter(|s| **s != crate::semantic::SemanticState::Focused)
                        .map(|s| format!("{s:?}"))
                        .collect::<Vec<_>>()
                ),
            )))
            .collect();
            if node["text_fingerprint"]["status"] == "complete" {
                facts.insert("text_fingerprint".into(), node["text_fingerprint"].clone());
            }
            let mut operations = operations_by_source.remove(&id).unwrap_or_default();
            operations.sort();
            operations.dedup();
            sources.insert(
                source.backend_locator.encode(),
                PublicSource {
                    label,
                    facts,
                    operations,
                },
            );
        }
        self.inspection.clear();
        for (_, locator, query, operation) in
            super::app::public_action_entries_for_document(document)
        {
            let key = locator.encode();
            if sources.contains_key(&key) && wire::supports_invocation(&operation) {
                self.inspection.entry(key).or_default().push(query);
            }
        }
        self.graph.hierarchy(&owner, document, &sources);
        self.graph
            .observe(&owner, self.sequence.saturating_add(1), &sources);
        if !self.effect_search_blocked {
            let context = document
                .nodes
                .get(&document.readable_scope.0)
                .and_then(|n| sources.get(&n.backend_locator.encode()))
                .map(|s| {
                    format!(
                        "{} [{}]",
                        s.label,
                        s.facts
                            .get("role")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                    )
                })
                .unwrap_or_else(|| "observed interface (label unavailable)".into());
            let snapshot = self.graph.portable(&sources);
            self.effect_history
                .entry(owner.clone())
                .and_modify(|(name, memory)| {
                    *name = context.clone();
                    memory.merge(snapshot.clone());
                })
                .or_insert((context, snapshot));
        }
        self.sequence = self.sequence.saturating_add(1);
        self.update_sources(owner, self.sequence, sources);
        if let Err(error) = self.persist() {
            self.storage_error = Some(error);
        }
    }

    fn update_sources(
        &mut self,
        owner: String,
        observation: u64,
        mut sources: BTreeMap<String, PublicSource>,
    ) {
        if self.owner.as_ref() != Some(&owner) {
            if let Some(previous_owner) = self.owner.take() {
                self.scopes.insert(
                    previous_owner,
                    (self.observation, std::mem::take(&mut self.previous)),
                );
            }
            if let Some((serial, previous)) = self.scopes.remove(&owner) {
                self.observation = serial;
                self.previous = previous;
                self.owner = Some(owner.clone());
                self.rows.clear();
                self.interval = None;
                self.scroll = 0;
            }
        }
        // A partial acquisition must not replace the last complete text comparison
        // baseline. The stored hash remains historical and is never shown as current text.
        for (identity, source) in &mut sources {
            if !source.facts.contains_key("text_fingerprint") {
                if let Some(fingerprint) = self
                    .previous
                    .get(identity)
                    .and_then(|p| p.facts.get("text_fingerprint"))
                {
                    source
                        .facts
                        .insert("text_fingerprint".into(), fingerprint.clone());
                }
            }
        }
        if self.owner.as_ref() != Some(&owner) {
            self.rows.clear();
            self.interval = None;
            self.scroll = 0;
        } else if self.previous != sources {
            let earlier_rows = std::mem::take(&mut self.rows);
            for (identity, source) in &sources {
                let Some(previous) = self.previous.get(identity) else {
                    self.rows.push((
                        identity.clone(),
                        format!("Observed in current scope: {}", source.label),
                    ));
                    for operation in &source.operations {
                        self.rows.push((
                            identity.clone(),
                            format!("  Observed operation: {operation}"),
                        ));
                    }
                    continue;
                };
                if previous.label != source.label {
                    self.rows
                        .push((identity.clone(), format!("Label updated: {}", source.label)));
                }
                let fields: BTreeSet<_> =
                    source.facts.keys().chain(previous.facts.keys()).collect();
                for field in fields {
                    let current = source.facts.get(field);
                    if previous.facts.get(field) != current
                        && (field != "text_fingerprint" || previous.facts.contains_key(field))
                    {
                        let detail = if field == "text_fingerprint" {
                            "public text changed between complete reads".into()
                        } else {
                            format!(
                                "{} -> {}",
                                display_fact(previous.facts.get(field)),
                                display_fact(current)
                            )
                        };
                        self.rows.push((
                            identity.clone(),
                            format!("{} · {field}: {detail}", source.label),
                        ));
                    }
                }
                if self.rows.iter().any(|(source_id, _)| source_id == identity) {
                    for operation in &source.operations {
                        self.rows.push((
                            identity.clone(),
                            format!("Current public action: {operation}"),
                        ));
                    }
                }
                for operation in &source.operations {
                    if !previous.operations.contains(operation) {
                        self.rows
                            .push((identity.clone(), format!("Now advertised: {operation}")));
                    }
                }
                if previous
                    .operations
                    .iter()
                    .any(|op| !source.operations.contains(op))
                {
                    self.rows.push((
                        identity.clone(),
                        format!(
                            "{} · some earlier operations are no longer advertised",
                            source.label
                        ),
                    ));
                }
            }
            let missing = self
                .previous
                .keys()
                .filter(|id| !sources.contains_key(*id))
                .count();
            if missing > 0 {
                // No historical labels from objects now absent, protected or out of scope.
                self.rows.push((String::new(), format!("{missing} earlier sources unavailable in current scope; removal is unconfirmed")));
            }
            if self.rows.is_empty() {
                self.rows = earlier_rows;
            } else {
                self.interval = Some((self.observation, observation));
                self.scroll = 0;
            }
        }
        self.owner = Some(owner);
        self.observation = observation;
        self.previous = sources;
    }

    /// Scope and text come from the same redacted public projection as F8.
    pub(crate) fn target_description(&self, locator: &str) -> Option<(&str, &str)> {
        if self.effect_search_blocked {
            return None;
        }
        let description = self
            .previous
            .get(locator)?
            .facts
            .get("description")?
            .as_str()?;
        Some((self.owner.as_deref()?, description))
    }

    pub fn begin_operation(&mut self, locator: &str, name: &str) -> Result<usize, String> {
        let id = self.graph.begin(locator, name);
        if let Err(error) = self.persist() {
            // write-ahead before backend delivery
            self.graph.finish(id, "rejected");
            self.storage_error = Some(error.clone());
            return Err(error);
        }
        Ok(id)
    }
    pub fn finish_operation(&mut self, id: usize, delivery: &'static str) {
        self.graph.finish(id, delivery);
        if let Err(error) = self.persist() {
            self.storage_error = Some(error);
        }
    }
    pub fn memory_summary(&self) -> Value {
        let mut summary = self.graph.summary();
        summary["prior_experience"] = self.experience.summary();
        summary["persistence"] =
            serde_json::json!({"attached":self.store.is_some(), "error":self.storage_error});
        summary
    }
    pub fn export_experience(&self) -> Value {
        let mut memory = self.experience.clone();
        for (_, history) in self.effect_history.values() {
            memory.merge(history.clone());
        }
        memory.merge(self.graph.portable(&self.previous));
        serde_json::to_value(memory).expect("portable observations")
    }
    pub fn import_experience(&mut self, value: Value) -> Result<(), String> {
        if self.effect_search_blocked {
            return Err("Protected observation blocks experience import".into());
        }
        let memory = experience::Experience::parse(value)?;
        self.experience.merge(memory);
        self.persist()
    }
    pub fn attach_store(&mut self, path: &std::path::Path, context: &str) -> Result<(), String> {
        if self.store.is_some() {
            return Err("Detach/restart before selecting a different relation archive".into());
        }
        if self.namespace.is_none() || self.effect_search_blocked {
            return Err("Observe an unprotected scope before attaching storage".into());
        }
        let (store, memory) = store::Store::open(path, context)?;
        self.import_experience(serde_json::to_value(memory).unwrap())?;
        self.store = Some(store);
        self.persist()
    }
    fn persist(&mut self) -> Result<(), String> {
        if self.store.is_none() {
            return Ok(());
        }
        if self.effect_search_blocked {
            return Err("Protected observation: persistence paused".into());
        }
        let value = self.export_experience();
        self.store.as_mut().unwrap().save(value)?;
        self.storage_error = None;
        Ok(())
    }
    pub fn find_relations(&mut self, query: &str, exact: bool) {
        self.relation_query = Some((query.to_owned(), exact));
        self.query_input = None;
        self.visible = true;
        self.scroll = 0;
    }

    /// Read-only exact Human F3 queries for changed sources still public now.
    pub fn inspection_plans(&self) -> Vec<Value> {
        let sources: BTreeSet<_> = self.rows.iter().map(|(id, _)| id).collect();
        sources.into_iter().flat_map(|id| {
            self.previous.get(id).into_iter().flat_map(move |source| {
                self.inspection.get(id).into_iter().flatten().map(move |query| {
                    serde_json::json!({"label":source.label,"execution_authority":false,
                        "plan":{"kind":"navigate","action":"find_action","query":query,"exact":true}})
                })
            })
        }).collect()
    }

    /// Read-only F3 lookups for the source of each displayed feedback row.
    /// Row numbers are zero-based terminal rows. Offscreen history stays local.
    #[cfg(feature = "agent")]
    pub(crate) fn inline_source_refs(&self, area: ratatui::layout::Rect) -> Vec<Value> {
        let top = self.content_area(area).height;
        let available = usize::from(area.height.saturating_sub(top).saturating_sub(2));
        self.rows
            .iter()
            .filter(|(_, line)| !line.contains(" · states:"))
            .take(available.saturating_sub(self.context.len() + self.receipts.len()))
            .enumerate()
            .filter_map(|(index, (id, _))| {
                let source = self.previous.get(id)?;
                let queries = self.inspection.get(id)?;
                Some(serde_json::json!({
                    "row":usize::from(top) + 1 + self.receipts.len() + self.context.len() + index,
                    "label":source.label, "find_action_exact":queries
                }))
            })
            .collect()
    }

    fn inline_lines(&self) -> Vec<String> {
        let mut lines = self.receipts.clone();
        lines.extend(self.context.iter().cloned());
        lines.extend(
            self.rows
                .iter()
                .filter(|(_, line)| !line.contains(" · states:"))
                .map(|(_, line)| line.clone()),
        );
        lines
    }

    /// Reserve space before laying out controls; feedback never covers live bindings.
    pub fn content_area(&self, area: ratatui::layout::Rect) -> ratatui::layout::Rect {
        let height = if self.inline_lines().is_empty() || area.height < 6 {
            0
        } else {
            // One titled rule plus at most three feedback lines.
            (self.inline_lines().len().saturating_add(1).min(4) as u16)
                .min((area.height / 3).max(3))
        };
        ratatui::layout::Rect {
            height: area.height.saturating_sub(height),
            ..area
        }
    }

    pub fn render_inline(&self, frame: &mut ratatui::Frame<'_>) {
        use ratatui::{
            layout::Rect,
            widgets::{Block, Borders, Paragraph},
        };
        let full = frame.area();
        let content = self.content_area(full);
        let area = Rect::new(
            full.x,
            content.bottom(),
            full.width,
            full.height - content.height,
        );
        if area.height == 0 {
            return;
        }
        let available = usize::from(area.height.saturating_sub(1));
        let summary = self.inline_lines();
        let shown = available.min(summary.len());
        let interval = self
            .interval
            .map(|(a, b)| format!("{a}→{b}"))
            .unwrap_or_default();
        let title = format!(
            "Feedback {shown}/{} · {interval} · F8 changes",
            summary.len()
        );
        let lines: Vec<ratatui::text::Line<'_>> = summary
            .iter()
            .take(shown)
            .map(|line| {
                ratatui::text::Line::raw(super::renderer::clipped(&format!(" {line}"), area.width))
            })
            .collect();
        frame.render_widget(
            Paragraph::new(lines).block(
                Block::default()
                    .borders(Borders::TOP)
                    .border_style(
                        ratatui::style::Style::default().fg(ratatui::style::Color::DarkGray),
                    )
                    .title(format!(" {title} ")),
            ),
            area,
        );
    }

    pub fn render(&mut self, frame: &mut ratatui::Frame<'_>) {
        use ratatui::{
            text::{Line, Span},
            widgets::{Block, Borders, Paragraph},
        };
        let width = usize::from(frame.area().width.saturating_sub(2).max(1));
        let mut wrapped = Vec::new();
        for line in self.lines() {
            for physical in line.lines() {
                let mut text = String::new();
                let mut used = 0;
                for character in physical.chars() {
                    let size = Span::raw(character.to_string()).width();
                    if used + size > width && !text.is_empty() {
                        wrapped.push(Line::raw(std::mem::take(&mut text)));
                        used = 0;
                    }
                    text.push(character);
                    used += size;
                }
                wrapped.push(Line::raw(text));
            }
        }
        self.scroll_limit = wrapped.len().saturating_sub(1);
        self.scroll = self.scroll.min(self.scroll_limit);
        let paragraph = Paragraph::new(wrapped.into_iter().skip(self.scroll).collect::<Vec<_>>());
        frame.render_widget(
            paragraph.block(Block::default().borders(Borders::ALL).title(
                "Changes / Relations · / search · F3 actions · Up/Down scroll · F8/Esc return",
            )),
            frame.area(),
        );
    }

    pub(crate) fn action_evidence(&self, locator: &str, action: &str) -> Vec<String> {
        if self.effect_search_blocked {
            return vec![];
        }
        let Some(source) = self.previous.get(locator) else {
            return vec![];
        };
        action_evidence::summarize(
            source,
            action,
            std::iter::once(&self.experience).chain(self.effect_history.values().map(|(_, m)| m)),
            &self.previous,
        )
    }

    fn effect_results(&self, query: &str) -> Option<(Vec<String>, Vec<Value>)> {
        let query = effect_query::EffectQuery::parse(query)?;
        if self.effect_search_blocked {
            return Some((vec!["Cross-scope effect history disabled after protected content; start a new session to search again.".into()],vec![]));
        }
        let query = match query {
            Ok(q) => q,
            Err(e) => return Some((vec![e], vec![])),
        };
        let mut lines=vec!["Desired-state history · role + observed transition; historical facts, not current state or guaranteed effects".into(),
            "All matches are read-only. Current scope still controls execution. No match does not prove impossibility; normal relation/name search remains available.".into()];
        let mut candidates = Vec::new();
        let (l, c) = query.search(
            &self.experience,
            &self.previous,
            "prior exploration; original scope not recorded, conditions may differ",
        );
        lines.extend(l);
        candidates.extend(c);
        for (context, memory) in self.effect_history.values() {
            let (l, c) = query.search(
                memory,
                &self.previous,
                &format!("session interface: {context}"),
            );
            lines.extend(l);
            candidates.extend(c);
        }
        for candidate in &mut candidates {
            candidate["attempts"] = serde_json::json!(self.graph.current_attempts(
                &self.previous,
                candidate["label"].as_str().unwrap_or(""),
                candidate["action"].as_str().unwrap_or("")
            ));
        }
        candidates.sort_by_key(|c| c["evidence_kind"] != "single_action_readback");
        let mut seen = BTreeSet::new();
        candidates.retain(|c| seen.insert((c["label"].to_string(), c["action"].to_string())));
        if candidates.is_empty() {
            lines.push("No recorded transition matches this role and desired value. Check target role, scope and public capabilities; history is incomplete.".into());
        }
        Some((lines, candidates))
    }

    pub fn relation_candidates(&self) -> Vec<Value> {
        self.relation_query
            .as_ref()
            .map(|(query, exact)| {
                if let Some((_, candidates)) = self.effect_results(query) {
                    return candidates;
                }
                let mut candidates = self.graph.query_candidates(&self.previous, query, *exact);
                candidates.extend(self.experience.query(&self.previous, query, *exact).1);
                candidates.sort_by_key(|c| {
                    (
                        c["observed_state_change"] != true,
                        c["evidence_kind"] != "single_action_readback",
                    )
                });
                candidates
            })
            .unwrap_or_default()
    }

    pub fn count(&self) -> usize {
        self.rows.len()
    }

    pub fn lines(&self) -> Vec<String> {
        if let Some(input) = &self.query_input {
            return vec![
                format!("Find relations: {input}▏"),
                "Enter search · Esc cancel · names, roles or TUI regions; effects: role:<public-role> showing:false or checked:true".into(),
            ];
        }
        if let Some((query, exact)) = &self.relation_query {
            if let Some((lines, _)) = self.effect_results(query) {
                return lines;
            }
            let mut lines = self.experience.query(&self.previous, query, *exact).0;
            let unchanged = lines
                .iter()
                .position(|line| line.starts_with("Unchanged observations ·"));
            let tail = unchanged
                .map(|index| lines.split_off(index))
                .unwrap_or_default();
            lines.extend(self.graph.query_lines(&self.previous, query, *exact));
            lines.extend(tail);
            return lines;
        }
        let mut lines = vec!["Public changes · read-only · F8/Esc return".into(),
            "Effect search: / then role:<public-role> showing:false or checked:true; historical cross-scope clues only.".into(),
            "Observed differences; causality and task completion are unconfirmed.".into(),
            "Partial/missing reads remain unknown. Use F3 public actions to inspect current operations.".into()];
        lines.extend(self.receipts.iter().cloned());
        if let Some((before, after)) = self.interval {
            lines.push(format!(
                "Latest changed public-update interval {before} -> {after}; current update {}",
                self.observation
            ));
        } else {
            lines.push("Current scope baseline; no comparable earlier observation.".into());
        }
        if self.rows.is_empty() {
            lines.push("No recorded public changes in this scope.".into());
        }
        lines.extend(self.context.iter().cloned());
        lines.extend(self.rows.iter().map(|(_, line)| line.clone()));
        for inspection in self.inspection_plans() {
            lines.push(format!(
                "Inspect via F3 exact search: {}",
                inspection["plan"]["query"].as_str().unwrap_or_default()
            ));
        }
        lines
    }

    pub fn scroll_by(&mut self, delta: i32) {
        self.scroll = self
            .scroll
            .saturating_add_signed(delta as isize)
            .min(self.scroll_limit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source(operations: &[&str]) -> PublicSource {
        PublicSource {
            label: "Public setting".into(),
            facts: BTreeMap::new(),
            operations: operations.iter().map(|s| s.to_string()).collect(),
        }
    }
    #[test]
    fn operation_discovery_persists_across_unchanged_observation_and_resets_scope() {
        let mut changes = Changes::default();
        changes.update_sources(
            "owner/scope".into(),
            1,
            BTreeMap::from([("exact".into(), source(&[]))]),
        );
        assert_eq!(changes.count(), 0);
        let next = BTreeMap::from([("exact".into(), source(&["Public operation"]))]);
        changes.update_sources("owner/scope".into(), 2, next.clone());
        assert!(
            changes
                .lines()
                .join("\n")
                .contains("Now advertised: Public operation")
        );
        changes.update_sources("owner/scope".into(), 3, next.clone());
        assert_eq!(changes.interval, Some((1, 2)));
        changes.update_sources("another-owner/scope".into(), 4, next);
        assert_eq!(changes.count(), 0);
    }
    #[test]
    fn missing_sources_never_republish_old_labels_or_claim_deletion() {
        let mut changes = Changes::default();
        changes.update_sources(
            "owner".into(),
            1,
            BTreeMap::from([("exact".into(), source(&[]))]),
        );
        changes.update_sources("owner".into(), 2, BTreeMap::new());
        let text = changes.lines().join("\n");
        assert!(!text.contains("Public setting"));
        assert!(text.contains("removal is unconfirmed"));
    }
    #[test]
    fn narrow_view_can_scroll_to_the_last_wrapped_line() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut changes = Changes::default();
        changes.rows.push((
            "source".into(),
            format!("{}END-MARKER", "公开状态 ".repeat(50)),
        ));
        let mut terminal = Terminal::new(TestBackend::new(20, 8)).unwrap();
        terminal.draw(|frame| changes.render(frame)).unwrap();
        assert!(changes.scroll_limit > changes.lines().len());
        changes.scroll_by(changes.scroll_limit as i32);
        terminal.draw(|frame| changes.render(frame)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("MARKER"));
    }
    #[test]
    fn relation_view_can_reach_lines_beyond_u16_without_silent_truncation() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut changes = Changes::default();
        changes.rows.push((
            "source".into(),
            format!("{}END-MARKER", "x\n".repeat(65_540)),
        ));
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
        terminal.draw(|frame| changes.render(frame)).unwrap();
        assert!(changes.scroll_limit > 65_535);
        changes.scroll_by(i32::MAX);
        terminal.draw(|frame| changes.render(frame)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("END-MARKER"));
    }

    #[test]
    fn returning_from_dialog_compares_the_same_scope_previous_inventory() {
        let mut changes = Changes::default();
        let initial = BTreeMap::from([("exact".into(), source(&[]))]);
        changes.update_sources("window".into(), 1, initial);
        changes.update_sources("dialog".into(), 2, BTreeMap::new());
        changes.update_sources(
            "window".into(),
            3,
            BTreeMap::from([("exact".into(), source(&["New public operation"]))]),
        );
        assert!(
            changes
                .lines()
                .join("\n")
                .contains("Now advertised: New public operation")
        );
        assert_eq!(changes.interval, Some((1, 3)));
    }
    #[test]
    fn text_materialization_does_not_overwrite_an_operation_change() {
        let mut changes = Changes::default();
        let mut initial = source(&[]);
        initial.facts.insert(
            "text_fingerprint".into(),
            serde_json::json!({"status":"complete","sha256":"first"}),
        );
        changes.update_sources(
            "window".into(),
            1,
            BTreeMap::from([("exact".into(), initial)]),
        );
        let partial = source(&["Useful new operation"]);
        changes.update_sources(
            "window".into(),
            2,
            BTreeMap::from([("exact".into(), partial.clone())]),
        );
        let mut complete = partial;
        complete.facts.insert(
            "text_fingerprint".into(),
            serde_json::json!({"status":"complete","sha256":"first"}),
        );
        changes.update_sources(
            "window".into(),
            3,
            BTreeMap::from([("exact".into(), complete.clone())]),
        );
        assert!(changes.lines().join("\n").contains("Useful new operation"));
        assert_eq!(changes.interval, Some((1, 2)));
        complete.facts.insert(
            "text_fingerprint".into(),
            serde_json::json!({"status":"complete","sha256":"second"}),
        );
        changes.update_sources(
            "window".into(),
            4,
            BTreeMap::from([("exact".into(), complete)]),
        );
        assert!(
            changes
                .lines()
                .join("\n")
                .contains("public text changed between complete reads")
        );
    }
    #[test]
    fn changed_source_exposes_current_actions_without_claiming_they_are_new() {
        let mut changes = Changes::default();
        let mut a = source(&["Related public object — Press"]);
        a.facts.insert(
            "showing_state".into(),
            serde_json::json!({"status":"not_exposed"}),
        );
        changes.update_sources(
            "window".into(),
            1,
            BTreeMap::from([("source".into(), a.clone())]),
        );
        a.facts.insert(
            "showing_state".into(),
            serde_json::json!({"status":"known","value":false}),
        );
        changes.update_sources("window".into(), 2, BTreeMap::from([("source".into(), a)]));
        assert!(
            changes
                .inline_lines()
                .iter()
                .any(|line| line == "Current public action: Related public object — Press")
        );
        assert!(
            !changes
                .lines()
                .iter()
                .any(|line| line.starts_with("Now advertised:"))
        );
    }
    #[test]
    fn inspection_plans_never_republish_removed_sources_or_execution_ids() {
        let mut changes = Changes::default();
        changes.update_sources(
            "window".into(),
            1,
            BTreeMap::from([("source".into(), source(&[]))]),
        );
        changes.update_sources(
            "window".into(),
            2,
            BTreeMap::from([("source".into(), source(&["Press"]))]),
        );
        changes.inspection.insert(
            "source".into(),
            vec!["Public object [Button] #1 › Action: Press".into()],
        );
        let plans = changes.inspection_plans();
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0]["plan"]["action"], "find_action");
        assert_eq!(plans[0]["execution_authority"], false);
        assert!(plans[0]["plan"].get("operation_id").is_none());
        assert!(
            changes
                .lines()
                .iter()
                .any(|line| line.starts_with("Inspect via F3 exact search:"))
        );
        changes.update_sources("window".into(), 3, BTreeMap::new());
        assert!(changes.inspection_plans().is_empty());
    }
    #[test]
    fn current_context_survives_unchanged_observation_and_raw_states_stay_in_details() {
        let mut changes = Changes::default();
        changes
            .context
            .push("Current StatusBar · AX Showing=true".into());
        changes.rows.push((
            "source".into(),
            "Setting · checked_state: true -> false".into(),
        ));
        changes
            .rows
            .push(("source".into(), "Setting · states: old -> new".into()));
        assert_eq!(changes.inline_lines().len(), 2);
        assert!(changes.inline_lines()[0].contains("Showing=true"));
        assert!(changes.lines().iter().any(|line| line.contains("states:")));
        changes.rows.clear();
        assert_eq!(changes.inline_lines().len(), 1);
    }
    #[test]
    fn inline_feedback_is_automatic_and_reserves_control_space() {
        use ratatui::{Terminal, backend::TestBackend, widgets::Paragraph};
        let mut changes = Changes::default();
        changes.rows.push((
            "source".into(),
            "Setting · checked_state: true -> false".into(),
        ));
        changes
            .rows
            .push(("source".into(), "Other public facts".into()));
        for (width, height) in [(100, 30), (20, 8)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    let content = changes.content_area(frame.area());
                    assert!(content.height >= 3);
                    assert!(frame.area().height - content.height >= 3);
                    frame.render_widget(Paragraph::new("Current controls remain here"), content);
                    changes.render_inline(frame);
                })
                .unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect();
            assert!(text.contains("Feedback"));
            assert!(text.contains("Setting"));
            if width == 100 {
                assert!(text.contains("true -> false"));
            }
            assert!(!changes.visible);
        }
    }
    #[test]
    fn effect_lookup_crosses_scope_only_as_history_and_protected_scope_blocks_it() {
        let mut changes = Changes::default();
        changes.import_experience(serde_json::json!({"version":"gui2tui.read-only-experience.v1","discoveries":[],"observations":[{
            "actions":[{"label":"Prior action","role":"Button","action":"Press","delivery":"accepted"}],
            "changes":[{"label":"Panel","role":"Sidebar","field":"showing_state","before":true,"after":false}],
            "recorded_actions":1,"evidence_kind":"single_action_readback"}]})).unwrap();
        changes.find_relations("role:Sidebar showing:false", false);
        assert!(changes.lines().join("\n").contains("Prior action"));
        assert_eq!(
            changes.relation_candidates()[0]["currently_discoverable"],
            false
        );
        assert_eq!(
            changes.relation_candidates()[0]["execution_authority"],
            false
        );
        changes.effect_search_blocked = true;
        assert!(!changes.lines().join("\n").contains("Prior action"));
        assert!(changes.relation_candidates().is_empty());
    }
    #[test]
    fn relation_query_is_read_only_and_search_input_is_not_a_gui_action() {
        let mut changes = Changes::default();
        changes.find_relations("Status Bar", false);
        assert!(changes.visible);
        assert_eq!(changes.scroll, 0);
        assert!(changes.lines()[0].contains("0 current matches"));
        changes.query_input = Some("Public label".into());
        assert!(changes.lines()[0].contains("Public label"));
        assert!(changes.memory_summary().get("nodes").is_none());
    }
}
