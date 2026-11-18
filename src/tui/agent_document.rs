//! Full observation adapter. All organization lives in transcompile::document;
//! publication and invocation stay within this TuiApplication's existing owner.
use super::*;
use crate::{
    semantic::RelationState,
    transcompile::document::{self, DocumentInput, MetadataRead, TuiDocument, ValueDomain},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Public roots of the selected Human region, including header-only regions.
/// Context references grant no operations and do not unfold the whole subtree.
fn region_public_roots(
    sources: &[RuntimeNodeId],
    cache: &SemanticCache,
    scopes: &InteractionScopes,
    document: &TuiDocument,
) -> Vec<u64> {
    let public: std::collections::BTreeSet<_> = sources
        .iter()
        .copied()
        .filter(|id| {
            scopes.allows_node(*id)
                && document.nodes.contains_key(id)
                && !document.boundary_nodes.contains(id)
                && !document::secret_source(cache, *id)
        })
        .collect();
    public
        .iter()
        .filter(|id| {
            let mut parent = document.nodes[id].parent;
            let mut seen = std::collections::BTreeSet::new();
            while let Some(ancestor) = parent {
                if public.contains(&ancestor) || !seen.insert(ancestor) {
                    return false;
                }
                parent = document.nodes.get(&ancestor).and_then(|node| node.parent);
            }
            true
        })
        .map(|id| id.get())
        .collect()
}

/// Surface state remains useful when an overlay covers it or AX says hidden.
/// Rust selects exact public sources; the reader must not infer GUI membership.
fn scope_surface_public_sources(
    cache: &SemanticCache,
    scopes: &InteractionScopes,
    document: &TuiDocument,
) -> Vec<u64> {
    document
        .nodes
        .values()
        .filter(|node| {
            matches!(
                node.role,
                SemanticRole::StatusBar | SemanticRole::Toolbar | SemanticRole::Sidebar
            ) && scopes.allows_node(node.runtime_id)
                && !document.boundary_nodes.contains(&node.runtime_id)
                && !document::secret_source(cache, node.runtime_id)
                && cache
                    .node(node.runtime_id)
                    .is_some_and(|current| current.backend_locator == node.backend_locator)
        })
        .map(|node| node.runtime_id.get())
        .collect()
}

/// Reuse Human palette wording as non-callable discovery for the exact focus.
fn focused_operation_discovery(
    cache: &SemanticCache,
    scopes: &InteractionScopes,
    document: &TuiDocument,
    binding: &SceneBinding,
) -> Option<Value> {
    let target = binding.runtime_id;
    let node = cache.node(target)?;
    if node.backend_locator != binding.backend_locator
        || document.nodes.get(&target)?.backend_locator != binding.backend_locator
        || !scopes.allows_node(target)
        || document::secret_source(cache, target)
    {
        return None;
    }
    let queries: Vec<_> = public_action_entries_for_document(document)
        .into_iter()
        .filter(|(id, locator, _, operation)| {
            *id == target
                && *locator == binding.backend_locator
                && document::wire::agent_supports(operation)
        })
        .map(|(_, _, label, operation)| {
            let mut hint = document::wire::operation_kind(&operation);
            // This is the existing full Human row label, not a new alias or ID.
            hint["query"] = json!(label);
            hint["exact"] = json!(true);
            hint
        })
        .collect();
    Some(json!({"execution_authority":false,"find_action_queries":queries}))
}

impl TuiApplication {
    /// Shared Human/Agent opt-in archive; the context is caller-supplied provenance,
    /// not an application-specific semantic rule or an executable identity.
    pub fn configure_relation_store(
        &mut self,
        path: &std::path::Path,
        context: &str,
    ) -> Result<(), String> {
        self.changes.attach_store(path, context)
    }

    pub fn agent_export_experience(&self) -> Value {
        self.changes.export_experience()
    }
    pub fn agent_import_experience(&mut self, value: Value) -> Result<(), String> {
        self.changes.import_experience(value)
    }

    /// Experimental Human viewport projection of this owner's current document.
    /// This is deliberately partial presentation, never a complete document.
    pub fn agent_render_tui_text(
        &mut self,
        observed: &AgentObservation,
        width: u16,
        height: u16,
    ) -> Result<Value, String> {
        use ratatui::{Terminal, backend::TestBackend, text::Span};
        use std::collections::BTreeSet;

        if !(20..=240).contains(&width) || !(8..=120).contains(&height) {
            return Err("Experimental TUI view requires 20..240 columns and 8..120 rows".into());
        }
        if observed.data["version"] != document::wire::DOCUMENT_VERSION
            || observed.data["session"] != json!(self.runtime.id)
            || observed.data["generation"] != json!(self.runtime.generation())
            || observed.data["observation_id"] != json!(self.document.observation.observation_id)
        {
            return Err("TUI view requires this owner's current full observation".into());
        }
        let inventory = observed.data["operations"]
            .as_array()
            .ok_or("Missing current operation inventory")?;
        self.project_document_if_needed();
        self.refresh_public_action_palette();
        if let Some(palette) = self.command_palette.as_mut() {
            palette.refresh_commands(self.commands.clone(), self.scopes.active());
        }
        self.refresh_tui_palette_query();
        let mut terminal =
            Terminal::new(TestBackend::new(width, height)).map_err(|error| error.to_string())?;
        terminal
            .draw(|frame| self.render(frame))
            .map_err(|error| error.to_string())?;
        let buffer = terminal.backend().buffer();
        let mut lines = Vec::new();
        let mut seen = BTreeSet::new();
        let mut visible_sources = BTreeSet::new();
        let mut visible = Vec::new();
        for y in 0..height {
            let mut line = String::new();
            let mut x = 0;
            while x < width {
                let symbol = buffer[(x, y)].symbol();
                line.push_str(symbol);
                x = x.saturating_add(Span::raw(symbol).width().max(1) as u16);
            }
            lines.push(line.trim_end().to_owned());
            // Palette overlays cover the base controls. Their old hit regions
            // must not expose hidden controls as if they were still visible.
            if self.command_palette.is_some() || self.content_view.is_some() || self.changes.visible
            {
                continue;
            }
            for x in 0..width {
                let Some(hit) = self.hit_map.hit(x, y) else {
                    continue;
                };
                if !seen.insert(hit.scene_id) {
                    continue;
                }
                let Some(element) = self.scene.element(hit.scene_id) else {
                    continue;
                };
                if hit.interaction == crate::tui::hit_test::HitInteraction::ReadOnly {
                    for source in &element.sources {
                        if self.scopes.allows_node(*source)
                            && self.document.nodes.contains_key(source)
                            && !self.document.boundary_nodes.contains(source)
                            && !document::secret_source(&self.cache, *source)
                        {
                            visible_sources.insert(source.get());
                        }
                    }
                    // A drawn read-only source is not an executable binding,
                    // even if another surface advertises operations for it.
                    continue;
                }
                let Some(binding) = &element.binding else {
                    continue;
                };
                if document::secret_source(&self.cache, binding.runtime_id) {
                    continue;
                }
                // References come from the original current operation inventory;
                // a terminal rectangle never manufactures an operation.
                let operations: Vec<_> = inventory
                    .iter()
                    .filter(|op| {
                        op["target"] == json!(binding.runtime_id.get())
                            && op["agent_invocable"] == true
                    })
                    .cloned()
                    .collect();
                visible.push(json!({"scene":hit.scene_id.get(),
                    "target":binding.runtime_id.get(),"label":element.label(),
                    "operations":operations}));
            }
        }
        if self.changes.visible {
            self.published_directory = None;
            return Ok(json!({"version":"gui2tui.agent.tui-text.experimental.v46",
                "observation_id":observed.data["observation_id"],
                "session":observed.data["session"],"generation":observed.data["generation"],
                "interaction_scope":observed.data["interaction_scope"],
                "complete_document":false,"coverage":"human_changes_viewport_only",
                "columns":width,"rows":height,"text":lines.join("\n"),
                "visible_bindings":[],"visible_public_sources":[],
                "changes":{"open":true,"line_offset":self.changes.scroll,"line_count":self.changes.scroll_limit.saturating_add(1),"more_below":self.changes.scroll.saturating_add(usize::from(height.saturating_sub(2)))<=self.changes.scroll_limit,"execution_authority":false,"memory":self.changes.memory_summary(),"query":self.changes.relation_query,"relation_candidates":self.changes.relation_candidates()},
                "navigation_tools":{"command":"tui_navigate","actions":["scroll_down","scroll_up","close_changes","find_relations","open_actions","find_action"]}}));
        }
        let mut published_refs = std::collections::HashMap::new();
        let palette_state = self.command_palette.as_ref().map(|palette| {
            let selected = palette.entries().get(palette.selected());
            let areas =
                crate::tui::renderer::palette_areas(crate::tui::renderer::main_content_area(
                    self.changes.content_area(ratatui::layout::Rect::new(0, 0, width, height)),
                ));
            let range = crate::tui::renderer::palette_result_range(
                areas[3],
                palette.entries().len(),
                palette.selected(),
            );
            let mut rows = Vec::new();
            for (index, entry) in palette
                .entries()
                .iter()
                .enumerate()
                .skip(range.start)
                .take(range.len())
            {
                let source = entry.browse_source().or_else(|| entry.runtime_target())
                    .filter(|(target, locator)| self.cache.node(*target)
                        .is_some_and(|node| node.backend_locator == **locator)
                        && self.scopes.allows_node(*target)
                        && self.document.nodes.contains_key(target)
                        && !self.document.boundary_nodes.contains(target)
                        && !document::secret_source(&self.cache, *target));
                if (entry.browse_source().is_some() || entry.runtime_target().is_some()) && source.is_none() { continue; }
                if entry.browse_source().is_some() {
                    visible_sources.insert(source.unwrap().0.get());
                }
                let entry_ref=palette.directory_selection(index).map(|selection| {
                    let token=format!("nav-{}-{}-{}-{index}",
                        observed.data["session"].as_str().unwrap_or_default(),
                        observed.data["generation"],observed.data["observation_id"]);
                    published_refs.insert(token.clone(),selection);
                    token
                });
                let preview = palette.directory_preview_labels(index).map(|labels| json!({
                    "entries":labels,"entry_count":labels.len(),"execution_authority":false,
                    "coverage":"all immediate current Rust directory entries; not recursive, not whole GUI"}));
                rows.push(json!({"entry_ref":entry_ref,"index":index,"label":entry.short_label(),"group":entry.group,
                    "preview":preview,
                    "source":source.map(|(id,_)|id.get()),"selected":index==palette.selected(),
                    "execution_authority":false,
                    "can_enter":entry_ref.is_some() || index==palette.selected() && (palette.can_enter_directory() || palette.can_enter_command_group())}));
                if let Some((target, locator)) = entry.runtime_target()
                    && self
                        .cache
                        .node(target)
                        .is_some_and(|node| node.backend_locator == *locator)
                    && !document::secret_source(&self.cache, target)
                {
                    let operations: Vec<_> = inventory
                        .iter()
                        .filter(|op| {
                            op["target"] == json!(target.get()) && op["agent_invocable"] == true
                        })
                        .cloned()
                        .collect();
                    visible.push(
                        json!({"palette_selected":index==palette.selected(),"palette_index":index,
                        "target":target.get(),"label":entry.label,"operations":operations}),
                    );
                }
            }
            json!({"query":palette.query(),"selected_index":palette.selected(),
                "match_basis":if palette.has_word_suggestions(){"shared_query_words"}else{"literal_text"},
                "entries":palette.entries().len(),"visible_indices":range,
                "selected_label":selected.map(|entry| &entry.label),
                "mode":if palette.directory_active(){"public_source_directory"}else{"search_or_commands"},
                "path":palette.directory_path_labels(),"rows":rows,
                "can_enter":palette.can_enter_directory() || palette.can_enter_command_group(),"can_leave":palette.can_leave_directory() || palette.can_leave_command_group(),
                "has_next_page":palette.can_page_results(true),"has_previous_page":palette.can_page_results(false),
                "coverage":"current Human result rows only; source directory grants no execution"})
        });
        self.published_directory = Some((self.document.observation.observation_id, published_refs));
        let focused = self
            .command_palette
            .is_none()
            .then(|| {
                self.content_view
                    .is_none()
                    .then(|| self.focus.current())
                    .flatten()
            })
            .flatten()
            .and_then(|id| self.scene.element(id))
            .and_then(|element| {
                let binding = element.binding.as_ref()?;
                let discovery = focused_operation_discovery(
                    &self.cache,
                    &self.scopes,
                    &self.document,
                    binding,
                )?;
                Some(json!({"scene":element.id.get(),"label":element.label(),
                "target":binding.runtime_id.get(),"operation_discovery":discovery}))
            });
        let reader = self.content_view.as_ref().map(|v| {
            json!({"root":v.root.get(),
            "mode":format!("{:?}",v.mode),"position":v.position.get(),"line_offset":v.reader_scroll,
            "query":v.query,"matches":v.results.len(),"selected_result":v.result_selected,
            "headings":self.content.model(v.root).map(|m|m.navigation.headings.len()),
            "coverage":"public indexed content; current Human viewport only"})
        });
        let region_sources = if self.command_palette.is_none() && self.content_view.is_none() {
            self.layout_analysis
                .as_ref()
                .and_then(|layout| {
                    layout
                        .plan
                        .regions
                        .iter()
                        .find(|region| Some(region.id) == self.active_region)
                })
                .map(|region| {
                    region_public_roots(
                        &region.presentation.source_nodes,
                        &self.cache,
                        &self.scopes,
                        &self.document,
                    )
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut actions = vec![
            "next_control",
            "previous_control",
            "scroll_down",
            "scroll_up",
            "open_commands",
            "find_command",
            "open_actions",
            "find_action",
            "find_relations",
            "find_control",
            "open_reader",
            "open_changes",
        ];
        if let Some(view) = &self.content_view {
            actions.extend(["close_reader", "open_outline", "find_text"]);
            if (view.mode == ContentViewMode::Search && !view.results.is_empty())
                || (view.mode == ContentViewMode::Outline
                    && self
                        .content
                        .model(view.root)
                        .is_some_and(|m| !m.navigation.headings.is_empty()))
            {
                actions.push("choose_content");
            }
        } else {
            actions.extend([
                "next_region",
                "previous_region",
                "next_pane",
                "previous_pane",
                "close_commands",
            ]);
        }
        if let Some(palette) = self.command_palette.as_ref() {
            if self
                .published_directory
                .as_ref()
                .is_some_and(|(_, entries)| !entries.is_empty())
            {
                actions.push("enter_group");
            }
            if palette.can_enter_command_group() && !actions.contains(&"enter_group") {
                actions.push("enter_group");
            }
            if palette.can_leave_directory() || palette.can_leave_command_group() {
                actions.push("leave_group");
            }
            if palette.can_page_results(true) {
                actions.push("next_page");
            }
            if palette.can_page_results(false) {
                actions.push("previous_page");
            }
        }
        let browse = if self
            .command_palette
            .as_ref()
            .is_some_and(|p| p.directory_active())
        {
            "Public actions directory: enter_group uses a current row entry_ref; leave_group and paging are available only when listed in actions. GUI operations require separate execute."
        } else if self.command_palette.is_some() {
            "Commands: enter_group without entry_ref enters only the currently selected group when advertised; next_control selects another row. No GUI write. Use open_actions for the public operation directory."
        } else {
            "Use open_actions to browse public operations or open_commands to browse shared commands. No group navigation is available until advertised by the opened view."
        };
        Ok(json!({"version":"gui2tui.agent.tui-text.experimental.v46",
            "observation_id":observed.data["observation_id"],
            "session":observed.data["session"],"generation":observed.data["generation"],
            "interaction_scope":observed.data["interaction_scope"],
            "coverage":"human_viewport_only; offscreen, folded and other content may be absent",
            "complete_document":false,"columns":width,"rows":height,
            "text":lines.join("\n"),"visible_bindings":visible,
            "feedback_refs":self.changes.inline_source_refs(ratatui::layout::Rect::new(0,0,width,height)),
            "visible_public_sources":visible_sources,
            "current_region_public_sources":region_sources,
            "scope_surface_public_sources":scope_surface_public_sources(&self.cache, &self.scopes, &self.document),
            "focused":focused,"palette":palette_state,"reader":reader,
            "changes":{"open":false,"count":self.changes.count(),"execution_authority":false,
                "memory":self.changes.memory_summary(),"query":self.changes.relation_query,
                                "inline_text":lines[usize::from(self.changes.content_area(ratatui::layout::Rect::new(0,0,width,height)).height)..].join("\n")},
            "navigation_tools":{"command":"tui_navigate",
                "actions":actions,
                "search_scopes":{
                    "find_control":"current built Human TUI scene focusable labels and region context; not the whole AX tree or unexpanded public operation inventory",
                    "find_action":"current scope published public operations, including sources outside the current TUI scene; not future or unexposed controls",
                    "find_command":"current public Human command palette; not all AX objects",
                    "find_relations":"Desired transition: query=role:<public-role> showing:true|false OR checked:true|false. Searches historical effects across observed scopes, no executable historical IDs; currently_discoverable=false requires current public scope navigation before find_action. Ordinary text query searches local session and explicitly loaded read-only prior exploration (historical context may differ): current public names, action labels, roles and TUI regions; historical control discovery through current public entrances; related past actions and observed changes, paged; not causality or executable IDs"},
                "parameter_rules":{"open_actions/open_commands":"context requires a nonempty query; omit query AND context to open the unfiltered directory/palette"},
                "reader":"open_reader(query/context optional) selects current public content; find_text searches locally; choose_content follows the selected outline/search result; all read-only",
                "browse":browse,
                "find":"query/context search public label/title/path text; non-exact ignores whitespace; word suggestions are not equivalence and require choosing a public label; exact preserves whitespace; max_steps (1..256); focuses only; never activates"},
            "execution_authority":"existing G2T current observation and operation registry only"}))
    }

    /// Capture before fresh acquisition so a row index can never be rebound.
    pub fn agent_capture_directory_selection(
        &self,
        observed: &AgentObservation,
        entry_ref: &str,
    ) -> Result<crate::tui::palette::DirectorySelection, String> {
        if observed.data["session"] != json!(self.runtime.id)
            || observed.data["generation"] != json!(self.runtime.generation())
        {
            return Err("Published directory owner changed".into());
        }
        let (id, entries) = self
            .published_directory
            .as_ref()
            .ok_or("No published directory page")?;
        if observed.data["observation_id"] != json!(id) {
            return Err("Directory reference is not from the current published observation".into());
        }
        entries.get(entry_ref).cloned().ok_or_else(|| {
            "Directory reference is missing, stale or outside the published page".into()
        })
    }

    pub async fn agent_observe_document(
        &mut self,
        observation_id: u64,
    ) -> Result<AgentObservation, String> {
        let cancel = self.refresh_cancel.clone();
        let ticket = self
            .runtime
            .begin(
                crate::runtime::OperationKind::SnapshotAcquisition,
                cancel.clone(),
            )
            .map_err(|e| e.to_string())?;
        let result = self
            .collect_complete_document(observation_id, &cancel)
            .await;
        // Complete before publishing cache, scope, document or an executable ID.
        self.runtime.complete(&ticket).map_err(|e| e.to_string())?;
        let (cache, scopes, document, mut timings) = result?;
        self.cache = cache;
        self.scopes = scopes;
        self.changes.update(&document);
        self.document = document;
        self.content.adopt_document(
            &self.cache,
            &self.document.content,
            &self.document.tables,
            &self.document.virtual_collections,
        );
        let reader_started = Instant::now();
        if self.content_view.is_some() || self.content_return.is_some() {
            let ticket = self
                .runtime
                .begin(
                    crate::runtime::OperationKind::SnapshotAcquisition,
                    cancel.clone(),
                )
                .map_err(|e| e.to_string())?;
            self.agent_reconcile_reader().await;
            self.runtime.complete(&ticket).map_err(|e| e.to_string())?;
        }
        timings["tui_reader_refresh_ms"] = json!(reader_started.elapsed().as_secs_f64() * 1000.0);
        let export_started = Instant::now();
        let refs = self
            .document
            .nodes
            .values()
            .map(|node| {
                self.runtime
                    .source_locator_ref(&node.backend_locator)
                    .map(|reference| (node.runtime_id, reference))
            })
            .collect::<Option<BTreeMap<_, _>>>()
            .ok_or("Current public source identities are unavailable")?;
        let mut data = document::wire::to_agent_document_with_source_refs(&self.document, &refs)
            .map_err(str::to_owned)?;
        timings["agent_value_export_ms"] = json!(export_started.elapsed().as_secs_f64() * 1000.0);
        data["timings"] = timings;
        self.document_agent_observation(data)
    }

    async fn collect_complete_document(
        &self,
        observation_id: u64,
        cancel: &crate::modality::CancellationToken,
    ) -> Result<(SemanticCache, InteractionScopes, TuiDocument, Value), String> {
        let started = Instant::now();
        let mut identity = document_identity(&self.runtime, observation_id);
        let bootstrap = load_snapshot(
            &self.backend,
            &self.application_locator,
            self.inspect_options,
            BootstrapStrategy::Walk,
        )
        .await
        .map_err(|e| e.to_string())?;
        if !self
            .runtime
            .validates_application(&bootstrap.root.backend_locator)
        {
            return Err("Application generation changed".into());
        }
        let discovery_ms = started.elapsed().as_secs_f64() * 1000.0;
        let arena_started = Instant::now();
        let mut cache = self.cache.clone();
        cache
            .full_refresh(bootstrap.root)
            .map_err(|e| e.to_string())?;
        let arena_ms = arena_started.elapsed().as_secs_f64() * 1000.0;
        let qualification_started = Instant::now();
        qualify_complete_text_capabilities(&self.backend, &mut cache).await;
        let qualification_ms = qualification_started.elapsed().as_secs_f64() * 1000.0;
        let relations_started = Instant::now();
        let mut relation_rpcs = 0;
        let mut unavailable = 0;
        // Scope boundary relations establish popup ownership before materializing
        // content. Each newly legal source is then queried, without a set cap.
        let scopes = loop {
            if cancel.is_cancelled() {
                return Err("Document observation cancelled".into());
            }
            let scopes = InteractionScopes::analyze(
                &cache,
                &crate::semantic::RelationalSemanticGraph::new(&cache),
            );
            let mut pending: Vec<_> = cache
                .nodes()
                .filter(|n| {
                    !document::secret_source(&cache, n.runtime_id)
                        && (scopes.allows_node(n.runtime_id)
                            || scopes
                                .scope(crate::transcompile::InteractionScopeId(n.runtime_id))
                                .is_some())
                        && matches!(
                            cache.relation_state(n.runtime_id),
                            Some(RelationState::Unknown)
                        )
                })
                .map(|n| n.runtime_id)
                .collect();
            pending.sort();
            if pending.is_empty() {
                break scopes;
            }
            // Bound existing relation workers, while draining every source.
            for chunk in pending.chunks(32) {
                if cancel.is_cancelled() {
                    return Err("Document observation cancelled".into());
                }
                let metrics = self.backend.enrich_relations(&mut cache, chunk).await;
                relation_rpcs += metrics.rpc_count;
                unavailable += metrics.unavailable_nodes;
                // A failed worker must not leave an Unknown node in a retry loop.
                for id in chunk {
                    if matches!(cache.relation_state(*id), Some(RelationState::Unknown)) {
                        let _ = cache.mark_relations_unavailable(*id);
                    }
                }
            }
        };
        let relations_ms = relations_started.elapsed().as_secs_f64() * 1000.0;
        let selection_started = Instant::now();
        enrich_choice_selections(&self.backend, &mut cache, Some(cancel)).await;
        if cancel.is_cancelled() {
            return Err("Document observation cancelled".into());
        }
        let selection_ms = selection_started.elapsed().as_secs_f64() * 1000.0;
        let (reads, text_metrics) =
            crate::content::materialize::read_public_texts(&self.backend, &cache, &scopes, cancel)
                .await?;
        let values_started = Instant::now();
        let mut values = BTreeMap::new();
        let mut value_sources: Vec<_> = cache
            .nodes()
            .filter(|n| {
                scopes.allows_node(n.runtime_id)
                    && !document::secret_source(&cache, n.runtime_id)
                    && n.debug.interfaces.iter().any(|i| i == "Value")
            })
            .map(|n| (n.runtime_id, n.backend_locator.clone()))
            .collect();
        value_sources.sort_by_key(|(id, _)| *id);
        for (id, locator) in value_sources {
            if cancel.is_cancelled() {
                return Err("Document observation cancelled".into());
            }
            let domain = match self.backend.read_public_value_domain(&locator).await {
                Ok((current, min, max, step))
                    if [current, min, max, step].iter().all(|v| v.is_finite()) =>
                {
                    ValueDomain::Known {
                        current,
                        min,
                        max,
                        step,
                    }
                }
                _ => ValueDomain::Unavailable,
            };
            values.insert(id, domain);
        }
        let values_ms = values_started.elapsed().as_secs_f64() * 1000.0;
        let metadata_started = Instant::now();
        let mut metadata = BTreeMap::new();
        // Text defaults also belong to public editable/paragraph sources that
        // expose no Document interface. Keep acquisition in the same probe path.
        let mut metadata_sources: Vec<_> = cache.nodes().map(|node| node.runtime_id).collect();
        metadata_sources.sort();
        for id in &metadata_sources {
            let node = cache.node(*id).expect("source root");
            if !scopes.allows_node(*id)
                || document::secret_source(&cache, *id)
                || !node
                    .debug
                    .interfaces
                    .iter()
                    .any(|i| i == "Document" || i == "Text")
            {
                continue;
            }
            if cancel.is_cancelled() {
                return Err("Document observation cancelled".into());
            }
            let read = match self.backend.probe_document(&node.backend_locator).await {
                Ok(probe) => MetadataRead::Known(probe),
                Err(BackendError::SecretContentDisabled(_)) => {
                    return Err("Document became sensitive; observe again".into());
                }
                Err(_) => MetadataRead::Unavailable,
            };
            metadata.insert(*id, read);
        }
        let metadata_ms = metadata_started.elapsed().as_secs_f64() * 1000.0;

        if cancel.is_cancelled() {
            return Err("Document observation cancelled".into());
        }
        let table_started = Instant::now();
        let table_positions = collect_table_positions(&self.backend, &cache, cancel)
            .await
            .map_err(|e| e.to_string())?;
        let table_positions_ms = table_started.elapsed().as_secs_f64() * 1000.0;
        let public_apps = self
            .backend
            .applications()
            .await
            .map_err(|_| "Application owner check failed".to_owned())?;
        if !public_apps
            .iter()
            .any(|app| app.backend_locator == self.application_locator)
        {
            return Err("Application owner disappeared".into());
        }
        identity.finished_at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let organize_started = Instant::now();
        let operations = document::public_operations(&cache, &scopes, &values);
        let roots = crate::content::ContentCatalog::document_roots(&cache);
        let mut document = document::build_document(&DocumentInput {
            observation: identity,
            cache: &cache,
            scopes: &scopes,
            redacted: &Default::default(),
            text_reads: &reads,
            value_domains: &values,
            metadata_reads: &metadata,
            table_positions: &table_positions,
            content_roots: &roots,
            operations: &operations,
        })
        .map_err(|e| e.to_string())?;
        let annotation_started = Instant::now();
        document::annotations::apply(&mut document, self.decision_annotation_mode);
        let annotation_ms = annotation_started.elapsed().as_secs_f64() * 1000.0;
        let organization_ms = organize_started.elapsed().as_secs_f64() * 1000.0;
        let timings = json!({"ax_walk_ms":discovery_ms,"ax_walk_read_groups":bootstrap.metrics.walk,"arena_ms":arena_ms,"capability_qualification_ms":qualification_ms,
            "selection_ms":selection_ms,"relations_ms":relations_ms,"relation_requests":relation_rpcs,"relations_unavailable":unavailable,
            "full_text":text_metrics,"value_domains_ms":values_ms,"document_metadata_ms":metadata_ms,"value_sources":values.len(),
            "table_positions_ms":table_positions_ms,"table_position_sources":table_positions.len(),"shared_organization_ms":organization_ms,"human_scene_layout_ms":0,"human_scene_layout_performed":false,
            "collection_and_organization_ms":started.elapsed().as_secs_f64()*1000.0,
            "decision_annotations_ms":annotation_ms,"provider_model_decision_ms":null});
        Ok((cache, scopes, document, timings))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::semantic::{DebugInfo, RelationalSemanticGraph, SemanticNode, TextInputKind};
    use std::collections::HashSet;

    fn fixture(modal: bool) -> (SemanticCache, InteractionScopes, TuiDocument, SceneBinding) {
        let node = |path: &str, role, kind| SemanticNode {
            runtime_id: RuntimeNodeId::new(0),
            backend_locator: BackendLocator::new(":1.70", path),
            index_in_parent: None,
            role,
            name: None,
            description: None,
            value: None,
            text_input_kind: kind,
            states: vec![SemanticState::Enabled],
            actions: Vec::new(),
            capabilities: vec![SemanticCapability::EditComplexText],
            children: Vec::new(),
            truncations: Vec::new(),
            debug: DebugInfo::default(),
        };
        let mut root = node("/window", SemanticRole::Window, None);
        root.capabilities.clear();
        let public = node("/body", SemanticRole::TextInput, Some(TextInputKind::Plain));
        let mut password = node(
            "/password",
            SemanticRole::TextInput,
            Some(TextInputKind::Password),
        );
        let mut child = node("/password/child", SemanticRole::TextInput, None);
        child.name = Some("secret-marker".into());
        password.children.push(child);
        let mut surface = node("/status", SemanticRole::StatusBar, None);
        surface.capabilities.clear();
        surface.debug.interfaces = vec!["Accessible".into(), "Component".into()];
        let mut secret_surface = surface.clone();
        secret_surface.backend_locator = BackendLocator::new(":1.70", "/password/status");
        password.children.push(secret_surface);
        let mut label = node("/status/label", SemanticRole::Label, None);
        label.name = Some("Encoding: UTF-8   Lines: 24".into());
        label.states.push(SemanticState::Other("showing".into()));
        surface.children.push(label);
        root.children = vec![public, password, surface];
        if modal {
            let mut dialog = node("/dialog", SemanticRole::Dialog, None);
            dialog.states.extend([
                SemanticState::Other("modal".into()),
                SemanticState::Other("showing".into()),
                SemanticState::Other("visible".into()),
            ]);
            root.children.push(dialog);
        }
        let cache = SemanticCache::from_snapshot(root).unwrap();
        let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
        let target = cache
            .runtime_id(&BackendLocator::new(":1.70", "/body"))
            .unwrap();
        let operations = document::public_operations(&cache, &scopes, &BTreeMap::new());
        let document = document::build_document(&DocumentInput {
            observation: document::DocumentObservation {
                session: crate::runtime::RuntimeSessionId::default(),
                generation: crate::runtime::ApplicationGenerationId(1),
                observation_id: 1,
                started_at_ms: 1,
                finished_at_ms: 1,
            },
            cache: &cache,
            scopes: &scopes,
            redacted: &HashSet::new(),
            text_reads: &BTreeMap::new(),
            value_domains: &BTreeMap::new(),
            metadata_reads: &BTreeMap::new(),
            table_positions: &BTreeMap::new(),
            content_roots: &[],
            operations: &operations,
        })
        .unwrap();
        let binding = SceneBinding {
            runtime_id: target,
            backend_locator: cache.node(target).unwrap().backend_locator.clone(),
            semantic_role: SemanticRole::TextInput,
            actions: Vec::new(),
            capability: InteractionCapability::BrowseContent,
            default_intent: UiIntent::BeginRead,
        };
        (cache, scopes, document, binding)
    }

    #[test]
    fn selected_region_context_keeps_only_public_roots_and_respects_modality() {
        let (cache, scopes, doc, binding) = fixture(false);
        let root = cache
            .runtime_id(&BackendLocator::new(":1.70", "/window"))
            .unwrap();
        let secret = cache
            .runtime_id(&BackendLocator::new(":1.70", "/password/child"))
            .unwrap();
        assert_eq!(
            region_public_roots(&[binding.runtime_id], &cache, &scopes, &doc),
            vec![binding.runtime_id.get()]
        );
        assert_eq!(
            region_public_roots(
                &[
                    root,
                    binding.runtime_id,
                    secret,
                    root,
                    RuntimeNodeId::new(u64::MAX)
                ],
                &cache,
                &scopes,
                &doc
            ),
            vec![root.get()]
        );
        let mut gap = doc.clone();
        let middle = RuntimeNodeId::new(1000);
        let mut intermediate = gap.nodes[&root].clone();
        intermediate.runtime_id = middle;
        intermediate.parent = Some(root);
        gap.nodes.insert(middle, intermediate);
        gap.nodes.get_mut(&binding.runtime_id).unwrap().parent = Some(middle);
        assert_eq!(
            region_public_roots(&[root, binding.runtime_id], &cache, &scopes, &gap),
            vec![root.get()]
        );
        let (cache, scopes, doc, binding) = fixture(true);
        assert!(region_public_roots(&[binding.runtime_id], &cache, &scopes, &doc).is_empty());
    }

    #[test]
    fn status_feedback_uses_only_current_public_showing_labels() {
        let (cache, _, mut doc, _) = fixture(false);
        let id = |p| cache.runtime_id(&BackendLocator::new(":1.70", p)).unwrap();
        let bar = id("/status");
        let label = id("/status/label");
        let feedback = |doc: &TuiDocument| {
            let mut changes = crate::tui::changes::Changes::default();
            changes.update(doc);
            changes
                .lines()
                .into_iter()
                .find(|s| s.starts_with("Current StatusBar"))
                .unwrap()
        };
        assert!(!feedback(&doc).contains("Encoding:"));
        doc.nodes
            .get_mut(&bar)
            .unwrap()
            .states
            .push(SemanticState::Other("showing".into()));
        assert!(feedback(&doc).contains("AX labels: Encoding: UTF-8   Lines: 24"));
        doc.nodes.get_mut(&label).unwrap().states.clear();
        assert!(!feedback(&doc).contains("Encoding:"));
    }

    #[test]
    fn scope_surface_context_keeps_hidden_state_but_excludes_secret_stale_and_modal_sources() {
        let (cache, scopes, doc, _) = fixture(false);
        let source = cache
            .runtime_id(&BackendLocator::new(":1.70", "/status"))
            .unwrap();
        assert_eq!(
            scope_surface_public_sources(&cache, &scopes, &doc),
            vec![source.get()]
        );
        let wire = document::wire::to_agent_document(&doc);
        let row = wire["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == source.get())
            .unwrap();
        assert_eq!(row["showing_state"]["status"], "known");
        assert_eq!(row["showing_state"]["value"], false);
        let mut boundary = doc.clone();
        boundary.boundary_nodes.insert(source);
        assert!(scope_surface_public_sources(&cache, &scopes, &boundary).is_empty());
        let mut stale = doc.clone();
        stale.nodes.get_mut(&source).unwrap().backend_locator =
            BackendLocator::new(":1.70", "/other");
        assert!(scope_surface_public_sources(&cache, &scopes, &stale).is_empty());
        let (cache, scopes, doc, _) = fixture(true);
        assert!(scope_surface_public_sources(&cache, &scopes, &doc).is_empty());
    }

    #[test]
    fn focus_discovery_reuses_human_operations_without_callable_ids() {
        let (cache, scopes, doc, binding) = fixture(false);
        let hint = focused_operation_discovery(&cache, &scopes, &doc, &binding).unwrap();
        assert_eq!(hint["execution_authority"], false);
        let queries = hint["find_action_queries"].as_array().unwrap();
        assert_eq!(queries.len(), 1);
        assert_eq!(queries[0]["kind"], "replace_text");
        assert_eq!(queries[0]["multiline"], true);
        assert_eq!(queries[0]["parameter"], "text");
        assert_eq!(queries[0]["exact"], true);
        let expected = public_action_entries_for_document(&doc)
            .into_iter()
            .find(|entry| {
                entry.0 == binding.runtime_id
                    && matches!(
                        entry.3,
                        crate::tui::palette::PublicOperation::EditText { .. }
                    )
            })
            .unwrap()
            .2;
        assert_eq!(queries[0]["query"], expected);
        assert!(!hint.to_string().contains("op-"));
        assert!(!hint.to_string().contains("secret-marker"));
    }

    #[test]
    fn focus_discovery_rejects_stale_missing_secret_and_modal_targets() {
        let (cache, scopes, doc, binding) = fixture(false);
        let mut invalid = binding.clone();
        invalid.backend_locator = BackendLocator::new(":1.70", "/different");
        assert!(focused_operation_discovery(&cache, &scopes, &doc, &invalid).is_none());
        invalid.runtime_id = RuntimeNodeId::new(u64::MAX);
        assert!(focused_operation_discovery(&cache, &scopes, &doc, &invalid).is_none());
        for path in ["/password", "/password/child"] {
            invalid.runtime_id = cache
                .runtime_id(&BackendLocator::new(":1.70", path))
                .unwrap();
            invalid.backend_locator = cache
                .node(invalid.runtime_id)
                .unwrap()
                .backend_locator
                .clone();
            assert!(focused_operation_discovery(&cache, &scopes, &doc, &invalid).is_none());
        }
        let (cache, scopes, doc, binding) = fixture(true);
        assert!(!scopes.allows_node(binding.runtime_id));
        assert!(focused_operation_discovery(&cache, &scopes, &doc, &binding).is_none());
    }
    #[test]
    fn shared_archive_survives_restart_without_exporting_execution_identity() {
        let (_, _, mut doc, binding) = fixture(false);
        doc.nodes
            .retain(|_, n| !n.backend_locator.encode().contains("password"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("graph.json");
        doc.operations.push(document::DocumentOperation {
            id: "fresh-test-operation".into(),
            target: binding.runtime_id,
            locator: binding.backend_locator.clone(),
            operation: crate::tui::palette::PublicOperation::Action("Inspect".into()),
            parameter_domain: document::ParameterDomain::None,
        });
        let mut changes = crate::tui::changes::Changes::default();
        changes.update(&doc);
        changes.attach_store(&path, "isolated-fixture-v1").unwrap();
        let id = changes
            .begin_operation(&binding.backend_locator.encode(), "Inspect")
            .unwrap();
        let disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(disk["memory"]["version"], "gui2tui.read-only-experience.v8");
        assert!(disk["memory"].get("progress").is_none());
        changes.finish_operation(id, "accepted");
        doc.observation.observation_id += 1;
        changes.update(&doc);
        let old = json!({"version":"gui2tui.read-only-experience.v2","observations":[],"discoveries":[{"entrance":{"label":"Open","role":"Button","action":"Press","delivery":"accepted"},"controls":["Child"]}]});
        changes.import_experience(old.clone()).unwrap();
        changes.import_experience(old).unwrap();
        assert_eq!(
            changes.export_experience()["discoveries"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        drop(changes);
        doc.observation.generation.0 += 1;
        doc.observation.observation_id += 1;
        let mut next = crate::tui::changes::Changes::default();
        next.update(&doc);
        next.attach_store(&path, "isolated-fixture-v1").unwrap();
        assert_eq!(
            next.export_experience()["discoveries"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains(&binding.backend_locator.encode())
        );
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("secret-marker")
        );
        // A generation restart must not silently attach an archive to a new process.
        doc.observation.generation.0 += 1;
        next.update(&doc);
        assert_eq!(next.memory_summary()["persistence"]["attached"], false);
    }

    #[test]
    fn shared_changes_use_public_document_operations_and_exclude_secret_descendants() {
        let (_, _, mut doc, binding) = fixture(false);
        let mut changes = crate::tui::changes::Changes::default();
        changes.update(&doc);
        doc.observation.observation_id += 1;
        doc.operations.push(document::DocumentOperation {
            id: "current-operation".into(),
            target: binding.runtime_id,
            locator: binding.backend_locator.clone(),
            operation: crate::tui::palette::PublicOperation::Action("Public new action".into()),
            parameter_domain: document::ParameterDomain::None,
        });
        changes.update(&doc);
        let text = changes.lines().join("\n");
        assert!(text.contains("Now advertised:"));
        assert!(text.contains("Public new action"));
        assert!(!text.contains("secret-marker"));
        assert!(!text.contains("current-operation"));
        doc.boundary_nodes.insert(binding.runtime_id);
        doc.operations
            .retain(|operation| operation.target != binding.runtime_id);
        doc.observation.observation_id += 1;
        changes.update(&doc);
        assert!(!changes.lines().join("\n").contains("Public new action"));
    }
}
