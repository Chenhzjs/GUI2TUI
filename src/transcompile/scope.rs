use std::{collections::HashMap, fmt};

use crate::semantic::{
    BackendLocator, RelationalSemanticGraph, RuntimeNodeId, SemanticCache, SemanticRole,
    SemanticState,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InteractionScopeId(pub RuntimeNodeId);

impl fmt::Display for InteractionScopeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractionScopeKind {
    Application,
    Window,
    Dialog,
    ModalDialog,
    Popup,
    MenuPopup,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InteractionScope {
    pub id: InteractionScopeId,
    pub root: RuntimeNodeId,
    pub backend_locator: BackendLocator,
    pub parent: Option<InteractionScopeId>,
    pub children: Vec<InteractionScopeId>,
    pub kind: InteractionScopeKind,
    pub label: Option<String>,
    pub active: bool,
    pub modal: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InteractionScopes {
    root: InteractionScopeId,
    active: InteractionScopeId,
    scopes: HashMap<InteractionScopeId, InteractionScope>,
    node_scope: HashMap<RuntimeNodeId, InteractionScopeId>,
}

impl InteractionScopes {
    pub fn analyze(cache: &SemanticCache, graph: &RelationalSemanticGraph<'_>) -> Self {
        let root = InteractionScopeId(cache.root_id());
        let mut scopes = HashMap::new();
        let mut boundaries = Vec::new();
        for node in cache.nodes() {
            if let Some(kind) = scope_kind(
                cache,
                node.runtime_id,
                node.role.clone(),
                node.states.as_slice(),
                graph,
            ) {
                boundaries.push((node.runtime_id, kind));
            }
        }
        if !boundaries.iter().any(|(id, _)| *id == cache.root_id()) {
            boundaries.push((cache.root_id(), InteractionScopeKind::Application));
        }
        for (id, kind) in &boundaries {
            let mut parent = nearest_scope_parent(cache, *id, &boundaries).map(InteractionScopeId);
            if *kind == InteractionScopeKind::ModalDialog && parent == Some(root) {
                let windows: Vec<_> = boundaries
                    .iter()
                    .filter(|(_, candidate_kind)| *candidate_kind == InteractionScopeKind::Window)
                    .map(|(candidate, _)| InteractionScopeId(*candidate))
                    .collect();
                if let [window] = windows.as_slice() {
                    parent = Some(*window);
                }
            }
            let node = cache.node(*id).expect("scope boundary must exist");
            scopes.insert(
                InteractionScopeId(*id),
                InteractionScope {
                    id: InteractionScopeId(*id),
                    root: *id,
                    backend_locator: node.backend_locator.clone(),
                    parent,
                    children: Vec::new(),
                    kind: *kind,
                    label: node.name.clone(),
                    active: false,
                    modal: *kind == InteractionScopeKind::ModalDialog,
                },
            );
        }
        let edges: Vec<_> = scopes
            .values()
            .filter_map(|scope| scope.parent.map(|parent| (parent, scope.id)))
            .collect();
        for (parent, child) in edges {
            if let Some(scope) = scopes.get_mut(&parent) {
                scope.children.push(child);
            }
        }
        let boundary_ids: HashMap<_, _> = boundaries
            .iter()
            .map(|(id, _)| (*id, InteractionScopeId(*id)))
            .collect();
        let mut node_scope = HashMap::new();
        for node in cache.nodes() {
            let scope = nearest_scope(cache, node.runtime_id, &boundary_ids).unwrap_or(root);
            node_scope.insert(node.runtime_id, scope);
        }
        // Providers can retain local Focused flags in several windows. Resolve
        // those flags within the publicly active surface, never by HashMap order.
        let most_specific = |candidates: &[InteractionScopeId]| {
            candidates.iter().copied().find(|candidate| {
                candidates
                    .iter()
                    .all(|other| is_descendant_or_same(&scopes, *candidate, *other))
            })
        };
        let active_surfaces: Vec<_> = scopes
            .values()
            .filter(|scope| {
                matches!(
                    scope.kind,
                    InteractionScopeKind::Window | InteractionScopeKind::Dialog
                ) && cache
                    .node(scope.root)
                    .is_some_and(|node| surface_is_active(&node.states))
            })
            .map(|scope| scope.id)
            .collect();
        let active_surface = most_specific(&active_surfaces);
        let focused_scopes: Vec<_> = cache
            .nodes()
            .filter(|node| node.states.contains(&SemanticState::Focused))
            .filter_map(|node| node_scope.get(&node.runtime_id).copied())
            .filter(|scope| {
                scopes.get(scope).is_some_and(|scope| {
                    matches!(
                        scope.kind,
                        InteractionScopeKind::Window
                            | InteractionScopeKind::Dialog
                            | InteractionScopeKind::ModalDialog
                            | InteractionScopeKind::Popup
                            | InteractionScopeKind::MenuPopup
                    ) && cache.node(scope.root).is_some_and(|root| {
                        surface_is_present(&root.states) || surface_is_active(&root.states)
                    })
                })
            })
            .filter(|scope| {
                active_surface.is_none_or(|active| is_descendant_or_same(&scopes, *scope, active))
            })
            .collect();
        let focused = most_specific(&focused_scopes);
        let modal = scopes
            .values()
            .filter(|scope| scope.modal)
            .max_by_key(|scope| scope_depth(&scopes, scope.id))
            .map(|scope| scope.id);
        let popup = scopes
            .values()
            .filter(|scope| {
                matches!(
                    scope.kind,
                    InteractionScopeKind::Popup | InteractionScopeKind::MenuPopup
                )
            })
            .max_by_key(|scope| scope_depth(&scopes, scope.id))
            .map(|scope| scope.id);
        let active = modal
            .or(popup)
            .or(focused)
            .or(active_surface)
            .unwrap_or_else(|| {
                scopes
                    .values()
                    .filter(|scope| {
                        scope.kind == InteractionScopeKind::Window
                            && cache
                                .node(scope.root)
                                .is_some_and(|root| surface_is_present(root.states.as_slice()))
                    })
                    .min_by_key(|scope| scope.root)
                    .map_or(root, |scope| scope.id)
            });
        if let Some(scope) = scopes.get_mut(&active) {
            scope.active = true;
        }
        Self {
            root,
            active,
            scopes,
            node_scope,
        }
    }

    pub fn root(&self) -> InteractionScopeId {
        self.root
    }

    pub fn active(&self) -> InteractionScopeId {
        self.active
    }

    pub fn scope(&self, id: InteractionScopeId) -> Option<&InteractionScope> {
        self.scopes.get(&id)
    }

    pub fn scopes(&self) -> impl Iterator<Item = &InteractionScope> {
        self.scopes.values()
    }

    pub fn scope_for_node(&self, id: RuntimeNodeId) -> Option<InteractionScopeId> {
        self.node_scope.get(&id).copied()
    }

    pub fn allows_node(&self, id: RuntimeNodeId) -> bool {
        let Some(node_scope) = self.scope_for_node(id) else {
            return false;
        };
        let permits_descendant_scope = self.scopes.get(&self.active).is_some_and(|scope| {
            scope.modal
                || matches!(
                    scope.kind,
                    InteractionScopeKind::Popup | InteractionScopeKind::MenuPopup
                )
        });
        // A focused internal/document window can sit below the application's
        // ordinary shell in the accessibility hierarchy. Keep that shell
        // reachable while no modal/popup scope owns interaction; otherwise a
        // toolbar/address field disappears merely because content focus moved
        // into the nested window.
        let permits_shell_ancestor = self.scopes.get(&self.active).is_some_and(|scope| {
            !scope.modal
                && !matches!(
                    scope.kind,
                    InteractionScopeKind::Popup | InteractionScopeKind::MenuPopup
                )
        });
        node_scope == self.active
            || (permits_shell_ancestor
                && self.surface_family(node_scope).is_some()
                && self.surface_family(node_scope) == self.surface_family(self.active))
            || (permits_descendant_scope
                && is_descendant_or_same(&self.scopes, node_scope, self.active))
            || (permits_shell_ancestor
                && self
                    .scopes
                    .get(&node_scope)
                    .is_some_and(|scope| scope.kind == InteractionScopeKind::Window)
                && is_descendant_or_same(&self.scopes, self.active, node_scope))
    }

    // An outer dialog can own internal windows just as a shell window can.
    // Modal and popup boundaries below it still terminate family membership.
    fn surface_family(&self, mut id: InteractionScopeId) -> Option<InteractionScopeId> {
        let mut window = None;
        loop {
            let scope = self.scopes.get(&id)?;
            match scope.kind {
                InteractionScopeKind::Window | InteractionScopeKind::Dialog => window = Some(id),
                InteractionScopeKind::Application => return window,
                _ => return None,
            }
            id = scope.parent?;
        }
    }
}

fn scope_kind(
    cache: &SemanticCache,
    id: RuntimeNodeId,
    role: SemanticRole,
    states: &[SemanticState],
    graph: &RelationalSemanticGraph<'_>,
) -> Option<InteractionScopeKind> {
    let present = surface_is_present(states);
    let modal = (present || surface_is_active(states)) && has_state(states, "modal");
    match role {
        SemanticRole::Application => Some(InteractionScopeKind::Application),
        SemanticRole::Dialog | SemanticRole::Window if modal => {
            Some(InteractionScopeKind::ModalDialog)
        }
        SemanticRole::Dialog => Some(InteractionScopeKind::Dialog),
        SemanticRole::Window if present && graph.popup_owner(id).is_some() => {
            Some(InteractionScopeKind::Popup)
        }
        SemanticRole::Window => Some(InteractionScopeKind::Window),
        SemanticRole::Menu if present && graph.popup_owner(id).is_some() => {
            Some(InteractionScopeKind::MenuPopup)
        }
        SemanticRole::List
            if cache
                .node(id)
                .and_then(|node| node.parent)
                .and_then(|parent| cache.node(parent))
                .is_some_and(|parent| {
                    parent.role == SemanticRole::ComboBox
                        && parent.states.contains(&SemanticState::Expanded)
                }) =>
        {
            Some(InteractionScopeKind::Popup)
        }
        SemanticRole::Container
            if cache
                .node(id)
                .and_then(|node| node.parent.map(|parent| (node, parent)))
                .and_then(|(node, parent)| cache.node(parent).map(|parent| (node, parent)))
                .is_some_and(|(node, parent)| {
                    parent.role == SemanticRole::ComboBox
                        && parent.children.len() > 1
                        && parent.children.first().copied() != Some(node.runtime_id)
                }) =>
        {
            Some(InteractionScopeKind::Popup)
        }
        _ => None,
    }
}

fn surface_is_present(states: &[SemanticState]) -> bool {
    has_state(states, "showing") || has_state(states, "visible")
}

fn surface_is_active(states: &[SemanticState]) -> bool {
    has_state(states, "active")
        && !["hidden", "minimized", "defunct"]
            .into_iter()
            .any(|state| has_state(states, state))
}

fn has_state(states: &[SemanticState], expected: &str) -> bool {
    states
        .iter()
        .any(|state| matches!(state, SemanticState::Other(value) if value == expected))
}

fn nearest_scope_parent(
    cache: &SemanticCache,
    id: RuntimeNodeId,
    boundaries: &[(RuntimeNodeId, InteractionScopeKind)],
) -> Option<RuntimeNodeId> {
    let mut parent = cache.node(id)?.parent;
    while let Some(id) = parent {
        if boundaries.iter().any(|(candidate, _)| *candidate == id) {
            return Some(id);
        }
        parent = cache.node(id).and_then(|node| node.parent);
    }
    None
}

fn nearest_scope(
    cache: &SemanticCache,
    mut id: RuntimeNodeId,
    boundaries: &HashMap<RuntimeNodeId, InteractionScopeId>,
) -> Option<InteractionScopeId> {
    loop {
        if let Some(scope) = boundaries.get(&id) {
            return Some(*scope);
        }
        id = cache.node(id)?.parent?;
    }
}

fn scope_depth(
    scopes: &HashMap<InteractionScopeId, InteractionScope>,
    mut id: InteractionScopeId,
) -> usize {
    let mut depth = 0;
    while let Some(parent) = scopes.get(&id).and_then(|scope| scope.parent) {
        depth += 1;
        id = parent;
    }
    depth
}

fn is_descendant_or_same(
    scopes: &HashMap<InteractionScopeId, InteractionScope>,
    mut candidate: InteractionScopeId,
    ancestor: InteractionScopeId,
) -> bool {
    loop {
        if candidate == ancestor {
            return true;
        }
        let Some(parent) = scopes.get(&candidate).and_then(|scope| scope.parent) else {
            return false;
        };
        candidate = parent;
    }
}

pub fn format_scopes(scopes: &InteractionScopes) -> String {
    fn write_scope(
        id: InteractionScopeId,
        scopes: &InteractionScopes,
        depth: usize,
        output: &mut String,
    ) {
        let scope = scopes.scope(id).expect("indexed scope");
        output.push_str(&format!(
            "{}{:?} {:?} [root={} locator={}]{}\n",
            "  ".repeat(depth),
            scope.kind,
            scope.label,
            scope.root,
            scope.backend_locator,
            if scope.active { " [ACTIVE]" } else { "" }
        ));
        for child in &scope.children {
            write_scope(*child, scopes, depth + 1, output);
        }
    }
    let mut output = String::new();
    write_scope(scopes.root, scopes, 0, &mut output);
    output
}

#[cfg(test)]
mod tests {
    use crate::semantic::{
        BackendLocator, BackendRelation, DebugInfo, SemanticNode, SemanticRelationKind,
    };

    use super::*;

    fn node(id: u64, role: SemanticRole, name: &str) -> SemanticNode {
        SemanticNode {
            runtime_id: RuntimeNodeId::new(id),
            backend_locator: BackendLocator::new(":1.2", format!("/{id}")),
            index_in_parent: None,
            role,
            name: Some(name.to_owned()),
            description: None,
            value: None,
            text_input_kind: None,
            states: vec![
                SemanticState::Other("showing".to_owned()),
                SemanticState::Other("visible".to_owned()),
            ],
            actions: vec![],
            capabilities: vec![],
            children: vec![],
            truncations: vec![],
            debug: DebugInfo::default(),
        }
    }

    #[test]
    fn active_window_owns_controls_without_a_visibility_flag() {
        let mut app = node(0, SemanticRole::Application, "App");
        let mut window = node(1, SemanticRole::Window, "Current");
        window.states = vec![SemanticState::Other("active".into())];
        window
            .children
            .push(node(2, SemanticRole::TextInput, "Composer"));
        let mut hidden = node(3, SemanticRole::Window, "Hidden");
        hidden.states = vec![
            SemanticState::Other("active".into()),
            SemanticState::Other("hidden".into()),
        ];
        app.children = vec![window, hidden];
        let cache = SemanticCache::from_snapshot(app).unwrap();
        let composer = cache
            .runtime_id(&BackendLocator::new(":1.2", "/2"))
            .unwrap();
        let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
        assert_eq!(scopes.scope_for_node(composer), Some(scopes.active()));
        assert!(scopes.allows_node(composer));
    }

    #[test]
    fn modal_scope_blocks_background_and_closing_restores_window_scope() {
        let mut app = node(0, SemanticRole::Application, "App");
        let mut window = node(1, SemanticRole::Window, "Main");
        window.states.push(SemanticState::Other("active".into()));
        let background = node(2, SemanticRole::Button, "Background");
        let mut dialog = node(3, SemanticRole::Dialog, "Confirm");
        dialog.states.push(SemanticState::Other("modal".to_owned()));
        let dialog_button = node(4, SemanticRole::Button, "Close");
        dialog.children.push(dialog_button);
        window.children = vec![background, dialog];
        app.children.push(window);
        let mut cache = SemanticCache::from_snapshot(app).unwrap();
        let background_id = cache
            .nodes()
            .find(|node| node.name.as_deref() == Some("Background"))
            .unwrap()
            .runtime_id;
        let close_id = cache
            .nodes()
            .find(|node| node.name.as_deref() == Some("Close"))
            .unwrap()
            .runtime_id;
        let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
        assert_eq!(
            scopes.scope(scopes.active()).unwrap().kind,
            InteractionScopeKind::ModalDialog
        );
        assert!(!scopes.allows_node(background_id));
        assert!(scopes.allows_node(close_id));

        let dialog_locator = cache
            .nodes()
            .find(|node| node.role == SemanticRole::Dialog)
            .unwrap()
            .backend_locator
            .clone();
        let replacement = node(5, SemanticRole::Window, "Main");
        let window_locator = cache
            .nodes()
            .find(|node| node.role == SemanticRole::Window)
            .unwrap()
            .backend_locator
            .clone();
        let _ = dialog_locator;
        cache.replace_subtree(&window_locator, replacement).unwrap();
        let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
        assert_eq!(
            scopes.scope(scopes.active()).unwrap().kind,
            InteractionScopeKind::Window
        );
    }

    #[test]
    fn nested_window_in_dialog_keeps_parent_actions_without_crossing_modal_boundary() {
        let mut app = node(0, SemanticRole::Application, "App");
        let mut dialog = node(1, SemanticRole::Dialog, "Chooser");
        dialog.states.push(SemanticState::Other("active".into()));
        let mut inner = node(2, SemanticRole::Window, "Collection");
        inner.states.push(SemanticState::Focused);
        inner.children.push(node(3, SemanticRole::Button, "Item"));
        dialog.children = vec![inner, node(4, SemanticRole::Button, "Cancel")];
        let mut other = node(5, SemanticRole::Window, "Other");
        other
            .children
            .push(node(6, SemanticRole::Button, "Background"));
        app.children = vec![dialog, other];
        for modal in [false, true] {
            let mut snapshot = app.clone();
            if modal {
                snapshot.children[0].children[0]
                    .states
                    .push(SemanticState::Other("modal".into()));
            }
            let cache = SemanticCache::from_snapshot(snapshot).unwrap();
            let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
            let id = |label: &str| {
                cache
                    .nodes()
                    .find(|n| n.name.as_deref() == Some(label))
                    .unwrap()
                    .runtime_id
            };
            assert!(scopes.allows_node(id("Item")));
            assert_eq!(scopes.allows_node(id("Cancel")), !modal);
            assert!(!scopes.allows_node(id("Background")));
        }
    }

    #[test]
    fn active_dialog_excludes_remembered_focus_in_another_window() {
        let mut app = node(0, SemanticRole::Application, "App");
        let mut window = node(1, SemanticRole::Window, "Main");
        let mut remembered = node(2, SemanticRole::Tab, "Document");
        remembered.states.push(SemanticState::Focused);
        window.children.push(remembered);
        let mut dialog = node(3, SemanticRole::Dialog, "Settings");
        dialog.states.push(SemanticState::Other("active".into()));
        dialog
            .children
            .push(node(4, SemanticRole::CheckBox, "Option"));
        app.children = vec![window, dialog];
        for dialog_has_focus in [false, true] {
            let mut snapshot = app.clone();
            if dialog_has_focus {
                snapshot.children[1].children[0]
                    .states
                    .push(SemanticState::Focused);
            }
            let cache = SemanticCache::from_snapshot(snapshot).unwrap();
            let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
            let settings = cache
                .nodes()
                .find(|n| n.name.as_deref() == Some("Settings"))
                .unwrap();
            let remembered = cache
                .nodes()
                .find(|n| n.name.as_deref() == Some("Document"))
                .unwrap();
            assert_eq!(
                scopes.scope(scopes.active()).unwrap().root,
                settings.runtime_id
            );
            assert!(!scopes.allows_node(remembered.runtime_id));
        }
    }

    #[test]
    fn modeless_focus_keeps_nested_window_controls_reachable() {
        let mut app = node(0, SemanticRole::Application, "App");
        let mut shell = node(1, SemanticRole::Window, "Shell");
        let mut page = node(2, SemanticRole::Window, "Page");
        page.children.push(node(3, SemanticRole::Button, "Login"));
        let mut prompt = node(4, SemanticRole::Dialog, "Prompt");
        prompt.states.push(SemanticState::Focused);
        page.children.push(prompt);
        shell.children.push(page);
        let mut other = node(5, SemanticRole::Window, "Other");
        other
            .children
            .push(node(6, SemanticRole::Button, "Unrelated"));
        app.children = vec![shell, other];
        let mut cache = SemanticCache::from_snapshot(app).unwrap();
        for focused_prompt in [true, false] {
            let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
            let login = cache
                .nodes()
                .find(|node| node.name.as_deref() == Some("Login"))
                .unwrap();
            let unrelated = cache
                .nodes()
                .find(|node| node.name.as_deref() == Some("Unrelated"))
                .unwrap();
            assert!(scopes.allows_node(login.runtime_id));
            assert!(!scopes.allows_node(unrelated.runtime_id));
            assert!(!scopes.scope(scopes.active()).unwrap().modal);
            if focused_prompt {
                let prompt = cache
                    .nodes()
                    .find(|node| node.name.as_deref() == Some("Prompt"))
                    .unwrap()
                    .backend_locator
                    .clone();
                cache
                    .replace_subtree(&prompt, node(4, SemanticRole::Dialog, "Prompt"))
                    .unwrap();
            }
        }
    }

    #[test]
    fn focused_nested_content_window_keeps_ancestor_shell_controls_available() {
        let mut app = node(0, SemanticRole::Application, "App");
        let mut outer = node(1, SemanticRole::Window, "Shell");
        outer.states.push(SemanticState::Other("active".into()));
        let toolbar = node(2, SemanticRole::Button, "Address");
        let mut content = node(3, SemanticRole::Window, "Document");
        content.states.push(SemanticState::Focused);
        content
            .children
            .push(node(4, SemanticRole::TextInput, "Body"));
        outer.children = vec![toolbar, content];
        app.children.push(outer);
        let cache = SemanticCache::from_snapshot(app).unwrap();
        let toolbar_id = cache
            .nodes()
            .find(|node| node.name.as_deref() == Some("Address"))
            .unwrap()
            .runtime_id;
        let body_id = cache
            .nodes()
            .find(|node| node.name.as_deref() == Some("Body"))
            .unwrap()
            .runtime_id;
        let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));

        assert_eq!(
            scopes.scope(scopes.active()).unwrap().root,
            cache
                .nodes()
                .find(|node| node.name.as_deref() == Some("Document"))
                .unwrap()
                .runtime_id
        );
        assert!(scopes.allows_node(toolbar_id));
        assert!(scopes.allows_node(body_id));
    }

    #[test]
    fn popup_relation_creates_temporary_popup_scope() {
        let mut app = node(0, SemanticRole::Application, "App");
        let mut window = node(1, SemanticRole::Window, "Main");
        let mut menu = node(3, SemanticRole::Menu, "Options");
        menu.states.push(SemanticState::Focused);
        window.children = vec![node(2, SemanticRole::ComboBox, "Choice"), menu];
        app.children.push(window);
        let mut cache = SemanticCache::from_snapshot(app).unwrap();
        let combo = cache
            .nodes()
            .find(|node| node.role == SemanticRole::ComboBox)
            .unwrap();
        let combo_locator = combo.backend_locator.clone();
        let menu = cache
            .nodes()
            .find(|node| node.role == SemanticRole::Menu)
            .unwrap()
            .runtime_id;
        cache
            .set_relations(
                menu,
                vec![BackendRelation {
                    kind: SemanticRelationKind::PopupFor,
                    targets: vec![combo_locator],
                }],
            )
            .unwrap();
        let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
        assert!(
            scopes.scopes().any(|scope| {
                scope.root == menu && scope.kind == InteractionScopeKind::MenuPopup
            })
        );
        assert_eq!(scopes.scope(scopes.active()).unwrap().root, menu);
        assert!(!scopes.allows_node(RuntimeNodeId::new(2)));
        assert!(scopes.allows_node(menu));
    }

    #[test]
    fn ownerless_menu_is_same_scope_only_when_structurally_contained() {
        let mut app = node(0, SemanticRole::Application, "App");
        let mut window = node(1, SemanticRole::Window, "Main");
        let contained = node(2, SemanticRole::Menu, "Contained");
        let mut detached = node(3, SemanticRole::Menu, "Detached");
        detached.states.push(SemanticState::Focused);
        window.children.push(contained);
        app.children = vec![window, detached];
        let cache = SemanticCache::from_snapshot(app).unwrap();
        let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
        let contained = cache
            .nodes()
            .find(|node| node.name.as_deref() == Some("Contained"))
            .unwrap()
            .runtime_id;
        let detached = cache
            .nodes()
            .find(|node| node.name.as_deref() == Some("Detached"))
            .unwrap()
            .runtime_id;

        assert_eq!(
            scopes.scope(scopes.active()).unwrap().kind,
            InteractionScopeKind::Window
        );
        assert!(scopes.allows_node(contained));
        assert!(!scopes.allows_node(detached));
        assert!(!scopes.scopes().any(|scope| {
            scope.root == detached
                && matches!(
                    scope.kind,
                    InteractionScopeKind::Popup | InteractionScopeKind::MenuPopup
                )
        }));
    }
}
