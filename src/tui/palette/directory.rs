//! Presentation-only directory over the same public sources and operations.
use super::*;
use crate::{
    semantic::{SemanticCache, TextInputKind},
    transcompile::{
        InteractionScopes,
        document::{self, TuiDocument},
    },
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DirectorySource {
    pub source: RuntimeNodeId,
    pub locator: BackendLocator,
    pub parent: Option<BackendLocator>,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PublicDirectory {
    pub owner: (
        crate::runtime::RuntimeSessionId,
        crate::runtime::ApplicationGenerationId,
        Option<BackendLocator>,
    ),
    pub nodes: HashMap<BackendLocator, DirectorySource>,
}

impl PublicDirectory {
    pub fn build(
        doc: &TuiDocument,
        cache: &SemanticCache,
        scopes: &InteractionScopes,
        actions: &[PaletteEntry],
    ) -> Self {
        let scope_root = doc
            .scopes
            .iter()
            .find(|s| s.id == doc.invocable_scope)
            .and_then(|s| doc.nodes.get(&s.root))
            .map(|n| n.backend_locator.clone());
        let public = |id: RuntimeNodeId| {
            scopes.allows_node(id)
                && doc.nodes.get(&id).is_some_and(|n| {
                    !doc.boundary_nodes.contains(&id)
                        && n.text_input_kind != Some(TextInputKind::Password)
                        && !document::secret_source(cache, id)
                })
        };
        // Reuse the existing Rust command grouping, not guessed menu effects.
        fn groups(group: &CommandGroup, out: &mut BTreeMap<RuntimeNodeId, String>) {
            out.insert(group.source, group.label.clone());
            for child in &group.children {
                if let CommandEntry::Group(group) = child {
                    groups(group, out);
                }
            }
        }
        let mut candidates = BTreeMap::new();
        groups(&doc.commands.root, &mut candidates);
        candidates.retain(|id, _| {
            public(*id) && scope_root.as_ref() != Some(&doc.nodes[id].backend_locator)
        });
        let group_sources: HashSet<_> = candidates.keys().copied().collect();
        for action in actions {
            if let Some((id, locator)) = action.runtime_target()
                && public(id)
                && doc.nodes[&id].backend_locator == *locator
            {
                candidates.entry(id).or_insert_with(|| action.title.clone());
            }
        }
        let mut nodes = HashMap::new();
        for (id, title) in &candidates {
            let node = &doc.nodes[id];
            let mut parent = node.parent;
            let mut seen = BTreeSet::new();
            let mut owner = None;
            while let Some(id) = parent {
                if !seen.insert(id) {
                    break;
                }
                let Some(ancestor) = doc.nodes.get(&id) else {
                    break;
                };
                if group_sources.contains(&id) {
                    owner = Some(ancestor.backend_locator.clone());
                    break;
                }
                parent = ancestor.parent;
            }
            nodes.insert(
                node.backend_locator.clone(),
                DirectorySource {
                    source: *id,
                    locator: node.backend_locator.clone(),
                    parent: owner,
                    title: title.clone(),
                },
            );
        }
        // Keep only paths to original operations; never drop an operation because
        // its GUI menu is not Showing. All such state remains in the source facts.
        let mut keep = HashSet::new();
        for action in actions {
            if let Some((_, locator)) = action.runtime_target() {
                let mut current = Some(locator);
                let mut seen = HashSet::new();
                while let Some(locator) = current {
                    if !seen.insert(locator.clone()) {
                        break;
                    }
                    let Some(node) = nodes.get(locator) else {
                        break;
                    };
                    keep.insert(locator.clone());
                    current = node.parent.as_ref();
                }
            }
        }
        nodes.retain(|locator, _| keep.contains(locator));
        Self {
            owner: (
                doc.observation.session.clone(),
                doc.observation.generation,
                scope_root,
            ),
            nodes,
        }
    }

    pub fn valid_path(&self, path: &[BackendLocator]) -> bool {
        let mut parent = None;
        for locator in path {
            let Some(node) = self.nodes.get(locator) else {
                return false;
            };
            if node.parent.as_ref() != parent {
                return false;
            }
            parent = Some(locator);
        }
        true
    }

    pub fn entries(&self, path: &[BackendLocator], actions: &[PaletteEntry]) -> Vec<PaletteEntry> {
        let parent = path.last();
        let mut entries: Vec<_> = actions
            .iter()
            .filter(|entry| {
                entry
                    .runtime_target()
                    .is_some_and(|(_, locator)| Some(locator) == parent)
            })
            .cloned()
            .collect();
        let mut children: Vec<_> = self
            .nodes
            .values()
            .filter(|node| node.parent.as_ref() == parent)
            .collect();
        // Semantic source order, not application-specific ranking or goal filtering.
        children.sort_by_key(|node| node.source);
        entries.extend(children.into_iter().map(|node| PaletteEntry {
            label: format!("{} ›", node.title),
            title: node.title.clone(),
            group: true,
            target: None,
            group_index: None,
            action: None,
            action_presentation: None,
            target_context: None,
            action_evidence: vec![],
            section: None,
            suggestion_basis: None,
            public_description: None,
            browse_target: Some((node.source, node.locator.clone())),
        }));
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        semantic::{
            DebugInfo, RelationalSemanticGraph, SemanticAction, SemanticCapability, SemanticNode,
            SemanticRole, SemanticState,
        },
        transcompile::document::{DocumentInput, DocumentObservation},
    };

    fn fixture(
        extra: bool,
    ) -> (
        SemanticCache,
        InteractionScopes,
        TuiDocument,
        CommandPalette,
    ) {
        fn node(
            path: &str,
            role: SemanticRole,
            name: &str,
            children: Vec<SemanticNode>,
        ) -> SemanticNode {
            SemanticNode {
                runtime_id: RuntimeNodeId::new(0),
                backend_locator: BackendLocator::new(":1.70", path),
                index_in_parent: None,
                role,
                name: Some(name.into()),
                description: None,
                value: None,
                text_input_kind: None,
                states: vec![SemanticState::Enabled],
                actions: vec![SemanticAction {
                    index: 0,
                    name: "click".into(),
                    description: None,
                    keybinding: None,
                }],
                capabilities: Vec::new(),
                children,
                truncations: Vec::new(),
                debug: DebugInfo::default(),
            }
        }
        let mut items = vec![node(
            "/preferences",
            SemanticRole::MenuItem,
            "Preferences",
            vec![],
        )];
        if extra {
            items.insert(
                0,
                node("/new", SemanticRole::MenuItem, "Preferences", vec![]),
            );
        }
        let menu = node(
            "/menus",
            SemanticRole::MenuBar,
            "Menus",
            vec![node("/edit", SemanticRole::Menu, "Edit", items)],
        );
        let mut body = node("/body", SemanticRole::TextInput, "Body", vec![]);
        body.capabilities = vec![SemanticCapability::EditComplexText];
        body.text_input_kind = Some(TextInputKind::Plain);
        let wrapper = node("/wrapper", SemanticRole::Container, "", vec![body]);
        let mut secret = node(
            "/password",
            SemanticRole::TextInput,
            "secret-parent",
            vec![node(
                "/password/child",
                SemanticRole::Button,
                "secret-child",
                vec![],
            )],
        );
        secret.text_input_kind = Some(TextInputKind::Password);
        let mut root = node(
            "/window",
            SemanticRole::Window,
            "Window",
            vec![menu, wrapper, secret],
        );
        root.actions.clear();
        let cache = SemanticCache::from_snapshot(root).unwrap();
        let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
        let operations =
            document::public_operations(&cache, &scopes, &std::collections::BTreeMap::new());
        let doc = document::build_document(&DocumentInput {
            observation: DocumentObservation {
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
        let actions = doc
            .operations
            .iter()
            .map(|op| {
                (
                    op.target,
                    op.locator.clone(),
                    doc.operation_label(op.target).unwrap().display_label,
                    op.operation.clone(),
                )
            })
            .collect();
        let mut palette =
            CommandPalette::public_actions(doc.commands.clone(), scopes.active(), actions);
        palette.configure_public_directory(&doc, &cache, &scopes);
        (cache, scopes, doc, palette)
    }

    fn enter(palette: &mut CommandPalette, path: &str) {
        palette.selected = palette
            .entries
            .iter()
            .position(|entry| {
                entry
                    .browse_target
                    .as_ref()
                    .is_some_and(|(_, locator)| *locator == BackendLocator::new(":1.70", path))
            })
            .expect(path);
        palette.enter_directory().unwrap();
    }

    #[test]
    fn direct_previews_share_human_details_without_invocation_or_secret_sources() {
        let (_, _, _, palette) = fixture(false);
        let before = palette.clone();
        for (index, row) in palette.entries().iter().enumerate() {
            let Some(preview) = palette.directory_preview_labels(index) else {
                continue;
            };
            assert!(!preview.join("\n").contains("secret"));
            let mut entered = palette.clone();
            entered.selected = index;
            entered.enter_directory().unwrap();
            assert_eq!(
                preview,
                entered
                    .entries()
                    .iter()
                    .map(PaletteEntry::short_label)
                    .collect::<Vec<_>>()
            );
            let detail = detail_with_preview(row, Some(&preview));
            for label in &preview {
                assert!(detail.contains(label));
            }
            assert!(row.runtime_target().is_none());
        }
        assert_eq!(palette, before);
    }

    #[test]
    fn directory_preserves_every_operation_and_excludes_secret_subtrees() {
        let (_, _, doc, mut palette) = fixture(false);
        let expected = palette.public_actions.clone().unwrap();
        let body =
            &palette.directory.as_ref().unwrap().nodes[&BackendLocator::new(":1.70", "/body")];
        assert_ne!(
            body.parent.as_ref(),
            Some(&BackendLocator::new(":1.70", "/wrapper"))
        );

        fn walk(palette: &mut CommandPalette, found: &mut Vec<PaletteEntry>) {
            let rows = palette.entries.clone();
            for (index, row) in rows.iter().enumerate() {
                if row.browse_target.is_some() {
                    palette.selected = index;
                    palette.enter_directory().unwrap();
                    walk(palette, found);
                    assert!(palette.leave_directory());
                } else if row.action.is_some() {
                    found.push(row.clone());
                }
            }
        }
        let mut found = Vec::new();
        walk(&mut palette, &mut found);
        assert_eq!(found.len(), expected.len());
        for action in expected {
            assert_eq!(
                found
                    .iter()
                    .filter(|row| same_entry_source(row, &action))
                    .count(),
                1
            );
        }
        assert!(
            palette
                .directory
                .as_ref()
                .unwrap()
                .nodes
                .values()
                .all(|n| !n.title.contains("secret"))
        );
        enter(&mut palette, "/menus");
        enter(&mut palette, "/edit");
        assert!(
            palette.entries.iter().any(|row| row.title == "Preferences"
                && row.group
                && row.runtime_target().is_none())
        );
        let pref = doc
            .nodes
            .values()
            .find(|n| n.backend_locator == BackendLocator::new(":1.70", "/preferences"))
            .unwrap();
        assert!(
            !pref
                .states
                .iter()
                .any(|s| matches!(s,SemanticState::Other(v) if v=="showing"))
        );
    }

    #[test]
    fn human_and_readonly_entry_share_navigation_but_leaf_never_invokes() {
        let (_, _, _, palette) = fixture(false);
        let mut human = palette.clone();
        let mut agent = palette;
        // First public row can be an operation on the window; choose an actual directory.
        let i = agent
            .entries
            .iter()
            .position(|e| e.browse_target.is_some())
            .unwrap();
        human.selected = i;
        agent.selected = i;
        assert_eq!(
            human.handle_key(KeyEvent::from(KeyCode::Enter)),
            PaletteOutcome::Continue
        );
        agent.enter_directory().unwrap();
        assert_eq!(human.entries, agent.entries);
        assert_eq!(
            human.handle_key(KeyEvent::from(KeyCode::Left)),
            PaletteOutcome::Continue
        );
        assert!(agent.leave_directory());
        assert_eq!(human.entries, agent.entries);
        enter(&mut agent, "/menus");
        enter(&mut agent, "/edit");
        enter(&mut agent, "/preferences");
        agent.selected = agent
            .entries
            .iter()
            .position(|e| e.action.is_some())
            .unwrap();
        let before = agent.clone();
        assert!(agent.enter_directory().is_err());
        assert_eq!(agent, before);
        assert!(matches!(
            agent.handle_key(KeyEvent::from(KeyCode::Enter)),
            PaletteOutcome::InvokeAction(..)
        ));
    }

    #[test]
    fn fresh_directory_uses_locator_identity_and_rejects_disappeared_selection() {
        let (_, _, _, mut old) = fixture(false);
        enter(&mut old, "/menus");
        enter(&mut old, "/edit");
        old.selected = old
            .entries
            .iter()
            .position(|e| {
                e.browse_target
                    .as_ref()
                    .is_some_and(|(_, l)| *l == BackendLocator::new(":1.70", "/preferences"))
            })
            .unwrap();
        #[cfg(feature = "agent")]
        let published = old.directory_selection(old.selected).unwrap();
        let (_, _, _, mut fresh) = fixture(true);
        fresh.directory.as_mut().unwrap().owner = old.directory.as_ref().unwrap().owner.clone();
        fresh.restore_query_and_exact_selection(&old);
        assert!(fresh.can_enter_directory());
        assert_eq!(
            fresh.entries[fresh.selected]
                .browse_target
                .as_ref()
                .unwrap()
                .1,
            BackendLocator::new(":1.70", "/preferences")
        );
        #[cfg(feature = "agent")]
        {
            let mut direct = fresh.clone();
            direct.enter_published_directory(&published).unwrap();
            assert_eq!(
                direct.directory_path.last(),
                Some(&BackendLocator::new(":1.70", "/preferences"))
            );
        }
        let mut gone = fresh.clone();
        gone.directory
            .as_mut()
            .unwrap()
            .nodes
            .remove(&BackendLocator::new(":1.70", "/preferences"));
        gone.restore_query_and_exact_selection(&fresh);
        assert!(!gone.can_enter_directory());
        assert!(gone.enter_directory().is_err());
        #[cfg(feature = "agent")]
        assert!(gone.enter_published_directory(&published).is_err());
        let mut other = fresh.clone();
        other.directory.as_mut().unwrap().owner.1 = crate::runtime::ApplicationGenerationId(2);
        other.restore_query_and_exact_selection(&fresh);
        assert!(other.directory_path.is_empty());
        assert!(!other.can_enter_directory());
        #[cfg(feature = "agent")]
        assert!(other.enter_published_directory(&published).is_err());
    }
}
