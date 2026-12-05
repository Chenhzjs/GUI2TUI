use std::collections::{HashMap, HashSet};

use crate::{
    semantic::{
        BackendLocator, CachedSemanticNode, RuntimeNodeId, SemanticCache, SemanticRole,
        SemanticState,
    },
    tui::action::{InteractionCapability, UiIntent, interaction_capability},
};

use super::scope::{InteractionScopeId, InteractionScopes};

/// Presentation search only. Exact identity-bearing queries retain whitespace.
pub(crate) fn matches_public_text(value: &str, query: &str, exact: bool) -> bool {
    let value = value.to_lowercase();
    let query = query.to_lowercase();
    if exact {
        return value == query;
    }
    if value.contains(&query) {
        return true;
    }
    let compact_query: String = query.chars().filter(|c| !c.is_whitespace()).collect();
    !compact_query.is_empty()
        && value
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .contains(&compact_query)
}

/// Literal word overlap proposes public rows; it never establishes equivalence.
pub(crate) fn shares_query_word(value: &str, query: &str) -> bool {
    let value = value.to_lowercase();
    query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .any(|word| value.contains(&word.to_lowercase()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticCommand {
    pub source: RuntimeNodeId,
    pub backend_locator: BackendLocator,
    pub label: String,
    pub scope: InteractionScopeId,
    pub intent: UiIntent,
    pub enabled: bool,
    pub visible: bool,
    pub shortcut: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandEntry {
    Group(CommandGroup),
    Command(SemanticCommand),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandGroup {
    pub source: RuntimeNodeId,
    pub label: String,
    pub scope: InteractionScopeId,
    pub children: Vec<CommandEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandHierarchy {
    pub root: CommandGroup,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankedCommand<'a> {
    pub command: &'a SemanticCommand,
    pub score: i32,
    pub reasons: Vec<&'static str>,
    pub path: Vec<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreachableCommand {
    pub source: RuntimeNodeId,
    pub role: SemanticRole,
    pub name: Option<String>,
    pub intent: UiIntent,
    pub reason: &'static str,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReachabilityAudit {
    pub safe_leaves: usize,
    pub reachable: usize,
    pub structural_reveal_omitted: usize,
    pub unsafe_or_unresolved: usize,
    pub unreachable: usize,
    pub unreachable_commands: Vec<UnreachableCommand>,
}

impl CommandHierarchy {
    pub fn build(cache: &SemanticCache, scopes: &InteractionScopes) -> Self {
        let root_id = cache.root_id();
        let root_scope = scopes.scope_for_node(root_id).unwrap_or(scopes.root());
        let mut root = CommandGroup {
            source: root_id,
            label: cache
                .node(root_id)
                .and_then(|node| node.name.clone())
                .unwrap_or_else(|| "Application commands".to_owned()),
            scope: root_scope,
            children: Vec::new(),
        };
        collect_command_entries(cache, scopes, root_id, &mut root.children);
        Self { root }
    }

    pub fn validates_current_target(
        &self,
        source: RuntimeNodeId,
        locator: &BackendLocator,
        scope: InteractionScopeId,
        intent: UiIntent,
    ) -> bool {
        all_commands(&self.root).any(|command| {
            command.source == source
                && command.backend_locator == *locator
                && command.scope == scope
                && command.intent == intent
                && command.enabled
                && command.visible
        })
    }

    /// Apply a final capability-source filter without changing command
    /// grouping or ranking. Empty presentation-only groups are removed.
    pub fn retain_commands(&mut self, mut retain: impl FnMut(&SemanticCommand) -> bool) {
        retain_command_entries(&mut self.root.children, &mut retain);
    }

    /// Command recency is presentation history, not authority. Keep only
    /// sources represented by the freshly compiled current hierarchy so
    /// vanished surfaces cannot make a long-lived generation grow forever.
    pub fn prune_recency(&self, recent: &mut HashMap<RuntimeNodeId, u32>) {
        let current: HashSet<_> = all_commands(&self.root)
            .map(|command| command.source)
            .collect();
        recent.retain(|source, _| current.contains(source));
    }

    pub fn search<'a>(
        &'a self,
        query: &str,
        scope: InteractionScopeId,
        global: bool,
        recent: &HashMap<RuntimeNodeId, u32>,
    ) -> Vec<RankedCommand<'a>> {
        let query = query.to_lowercase();
        let mut output = Vec::new();
        flatten_ranked(
            &self.root,
            &mut Vec::new(),
            &query,
            scope,
            global,
            recent,
            &mut output,
        );
        output.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| left.command.label.cmp(&right.command.label))
                .then_with(|| left.command.source.cmp(&right.command.source))
        });
        output
    }

    pub fn audit(&self, cache: &SemanticCache) -> ReachabilityAudit {
        let reachable: HashSet<_> = all_commands(&self.root)
            .map(|command| command.source)
            .collect();
        let mut audit = ReachabilityAudit {
            reachable: reachable.len(),
            ..Default::default()
        };
        for node in cache.nodes() {
            let parent_capabilities = node
                .parent
                .and_then(|parent| cache.node(parent))
                .map_or(&[][..], |parent| parent.capabilities.as_slice());
            let parent_states = node
                .parent
                .and_then(|parent| cache.node(parent))
                .map_or(&[][..], |parent| parent.states.as_slice());
            let capability = interaction_capability(
                &node.role,
                &node.states,
                &node.actions,
                &node.capabilities,
                parent_capabilities,
                parent_states,
            );
            let structural_reveal = capability != InteractionCapability::None
                && has_safe_command_descendant(cache, node.runtime_id);
            if structural_reveal {
                audit.structural_reveal_omitted += 1;
                continue;
            }
            if capability != InteractionCapability::None {
                audit.safe_leaves += 1;
                if !reachable.contains(&node.runtime_id)
                    && let Some(intent) = command_intent(&node.role, capability)
                {
                    audit.unreachable += 1;
                    audit.unreachable_commands.push(UnreachableCommand {
                        source: node.runtime_id,
                        role: node.role.clone(),
                        name: node.name.clone(),
                        intent,
                        reason: "safe semantic leaf was not indexed by CommandHierarchy",
                    });
                }
            } else if !node.actions.is_empty() && is_command_role(&node.role) {
                audit.unsafe_or_unresolved += 1;
            }
        }
        audit.reachable = audit.safe_leaves.saturating_sub(audit.unreachable);
        audit
    }
}

fn retain_command_entries(
    entries: &mut Vec<CommandEntry>,
    retain: &mut impl FnMut(&SemanticCommand) -> bool,
) {
    entries.retain_mut(|entry| match entry {
        CommandEntry::Command(command) => retain(command),
        CommandEntry::Group(group) => {
            retain_command_entries(&mut group.children, retain);
            !group.children.is_empty()
        }
    });
}

fn has_safe_command_descendant(cache: &SemanticCache, id: RuntimeNodeId) -> bool {
    let Some(node) = cache.node(id) else {
        return false;
    };
    node.children.iter().any(|child_id| {
        let Some(child) = cache.node(*child_id) else {
            return false;
        };
        let parent_capabilities = node.capabilities.as_slice();
        let capability = interaction_capability(
            &child.role,
            &child.states,
            &child.actions,
            &child.capabilities,
            parent_capabilities,
            &node.states,
        );
        command_intent(&child.role, capability).is_some()
            || has_safe_command_descendant(cache, *child_id)
    })
}

fn collect_command_entries(
    cache: &SemanticCache,
    scopes: &InteractionScopes,
    id: RuntimeNodeId,
    output: &mut Vec<CommandEntry>,
) {
    let Some(node) = cache.node(id) else { return };
    for child_id in &node.children {
        let Some(child) = cache.node(*child_id) else {
            continue;
        };
        let scope = scopes.scope_for_node(*child_id).unwrap_or(scopes.root());
        let parent_capabilities = node.capabilities.as_slice();
        let capability = interaction_capability(
            &child.role,
            &child.states,
            &child.actions,
            &child.capabilities,
            parent_capabilities,
            &node.states,
        );
        let command = command_intent(&child.role, capability).map(|intent| SemanticCommand {
            source: child.runtime_id,
            backend_locator: child.backend_locator.clone(),
            label: command_label(child, intent),
            scope,
            intent,
            enabled: !child.states.iter().any(
                |state| matches!(state, SemanticState::Other(value) if value == "disabled"),
            ),
            visible: command_is_visible(cache, child.runtime_id),
            shortcut: child
                .actions
                .iter()
                .find_map(|action| action.keybinding.clone()),
        });
        if is_command_container(&child.role) || has_safe_command_descendant(cache, child.runtime_id)
        {
            let mut group = CommandGroup {
                source: child.runtime_id,
                label: command_source_name(child).unwrap_or_else(|| match child.role {
                    SemanticRole::MenuBar => "Menus".into(),
                    SemanticRole::Toolbar => "Tools".into(),
                    SemanticRole::StatusBar => "Status".into(),
                    SemanticRole::ComboBox => "Choice and input actions".into(),
                    SemanticRole::TextInput => "Text field actions".into(),
                    SemanticRole::Container | SemanticRole::Unknown(_) => "Other controls".into(),
                    _ => child.role.to_string(),
                }),
                scope,
                children: Vec::new(),
            };
            if let Some(command) = command.clone() {
                group.children.push(CommandEntry::Command(command));
            }
            collect_command_entries(cache, scopes, child.runtime_id, &mut group.children);
            if !group.children.is_empty() {
                // Unnamed implementation wrappers add no command context.
                // Preserve named/window/dialog boundaries and every leaf scope.
                if command.is_none()
                    && child
                        .name
                        .as_deref()
                        .is_none_or(|name| name.trim().is_empty())
                    && matches!(
                        child.role,
                        SemanticRole::Container | SemanticRole::Unknown(_)
                    )
                    && scopes.scope_for_node(id) == Some(scope)
                {
                    output.extend(group.children);
                } else {
                    output.push(CommandEntry::Group(group));
                }
                continue;
            }
        }
        if let Some(command) = command {
            output.push(CommandEntry::Command(command));
        } else {
            collect_command_entries(cache, scopes, child.runtime_id, output);
        }
    }
}

fn flatten_ranked<'a>(
    group: &'a CommandGroup,
    path: &mut Vec<&'a str>,
    query: &str,
    scope: InteractionScopeId,
    global: bool,
    recent: &HashMap<RuntimeNodeId, u32>,
    output: &mut Vec<RankedCommand<'a>>,
) {
    path.push(&group.label);
    for child in &group.children {
        match child {
            CommandEntry::Group(group) => {
                flatten_ranked(group, path, query, scope, global, recent, output)
            }
            CommandEntry::Command(command) => {
                if !command.visible
                    || (!global && command.scope != scope)
                    || (!query.is_empty()
                        && !matches_public_text(&command.label, query, false)
                        && !path
                            .iter()
                            .any(|part| matches_public_text(part, query, false)))
                {
                    continue;
                }
                let mut score = 0;
                let mut reasons = Vec::new();
                if command.scope == scope {
                    score += 50;
                    reasons.push("current-scope +50");
                }
                if command.enabled {
                    score += 10;
                    reasons.push("enabled +10");
                }
                if command.visible {
                    score += 5;
                    reasons.push("visible +5");
                }
                if !query.is_empty() && command.label.to_lowercase() == query {
                    score += 20;
                    reasons.push("exact-query +20");
                }
                if recent.get(&command.source).copied().unwrap_or(0) > 0 {
                    score += 3;
                    reasons.push("recent-use +3");
                }
                output.push(RankedCommand {
                    command,
                    score,
                    reasons,
                    path: path.clone(),
                });
            }
        }
    }
    path.pop();
}

fn command_is_visible(cache: &SemanticCache, id: RuntimeNodeId) -> bool {
    let Some(command) = cache.node(id) else {
        return false;
    };
    if command
        .states
        .iter()
        .any(|state| matches!(state, SemanticState::Other(value) if value == "hidden"))
    {
        return false;
    }

    let mut ancestor = command.parent;
    let mut inside_menu = false;
    while let Some(id) = ancestor {
        let Some(node) = cache.node(id) else {
            return false;
        };
        if node.role == SemanticRole::Menu {
            inside_menu = true;
            if !has_state(node.states.as_slice(), "showing") {
                return false;
            }
        }
        ancestor = node.parent;
    }

    !inside_menu || has_state(command.states.as_slice(), "showing")
}

fn has_state(states: &[SemanticState], expected: &str) -> bool {
    states
        .iter()
        .any(|state| matches!(state, SemanticState::Other(value) if value == expected))
}

fn all_commands(group: &CommandGroup) -> impl Iterator<Item = &SemanticCommand> {
    group.children.iter().flat_map(|entry| match entry {
        CommandEntry::Command(command) => vec![command],
        CommandEntry::Group(group) => all_commands(group).collect(),
    })
}

fn is_command_role(role: &SemanticRole) -> bool {
    matches!(
        role,
        SemanticRole::Menu
            | SemanticRole::MenuItem
            | SemanticRole::Button
            | SemanticRole::ToggleButton
            | SemanticRole::CheckBox
            | SemanticRole::RadioButton
            | SemanticRole::Tab
            | SemanticRole::TreeItem
    )
}

fn is_command_container(role: &SemanticRole) -> bool {
    matches!(role, SemanticRole::MenuBar | SemanticRole::Menu)
        || matches!(role, SemanticRole::Unknown(value) if value == "tool bar" || value == "toolbar")
}

fn command_intent(role: &SemanticRole, capability: InteractionCapability) -> Option<UiIntent> {
    if is_command_role(role)
        || (*role == SemanticRole::Container && capability == InteractionCapability::Activate)
    {
        capability_intent(capability)
    } else {
        None
    }
}

fn capability_intent(capability: InteractionCapability) -> Option<UiIntent> {
    match capability {
        InteractionCapability::Activate => Some(UiIntent::Activate),
        InteractionCapability::Toggle => Some(UiIntent::Toggle),
        InteractionCapability::Select => Some(UiIntent::Select),
        InteractionCapability::Expand => Some(UiIntent::Expand),
        InteractionCapability::Collapse => Some(UiIntent::Collapse),
        InteractionCapability::SwitchPage => Some(UiIntent::SwitchPage),
        InteractionCapability::Choose => Some(UiIntent::BeginChoice),
        InteractionCapability::OpenMenu => Some(UiIntent::OpenMenu),
        InteractionCapability::EditText
        | InteractionCapability::AdjustValue
        | InteractionCapability::BrowseContent
        | InteractionCapability::None => None,
    }
}

fn command_source_name(node: &CachedSemanticNode) -> Option<String> {
    node.name
        .clone()
        .filter(|label| super::presentation::has_display_text(label))
        .or_else(|| {
            node.description
                .clone()
                .filter(|label| super::presentation::has_display_text(label))
        })
}

fn command_label(node: &CachedSemanticNode, intent: UiIntent) -> String {
    let label = command_source_name(node).unwrap_or_else(|| node.role.to_string());
    match intent {
        UiIntent::Expand => format!("Expand {label}"),
        UiIntent::Collapse => format!("Collapse {label}"),
        UiIntent::SwitchPage => format!("Switch to {label}"),
        _ => label,
    }
}

pub fn format_commands(
    hierarchy: &CommandHierarchy,
    scopes: &InteractionScopes,
    query: &str,
    global: bool,
) -> String {
    let mut output = format!("Current scope: {}\n", scopes.active());
    for ranked in hierarchy.search(query, scopes.active(), global, &HashMap::new()) {
        output.push_str(&format!(
            "{}\n  path={} enabled={} visible={} score={} reasons={}\n",
            ranked.command.label,
            ranked.path.join(" > "),
            ranked.command.enabled,
            ranked.command.visible,
            ranked.score,
            ranked.reasons.join(", ")
        ));
    }
    output
}

#[cfg(test)]
mod tests {
    use crate::semantic::{
        BackendLocator, DebugInfo, RelationalSemanticGraph, SemanticAction, SemanticNode,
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
                SemanticState::Enabled,
                SemanticState::Other("showing".to_owned()),
            ],
            actions: vec![],
            capabilities: vec![],
            children: vec![],
            truncations: vec![],
            debug: DebugInfo::default(),
        }
    }

    fn command(id: u64, name: &str) -> SemanticNode {
        let mut node = node(id, SemanticRole::MenuItem, name);
        node.actions.push(SemanticAction {
            index: 0,
            name: "Press".to_owned(),
            description: None,
            keybinding: Some(format!("Alt+{id}")),
        });
        node
    }

    fn hierarchy() -> (SemanticCache, InteractionScopes, CommandHierarchy) {
        let mut app = node(0, SemanticRole::Application, "App");
        let mut window = node(1, SemanticRole::Window, "Main");
        let mut menu_bar = node(2, SemanticRole::MenuBar, "Menus");
        let mut file = node(3, SemanticRole::Menu, "File");
        file.children = vec![command(4, "Open"), command(5, "Duplicate")];
        let mut edit = node(6, SemanticRole::Menu, "Edit");
        edit.children = vec![command(7, "Duplicate")];
        menu_bar.children = vec![file, edit];
        window.children.push(menu_bar);
        app.children.push(window);
        let cache = SemanticCache::from_snapshot(app).unwrap();
        let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
        let hierarchy = CommandHierarchy::build(&cache, &scopes);
        (cache, scopes, hierarchy)
    }

    #[test]
    fn hierarchy_is_canonical_and_flat_search_preserves_duplicate_names() {
        let (_cache, scopes, hierarchy) = hierarchy();
        assert!(matches!(hierarchy.root.children[0], CommandEntry::Group(_)));
        let results = hierarchy.search("duplicate", scopes.active(), true, &HashMap::new());
        assert_eq!(results.len(), 2);
        assert_ne!(results[0].command.source, results[1].command.source);
        assert_ne!(results[0].path, results[1].path);
    }

    #[test]
    fn scope_filter_precedes_explainable_ranking_and_search_can_expand() {
        let (_cache, scopes, hierarchy) = hierarchy();
        let scoped = hierarchy.search("", scopes.active(), false, &HashMap::new());
        assert_eq!(scoped.len(), 3);
        assert!(scoped.iter().all(|ranked| ranked.score >= 65));
        assert!(scoped[0].reasons.contains(&"current-scope +50"));
    }

    #[test]
    fn hidden_menu_descendant_requires_fresh_showing_state() {
        let mut app = node(0, SemanticRole::Application, "App");
        let mut window = node(1, SemanticRole::Window, "Main");
        let mut trigger = node(2, SemanticRole::MenuItem, "Tools");
        trigger.actions.push(SemanticAction {
            index: 0,
            name: "ShowMenu".to_owned(),
            description: None,
            keybinding: None,
        });
        let mut menu = node(3, SemanticRole::Menu, "Tools popup");
        menu.states
            .retain(|state| !matches!(state, SemanticState::Other(value) if value == "showing"));
        let mut item = command(4, "Activate Demo");
        item.states
            .retain(|state| !matches!(state, SemanticState::Other(value) if value == "showing"));
        menu.children.push(item);
        trigger.children.push(menu);
        window.children.push(trigger);
        app.children.push(window);
        let mut cache = SemanticCache::from_snapshot(app).unwrap();
        let menu_id = cache
            .runtime_id(&BackendLocator::new(":1.2", "/3"))
            .unwrap();
        let item_id = cache
            .runtime_id(&BackendLocator::new(":1.2", "/4"))
            .unwrap();
        let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
        let hierarchy = CommandHierarchy::build(&cache, &scopes);
        assert_eq!(
            hierarchy
                .search("Tools", scopes.active(), false, &HashMap::new())
                .len(),
            1
        );
        assert!(
            hierarchy
                .search("Activate Demo", scopes.active(), false, &HashMap::new())
                .is_empty()
        );

        cache
            .refresh_node(node(3, SemanticRole::Menu, "Tools popup"))
            .unwrap();
        cache.refresh_node(command(4, "Activate Demo")).unwrap();
        let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
        let hierarchy = CommandHierarchy::build(&cache, &scopes);
        let results = hierarchy.search("Activate Demo", scopes.active(), false, &HashMap::new());
        assert_eq!(results.len(), 1);
        assert!(hierarchy.validates_current_target(
            item_id,
            &BackendLocator::new(":1.2", "/4"),
            scopes.active(),
            UiIntent::Activate,
        ));
        assert_ne!(menu_id, item_id);
    }

    #[test]
    fn anonymous_actions_are_unsafe_and_not_counted_as_reachable_commands() {
        let mut app = node(0, SemanticRole::Application, "App");
        let mut window = node(1, SemanticRole::Window, "Main");
        let mut anonymous = node(2, SemanticRole::Button, "Browser button");
        anonymous.actions.push(SemanticAction {
            index: 0,
            name: String::new(),
            description: None,
            keybinding: None,
        });
        window.children.push(anonymous);
        app.children.push(window);
        let cache = SemanticCache::from_snapshot(app).unwrap();
        let scopes = InteractionScopes::analyze(&cache, &RelationalSemanticGraph::new(&cache));
        let hierarchy = CommandHierarchy::build(&cache, &scopes);
        let audit = hierarchy.audit(&cache);
        assert_eq!(audit.safe_leaves, 0);
        assert_eq!(audit.unsafe_or_unresolved, 1);
    }

    #[test]
    fn command_recency_is_bounded_by_the_current_hierarchy() {
        let (_cache, scopes, hierarchy) = hierarchy();
        let current = hierarchy.search("", scopes.active(), true, &HashMap::new());
        let retained = current[0].command.source;
        let current_sources = all_commands(&hierarchy.root)
            .map(|command| command.source)
            .collect::<HashSet<_>>();
        let mut recent = (1..)
            .map(RuntimeNodeId::new)
            .filter(|source| !current_sources.contains(source))
            .take(100)
            .map(|source| (source, 1))
            .collect::<HashMap<_, _>>();
        recent.insert(retained, 7);

        hierarchy.prune_recency(&mut recent);

        assert_eq!(recent, HashMap::from([(retained, 7)]));
        assert!(hierarchy.validates_current_target(
            current[0].command.source,
            &current[0].command.backend_locator,
            current[0].command.scope,
            current[0].command.intent,
        ));
    }
}
