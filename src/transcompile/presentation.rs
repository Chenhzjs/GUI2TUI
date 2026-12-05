use std::collections::HashMap;

use clap::ValueEnum;

use crate::{
    semantic::{
        RuntimeNodeId, SemanticCapability, SemanticNode, SemanticRole, SemanticState, TextInputKind,
    },
    tui::{
        action::{InteractionCapability, UiIntent},
        view_model::{TuiElementKind, TuiViewModel},
    },
};

use super::{
    analyze::RegionAnalysis,
    region::{ModalityPolicy, SemanticRegion, SemanticRegionKind},
    scene::{SceneBinding, SceneElement, SceneElementId, SceneElementKind, TuiScene},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum PresentationMode {
    Legacy,
    #[default]
    Transcompiled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentationStrategy {
    DirectWidget,
    LabeledField,
    Form,
    Selector,
    CommandList,
    CommandPalette,
    ReflowGroup,
    StatusLine,
    StructuredSummary,
    PreserveModality,
    Unsupported,
}

pub fn compile_scene(root: &SemanticNode, analysis: &RegionAnalysis) -> TuiScene {
    let nodes = index_by_runtime(root);
    let mut compiler = SceneCompiler {
        next_id: 0,
        nodes,
        elements: Vec::new(),
    };
    compiler.compile_region(&analysis.root);
    TuiScene::new(window_title(root), root, compiler.elements)
}

pub fn compile_legacy_scene(root: &SemanticNode) -> TuiScene {
    let legacy = TuiViewModel::from_snapshot(root);
    let elements = legacy
        .elements
        .into_iter()
        .enumerate()
        .map(|(index, element)| {
            let kind = match element.kind {
                TuiElementKind::Label { text } => SceneElementKind::Text { text },
                TuiElementKind::Group { label } => SceneElementKind::Group { label },
                TuiElementKind::Button { label } => SceneElementKind::Button { label },
                TuiElementKind::ToggleButton { label, pressed } => {
                    SceneElementKind::Toggle { label, pressed }
                }
                TuiElementKind::CheckBox { label, checked } => {
                    SceneElementKind::Checkbox { label, checked }
                }
                TuiElementKind::TextInput {
                    label,
                    display,
                    input_kind,
                } => SceneElementKind::Field {
                    label,
                    display,
                    input_kind,
                },
                TuiElementKind::Value { label, display } => {
                    SceneElementKind::Value { label, display }
                }
                TuiElementKind::ComboBox { label } => SceneElementKind::Selector { label },
                TuiElementKind::List { label } => SceneElementKind::Group { label },
                TuiElementKind::ListItem { label, selected } => {
                    SceneElementKind::SelectionItem { label, selected }
                }
                TuiElementKind::MenuBar => SceneElementKind::CommandHeader {
                    label: "Menu".to_owned(),
                },
                TuiElementKind::Menu { label } => SceneElementKind::Group { label },
                TuiElementKind::MenuItem { label, .. } => SceneElementKind::Command { path: label },
                TuiElementKind::Unsupported { role, label } => SceneElementKind::Unsupported {
                    label: label.map_or(role.clone(), |label| format!("{role} \"{label}\"")),
                },
            };
            let default_intent = intent_for_role(&element.semantic_role)
                .or_else(|| intent_for_capability(element.capability));
            let binding = default_intent.map(|default_intent| SceneBinding {
                runtime_id: element.runtime_id,
                backend_locator: element.backend_locator,
                semantic_role: element.semantic_role,
                actions: element.actions,
                capability: element.capability,
                default_intent,
            });
            SceneElement {
                id: SceneElementId::new(index as u64),
                kind,
                sources: vec![element.runtime_id],
                binding,
                strategy: PresentationStrategy::DirectWidget,
            }
        })
        .collect();
    TuiScene::new(legacy.title, root, elements)
}

struct SceneCompiler<'a> {
    next_id: u64,
    nodes: HashMap<RuntimeNodeId, &'a SemanticNode>,
    elements: Vec<SceneElement>,
}

impl SceneCompiler<'_> {
    fn id(&mut self) -> SceneElementId {
        let id = SceneElementId::new(self.next_id);
        self.next_id += 1;
        id
    }

    fn push(
        &mut self,
        kind: SceneElementKind,
        sources: Vec<RuntimeNodeId>,
        binding: Option<SceneBinding>,
        strategy: PresentationStrategy,
    ) {
        let id = self.id();
        self.elements.push(SceneElement {
            id,
            kind,
            sources,
            binding,
            strategy,
        });
    }

    fn compile_region(&mut self, region: &SemanticRegion) {
        match region.kind {
            SemanticRegionKind::ApplicationShell
            | SemanticRegionKind::Document
            | SemanticRegionKind::Toolbar
            | SemanticRegionKind::TabBar
            | SemanticRegionKind::Main
            | SemanticRegionKind::Search
            | SemanticRegionKind::Section
            | SemanticRegionKind::Article
            | SemanticRegionKind::Sidebar
            | SemanticRegionKind::Footer
            | SemanticRegionKind::Landmark
            | SemanticRegionKind::Dialog
            | SemanticRegionKind::Overlay => {
                // An unnamed section is a boundary, not a useful terminal row.
                // Keep its descendants and canonical region/source identities.
                if region.label.as_deref().is_some_and(has_display_text)
                    || (region.label.is_none() && region.kind != SemanticRegionKind::Section)
                {
                    self.push(
                        SceneElementKind::Group {
                            label: region_group_label(region),
                        },
                        region.source_nodes.clone(),
                        None,
                        PresentationStrategy::ReflowGroup,
                    );
                }
                for child in &region.children {
                    self.compile_region(child);
                }
            }
            SemanticRegionKind::Control => {
                self.compile_control(region);
                for child in &region.children {
                    self.compile_region(child);
                }
            }
            SemanticRegionKind::Field => self.compile_field(region),
            SemanticRegionKind::Form => {
                if let Some(label) = region
                    .label
                    .as_ref()
                    .filter(|label| has_display_text(label))
                {
                    self.push(
                        SceneElementKind::Group {
                            label: label.clone(),
                        },
                        region.source_nodes.clone(),
                        None,
                        PresentationStrategy::Form,
                    );
                }
                for child in &region.children {
                    self.compile_region(child);
                }
            }
            SemanticRegionKind::Selection => {
                self.push(
                    SceneElementKind::Group {
                        label: region
                            .label
                            .clone()
                            .unwrap_or_else(|| "Selection".to_owned()),
                    },
                    region.source_nodes.clone(),
                    None,
                    PresentationStrategy::Selector,
                );
                for child in &region.children {
                    self.compile_selection_member(child);
                }
            }
            SemanticRegionKind::CommandSet => {
                if region.children.is_empty() {
                    return;
                }
                self.push(
                    SceneElementKind::CommandHeader {
                        label: format!(
                            "{} ({} available — press : to browse/search)",
                            region
                                .label
                                .clone()
                                .unwrap_or_else(|| "Commands".to_owned()),
                            region.children.len()
                        ),
                    },
                    region.source_nodes.clone(),
                    None,
                    PresentationStrategy::CommandList,
                );
                // CommandHierarchy is the canonical interactive presentation.
                // Emitting every command into the document scene would flatten
                // large applications (LibreOffice exposes hundreds) and defeat
                // contextual browse/search. Safe leaf reachability is audited
                // against CommandHierarchy, not duplicated here.
            }
            SemanticRegionKind::Status => {
                self.push(
                    SceneElementKind::Status {
                        text: region.label.clone().unwrap_or_else(|| "Status".to_owned()),
                    },
                    region.source_nodes.clone(),
                    None,
                    PresentationStrategy::StatusLine,
                );
                for child in &region.children {
                    self.compile_region(child);
                }
            }
            SemanticRegionKind::Content => {
                if let Some(text) = &region.label {
                    if !is_accessibility_diagnostic(text) {
                        self.push(
                            SceneElementKind::Text { text: text.clone() },
                            region.source_nodes.clone(),
                            None,
                            PresentationStrategy::StructuredSummary,
                        );
                    }
                }
                for child in &region.children {
                    self.compile_region(child);
                }
            }
            SemanticRegionKind::OpaqueContent => {
                let Some(label) = region
                    .label
                    .clone()
                    .filter(|label| !is_accessibility_diagnostic(label))
                else {
                    return;
                };
                let dimensions = region
                    .source_nodes
                    .first()
                    .and_then(|id| self.nodes.get(id))
                    .and_then(|node| node.debug.geometry.as_ref())
                    .map(|geometry| (geometry.width, geometry.height));
                debug_assert_eq!(region.modality, ModalityPolicy::FidelityPreferred);
                self.push(
                    SceneElementKind::OpaqueContent {
                        label: region.label.clone().unwrap_or(label),
                        dimensions,
                    },
                    region.source_nodes.clone(),
                    None,
                    PresentationStrategy::PreserveModality,
                );
            }
            SemanticRegionKind::Navigation | SemanticRegionKind::Group => {
                if let Some(label) = region
                    .label
                    .as_ref()
                    .filter(|label| has_display_text(label))
                {
                    self.push(
                        SceneElementKind::Group {
                            label: label.clone(),
                        },
                        region.source_nodes.clone(),
                        None,
                        PresentationStrategy::ReflowGroup,
                    );
                }
                for child in &region.children {
                    self.compile_region(child);
                }
            }
            SemanticRegionKind::Unknown => {
                // Unknown/empty accessibility objects are diagnostics, not
                // default user content. Their descendants are still visited
                // so an interactive child cannot disappear with the wrapper.
                if let Some(label) = region
                    .label
                    .clone()
                    .filter(|label| !is_accessibility_diagnostic(label))
                {
                    self.push(
                        SceneElementKind::Unsupported { label },
                        region.source_nodes.clone(),
                        None,
                        PresentationStrategy::Unsupported,
                    );
                }
                for child in &region.children {
                    self.compile_region(child);
                }
            }
        }
    }

    fn compile_field(&mut self, region: &SemanticRegion) {
        let Some(control) = region.children.first() else {
            return;
        };
        let Some(node) = control
            .source_nodes
            .first()
            .and_then(|id| self.nodes.get(id))
        else {
            return;
        };
        let binding = self.binding(node, control);
        let input_kind = node.text_input_kind.unwrap_or(TextInputKind::Plain);
        let display = if input_kind == TextInputKind::Password {
            "[password]".to_owned()
        } else {
            node.value.clone().unwrap_or_else(|| "[empty]".to_owned())
        };
        self.push(
            SceneElementKind::Field {
                label: region
                    .label
                    .clone()
                    .filter(|label| has_display_text(label))
                    .or_else(|| node_label(node))
                    .unwrap_or_else(|| "Field".to_owned()),
                display,
                input_kind,
            },
            region.source_nodes.clone(),
            binding,
            PresentationStrategy::LabeledField,
        );
        for description in &region.descriptions {
            self.push(
                SceneElementKind::Hint {
                    text: description.clone(),
                },
                region.source_nodes.clone(),
                None,
                PresentationStrategy::StructuredSummary,
            );
        }
        for error in &region.errors {
            self.push(
                SceneElementKind::Error {
                    text: error.clone(),
                },
                region.source_nodes.clone(),
                None,
                PresentationStrategy::StructuredSummary,
            );
        }
    }

    fn compile_selection_member(&mut self, region: &SemanticRegion) {
        let Some(node) = region
            .source_nodes
            .first()
            .and_then(|id| self.nodes.get(id).copied())
        else {
            for child in &region.children {
                self.compile_region(child);
            }
            return;
        };
        let selected = node.states.contains(&SemanticState::Selected);
        let label = node_label(node);
        let binding = self.binding(node, region);
        let structural_item = node.role == SemanticRole::ListItem && binding.is_none();
        let member_index = self.elements.len();
        self.push(
            SceneElementKind::SelectionItem {
                label: label.clone().unwrap_or_else(|| "Item".to_owned()),
                selected,
            },
            region.source_nodes.clone(),
            binding,
            PresentationStrategy::Selector,
        );
        for child in &region.children {
            self.compile_region(child);
        }
        if structural_item
            && self.elements[member_index + 1..].iter().any(|element| {
                element.binding.as_ref().is_some_and(|binding| {
                    binding.semantic_role == SemanticRole::Container
                        && binding.capability == InteractionCapability::Activate
                }) && label.as_deref().is_none_or(|label| element.label() == label)
            })
        {
            self.elements.remove(member_index);
        }
    }

    fn compile_control(&mut self, region: &SemanticRegion) {
        let Some(node) = region
            .source_nodes
            .first()
            .and_then(|id| self.nodes.get(id))
        else {
            return;
        };
        // Terminal scrolling/Reader own navigation in this projection. Keep
        // the GUI scrollbar facts and public operations in TuiDocument/F3.
        if node.debug.atspi_role == "scroll bar" {
            return;
        }
        if node.role == SemanticRole::Menu
            && region.interactions.is_empty()
            && node.actions.is_empty()
            && !node.name.as_deref().is_some_and(has_display_text)
            && !node.value.as_deref().is_some_and(has_display_text)
        {
            return;
        }
        if node.role == SemanticRole::TextInput
            || node.capabilities.contains(&SemanticCapability::EditText)
        {
            let input_kind = node.text_input_kind.unwrap_or(TextInputKind::Plain);
            self.push(
                SceneElementKind::Field {
                    label: control_label(node, region).unwrap_or_else(|| "Text input".to_owned()),
                    display: if input_kind == TextInputKind::Password {
                        "[password]".to_owned()
                    } else {
                        node.value
                            .clone()
                            .filter(|value| !value.is_empty())
                            .unwrap_or_else(|| {
                                match crate::semantic::value_read_status(
                                    node.value.as_deref(),
                                    node.text_input_kind,
                                    &node.debug.interfaces,
                                    &node.truncations,
                                ) {
                                    "known_empty" => "[empty]",
                                    "unavailable" => "[read failed]",
                                    "not_requested" => "[not read]",
                                    _ => "[not exposed]",
                                }
                                .to_owned()
                            })
                    },
                    input_kind,
                },
                region.source_nodes.clone(),
                self.binding(node, region),
                PresentationStrategy::DirectWidget,
            );
            return;
        }
        if node.capabilities.contains(&SemanticCapability::Value) {
            self.push(
                SceneElementKind::Value {
                    label: control_label(node, region).unwrap_or_else(|| "Value".to_owned()),
                    display: node
                        .value
                        .clone()
                        .unwrap_or_else(|| "[unavailable]".to_owned()),
                },
                region.source_nodes.clone(),
                self.binding(node, region),
                PresentationStrategy::DirectWidget,
            );
            return;
        }
        let label = control_label(node, region).unwrap_or_else(|| node.role.to_string());
        let disclosure = region
            .interactions
            .iter()
            .any(|interaction| matches!(interaction.intent, UiIntent::Expand | UiIntent::Collapse));
        let kind = if disclosure {
            SceneElementKind::Disclosure {
                label,
                expanded: node.states.contains(&SemanticState::Expanded),
            }
        } else {
            match node.role {
                SemanticRole::Button | SemanticRole::Link | SemanticRole::Table => {
                    SceneElementKind::Button { label }
                }
                SemanticRole::Container
                    if region
                        .interactions
                        .iter()
                        .any(|interaction| interaction.intent == UiIntent::Activate) =>
                {
                    SceneElementKind::Button { label }
                }
                SemanticRole::ToggleButton => SceneElementKind::Toggle {
                    label,
                    pressed: node.states.contains(&SemanticState::Pressed)
                        || node.states.contains(&SemanticState::Checked),
                },
                SemanticRole::CheckBox | SemanticRole::RadioButton => SceneElementKind::Checkbox {
                    label,
                    checked: node.states.contains(&SemanticState::Checked),
                },
                SemanticRole::ComboBox => SceneElementKind::Selector { label },
                SemanticRole::ListItem => SceneElementKind::SelectionItem {
                    label,
                    selected: node.states.contains(&SemanticState::Selected),
                },
                SemanticRole::Tab => SceneElementKind::SelectionItem {
                    label,
                    selected: node.states.contains(&SemanticState::Selected),
                },
                SemanticRole::MenuItem => SceneElementKind::Command {
                    path: if region.command_path.is_empty() {
                        label
                    } else {
                        format!("{} › {label}", region.command_path.join(" › "))
                    },
                },
                _ => SceneElementKind::Unsupported { label },
            }
        };
        self.push(
            kind,
            region.source_nodes.clone(),
            self.binding(node, region),
            PresentationStrategy::DirectWidget,
        );
    }

    fn binding(&self, node: &SemanticNode, region: &SemanticRegion) -> Option<SceneBinding> {
        let interaction = region
            .interactions
            .iter()
            .find(|interaction| interaction.source == node.runtime_id)
            .or_else(|| region.interactions.first());
        let target = interaction
            .and_then(|interaction| self.nodes.get(&interaction.source).copied())
            .unwrap_or(node);
        let default_intent = interaction
            .map(|interaction| interaction.intent)
            .or_else(|| intent_for_role(&node.role))?;
        let capability = interaction.map_or(InteractionCapability::None, |interaction| {
            capability_for_intent(interaction.intent)
        });
        Some(SceneBinding {
            runtime_id: target.runtime_id,
            backend_locator: target.backend_locator.clone(),
            semantic_role: node.role.clone(),
            actions: target.actions.clone(),
            capability,
            default_intent,
        })
    }
}

fn region_group_label(region: &SemanticRegion) -> String {
    region.label.clone().unwrap_or_else(|| match region.kind {
        SemanticRegionKind::ApplicationShell => "Application".to_owned(),
        SemanticRegionKind::Document => "Document".to_owned(),
        SemanticRegionKind::Toolbar => "Toolbar".to_owned(),
        SemanticRegionKind::TabBar => "Tabs".to_owned(),
        SemanticRegionKind::Main => "Main".to_owned(),
        SemanticRegionKind::Search => "Search".to_owned(),
        SemanticRegionKind::Section => "Section".to_owned(),
        SemanticRegionKind::Article => "Article".to_owned(),
        SemanticRegionKind::Sidebar => "Sidebar".to_owned(),
        SemanticRegionKind::Footer => "Footer".to_owned(),
        SemanticRegionKind::Landmark => "Landmark".to_owned(),
        SemanticRegionKind::Dialog => "Dialog".to_owned(),
        SemanticRegionKind::Overlay => "Overlay".to_owned(),
        SemanticRegionKind::Navigation => "Navigation".to_owned(),
        SemanticRegionKind::Group => "Group".to_owned(),
        _ => "Region".to_owned(),
    })
}

pub(crate) fn has_display_text(value: &str) -> bool {
    value.chars().any(|c| !c.is_whitespace() && c != '\u{fffc}')
}

fn is_accessibility_diagnostic(value: &str) -> bool {
    // Source payload is not a diagnostic merely because of its wording.
    !has_display_text(value)
}

fn index_by_runtime(root: &SemanticNode) -> HashMap<RuntimeNodeId, &SemanticNode> {
    fn visit<'a>(node: &'a SemanticNode, output: &mut HashMap<RuntimeNodeId, &'a SemanticNode>) {
        output.insert(node.runtime_id, node);
        for child in &node.children {
            visit(child, output);
        }
    }
    let mut output = HashMap::new();
    visit(root, &mut output);
    output
}

fn window_title(root: &SemanticNode) -> String {
    fn find(node: &SemanticNode) -> Option<String> {
        if matches!(node.role, SemanticRole::Window | SemanticRole::Dialog) && node.name.is_some() {
            return node.name.clone();
        }
        node.children.iter().find_map(find)
    }
    find(root)
        .or_else(|| root.name.clone())
        .unwrap_or_else(|| "Accessible application".to_owned())
}

fn node_label(node: &SemanticNode) -> Option<String> {
    node.name
        .clone()
        .filter(|label| has_display_text(label))
        .or_else(|| {
            let mut labels = Vec::new();
            collect_text_labels(node, &mut labels);
            labels.sort();
            labels.dedup();
            (labels.len() == 1).then(|| labels[0].clone())
        })
        .or_else(|| {
            node.description
                .clone()
                .filter(|label| has_display_text(label))
        })
}

fn control_label(node: &SemanticNode, region: &SemanticRegion) -> Option<String> {
    // A group/relation label supplies context, never replaces this control's own name.
    if let Some(name) = node.name.clone().filter(|name| has_display_text(name)) {
        return Some(name);
    }
    // A related label is carried with its source by the common region analyzer.
    if region.source_nodes.len() > 1
        && let Some(label) = region.label.clone().filter(|label| has_display_text(label))
    {
        return Some(label);
    }
    node_label(node)
}

fn collect_text_labels(node: &SemanticNode, labels: &mut Vec<String>) {
    for child in &node.children {
        if matches!(child.role, SemanticRole::Label | SemanticRole::Text) {
            if let Some(label) = child.name.clone().or_else(|| child.value.clone()) {
                labels.push(label);
            }
        } else if !matches!(
            child.role,
            SemanticRole::Button
                | SemanticRole::ToggleButton
                | SemanticRole::CheckBox
                | SemanticRole::RadioButton
                | SemanticRole::TextInput
                | SemanticRole::ComboBox
                | SemanticRole::ListItem
                | SemanticRole::MenuItem
        ) {
            collect_text_labels(child, labels);
        }
    }
}

fn intent_for_capability(capability: InteractionCapability) -> Option<UiIntent> {
    match capability {
        InteractionCapability::None => None,
        InteractionCapability::Activate => Some(UiIntent::Activate),
        InteractionCapability::Toggle => Some(UiIntent::Toggle),
        InteractionCapability::Select => Some(UiIntent::Select),
        InteractionCapability::Expand => Some(UiIntent::Expand),
        InteractionCapability::Collapse => Some(UiIntent::Collapse),
        InteractionCapability::SwitchPage => Some(UiIntent::SwitchPage),
        InteractionCapability::Choose => Some(UiIntent::BeginChoice),
        InteractionCapability::OpenMenu => Some(UiIntent::OpenMenu),
        InteractionCapability::EditText => Some(UiIntent::BeginEdit),
        InteractionCapability::AdjustValue => Some(UiIntent::IncreaseValue),
        InteractionCapability::BrowseContent => Some(UiIntent::BeginRead),
    }
}

fn intent_for_role(role: &SemanticRole) -> Option<UiIntent> {
    match role {
        SemanticRole::TextInput => Some(UiIntent::BeginEdit),
        SemanticRole::Button => Some(UiIntent::Activate),
        SemanticRole::ToggleButton | SemanticRole::CheckBox | SemanticRole::RadioButton => {
            Some(UiIntent::Toggle)
        }
        SemanticRole::MenuItem => Some(UiIntent::Activate),
        SemanticRole::ComboBox => Some(UiIntent::Activate),
        _ => None,
    }
}

fn capability_for_intent(intent: UiIntent) -> InteractionCapability {
    match intent {
        UiIntent::Activate => InteractionCapability::Activate,
        UiIntent::Toggle => InteractionCapability::Toggle,
        UiIntent::Select => InteractionCapability::Select,
        UiIntent::Expand => InteractionCapability::Expand,
        UiIntent::Collapse => InteractionCapability::Collapse,
        UiIntent::SwitchPage => InteractionCapability::SwitchPage,
        UiIntent::BeginChoice => InteractionCapability::Choose,
        UiIntent::OpenMenu => InteractionCapability::OpenMenu,
        UiIntent::BeginEdit => InteractionCapability::EditText,
        UiIntent::IncreaseValue | UiIntent::DecreaseValue => InteractionCapability::AdjustValue,
        UiIntent::BeginRead => InteractionCapability::BrowseContent,
        _ => InteractionCapability::None,
    }
}

#[cfg(test)]
mod tests {
    use crate::semantic::{BackendLocator, DebugInfo, SemanticAction, SemanticCapability};

    use super::*;
    use crate::transcompile::{SemanticRegionKind, analyze_regions};

    fn node(id: u64, role: SemanticRole, name: &str) -> SemanticNode {
        SemanticNode {
            runtime_id: RuntimeNodeId::new(id),
            backend_locator: BackendLocator::new(":1.2", format!("/node/{id}")),
            index_in_parent: None,
            role,
            name: (!name.is_empty()).then(|| name.to_owned()),
            description: None,
            value: None,
            text_input_kind: None,
            states: Vec::new(),
            actions: Vec::new(),
            capabilities: Vec::new(),
            children: Vec::new(),
            truncations: Vec::new(),
            debug: DebugInfo::default(),
        }
    }

    #[test]
    fn empty_failed_and_unread_fields_are_not_conflated() {
        let mut input = node(1, SemanticRole::TextInput, "Search");
        input.debug.interfaces = vec!["Text".into(), "EditableText".into()];
        input.value = Some(String::new());
        for (value, failure, expected) in [
            (Some(String::new()), false, "[empty]"),
            (None, true, "[read failed]"),
            (None, false, "[not read]"),
        ] {
            input.value = value;
            input.truncations = if failure {
                vec![crate::semantic::TreeTruncation::ReadFailure {
                    operation: "read value",
                    node_id: "public-target".into(),
                }]
            } else {
                vec![]
            };
            let scene = compile_scene(&input, &analyze_regions(&input));
            assert!(scene.elements.iter().any(|e| matches!(&e.kind, SceneElementKind::Field { display, .. } if display == expected)));
        }
    }

    #[test]
    fn public_descriptions_label_controls_without_changing_authority() {
        let mut root = node(0, SemanticRole::Window, "Public form");
        let mut input = node(1, SemanticRole::TextInput, " ");
        input.description = Some("Search...".into());
        input.capabilities.push(SemanticCapability::EditText);
        let mut button = node(2, SemanticRole::Button, "");
        button.description = Some("Next (F3)".into());
        button.actions.push(SemanticAction {
            index: 4,
            name: "Press".into(),
            description: None,
            keybinding: Some("F3".into()),
        });
        let mut checkbox = node(3, SemanticRole::CheckBox, "");
        checkbox.description = Some("Match Case (F5)".into());
        checkbox.states.push(SemanticState::Checked);
        root.children = vec![input, button.clone(), checkbox];
        let scene = compile_scene(&root, &analyze_regions(&root));
        let find = |id| {
            scene
                .elements
                .iter()
                .find(|e| {
                    e.binding
                        .as_ref()
                        .is_some_and(|b| b.runtime_id == RuntimeNodeId::new(id))
                })
                .unwrap()
        };
        assert_eq!(find(1).label(), "Search...");
        assert_eq!(find(2).label(), "Next (F3)");
        assert!(
            matches!(&find(3).kind, SceneElementKind::Checkbox { label, checked: true } if label == "Match Case (F5)")
        );
        let binding = find(2).binding.as_ref().unwrap();
        assert_eq!(binding.backend_locator, button.backend_locator);
        assert_eq!(binding.actions, button.actions);
        assert_eq!(binding.semantic_role, SemanticRole::Button);
    }

    #[test]
    fn gui_scrollbars_do_not_occupy_terminal_controls() {
        let mut root = node(0, SemanticRole::Window, "Scroll controls");
        for (id, direction) in [(1, Some("horizontal")), (2, Some("vertical")), (3, None)] {
            let mut scroll = node(id, SemanticRole::Slider, "");
            scroll.debug.atspi_role = "scroll bar".into();
            scroll.capabilities.push(SemanticCapability::Value);
            scroll.value = Some("0".into());
            if let Some(direction) = direction {
                scroll.states.push(SemanticState::Other(direction.into()));
            }
            root.children.push(scroll);
        }
        let scene = compile_scene(&root, &analyze_regions(&root));
        assert!(scene.elements.iter().all(|e| {
            e.binding
                .as_ref()
                .is_none_or(|b| ![1, 2, 3].contains(&b.runtime_id.get()))
        }));
        let mut value = node(4, SemanticRole::Slider, "Volume");
        value.capabilities.push(SemanticCapability::Value);
        value.value = Some("50".into());
        root.children.push(value);
        let scene = compile_scene(&root, &analyze_regions(&root));
        assert!(scene.elements.iter().any(|e| matches!(&e.kind, SceneElementKind::Value { label, display } if label == "Volume" && display == "50")));
    }

    #[test]
    fn related_control_label_keeps_its_source_and_exact_target() {
        use crate::semantic::{
            BackendRelation, RelationalSemanticGraph, SemanticCache, SemanticRelationKind,
        };
        let mut root = node(0, SemanticRole::Window, "Related labels");
        let mut button = node(1, SemanticRole::Button, "");
        button.description = Some("Public tooltip".into());
        let label = node(2, SemanticRole::Label, "Related operation");
        let locator = button.backend_locator.clone();
        let label_locator = label.backend_locator.clone();
        root.children = vec![button, label];
        let mut cache = SemanticCache::from_snapshot(root).unwrap();
        let target = cache
            .nodes()
            .find(|n| n.backend_locator == locator)
            .unwrap()
            .runtime_id;
        cache
            .set_relations(
                target,
                vec![BackendRelation {
                    kind: SemanticRelationKind::LabelledBy,
                    targets: vec![label_locator],
                }],
            )
            .unwrap();
        let tree = cache.materialize_tree().unwrap();
        let analysis = super::super::analyze::analyze_regions_with_graph(
            &tree,
            &RelationalSemanticGraph::new(&cache),
        );
        let scene = compile_scene(&tree, &analysis);
        let e = scene
            .elements
            .iter()
            .find(|e| e.binding.as_ref().is_some_and(|b| b.runtime_id == target))
            .unwrap();
        assert_eq!(e.label(), "Related operation");
        assert_eq!(e.sources.len(), 2);
        assert_eq!(e.binding.as_ref().unwrap().backend_locator, locator);
    }

    #[test]
    fn named_controls_keep_their_names_when_a_shared_related_label_is_present() {
        use crate::semantic::{
            BackendRelation, RelationalSemanticGraph, SemanticCache, SemanticRelationKind,
        };
        let mut root = node(0, SemanticRole::Window, "Public settings");
        let first = node(1, SemanticRole::CheckBox, "Remember size");
        let second = node(2, SemanticRole::CheckBox, "Display details");
        let group = node(3, SemanticRole::Label, "Shared group");
        let targets = [
            first.backend_locator.clone(),
            second.backend_locator.clone(),
        ];
        let label = group.backend_locator.clone();
        root.children = vec![first, second, group];
        let mut cache = SemanticCache::from_snapshot(root).unwrap();
        for locator in &targets {
            let id = cache
                .nodes()
                .find(|n| &n.backend_locator == locator)
                .unwrap()
                .runtime_id;
            cache
                .set_relations(
                    id,
                    vec![BackendRelation {
                        kind: SemanticRelationKind::LabelledBy,
                        targets: vec![label.clone()],
                    }],
                )
                .unwrap();
        }
        let tree = cache.materialize_tree().unwrap();
        let analysis = super::super::analyze::analyze_regions_with_graph(
            &tree,
            &RelationalSemanticGraph::new(&cache),
        );
        let scene = compile_scene(&tree, &analysis);
        for (locator, name) in targets.iter().zip(["Remember size", "Display details"]) {
            let element = scene
                .elements
                .iter()
                .find(|e| {
                    e.binding
                        .as_ref()
                        .is_some_and(|b| &b.backend_locator == locator)
                })
                .unwrap();
            assert_eq!(element.label(), name);
            assert_eq!(element.sources.len(), 2);
            assert_eq!(
                element.binding.as_ref().unwrap().semantic_role,
                SemanticRole::CheckBox
            );
        }
    }

    #[test]
    fn anonymous_public_table_keeps_a_visible_reader_entry_and_exact_binding() {
        let mut root = node(0, SemanticRole::Window, "Workspace");
        let mut table = node(1, SemanticRole::Table, "");
        table.states = vec![
            SemanticState::Enabled,
            SemanticState::Other("showing".into()),
        ];
        let locator = table.backend_locator.clone();
        root.children.push(table);
        let scene = compile_scene(&root, &analyze_regions(&root));
        let entry = scene
            .elements
            .iter()
            .find(|element| element.sources == [RuntimeNodeId::new(1)])
            .unwrap();
        assert!(matches!(entry.kind, SceneElementKind::Button { .. }));
        assert_eq!(entry.label(), "Table");
        assert!(entry.is_focusable());
        let binding = entry.binding.as_ref().unwrap();
        assert_eq!(binding.backend_locator, locator);
        assert_eq!(binding.semantic_role, SemanticRole::Table);
        assert_eq!(binding.capability, InteractionCapability::BrowseContent);
        assert_eq!(binding.default_intent, UiIntent::BeginRead);
        assert!(binding.actions.is_empty());
    }

    #[test]
    fn structural_placeholders_do_not_hide_named_groups_or_controls() {
        let mut root = node(0, SemanticRole::Window, "Workspace");
        let mut wrapper = node(1, SemanticRole::Section, "");
        wrapper.value = Some("\u{fffc} \u{fffc}".into());
        let mut button = node(2, SemanticRole::Button, "Run");
        button.states = vec![SemanticState::Enabled];
        button.actions.push(SemanticAction {
            index: 0,
            name: "press".into(),
            description: None,
            keybinding: None,
        });
        wrapper.children.push(button);
        let mut named = node(3, SemanticRole::Section, "Details");
        named
            .children
            .push(node(4, SemanticRole::Label, "Useful information"));
        root.children = vec![wrapper, named, node(5, SemanticRole::Label, "\u{fffc}")];
        let scene = compile_scene(&root, &analyze_regions(&root));
        assert!(
            scene
                .elements
                .iter()
                .all(|element| has_display_text(element.label()))
        );
        assert!(
            !scene
                .elements
                .iter()
                .any(|element| element.label() == "Section")
        );
        assert!(scene.elements.iter().any(|element| matches!(&element.kind, SceneElementKind::Group { label } if label == "Details")));
        let run = scene
            .elements
            .iter()
            .find(|element| element.label() == "Run")
            .unwrap();
        assert_eq!(
            run.binding.as_ref().unwrap().runtime_id,
            RuntimeNodeId::new(2)
        );
        assert_eq!(run.binding.as_ref().unwrap().actions[0].name, "press");
        assert!(has_display_text("Text with \u{fffc} embedded content"));
    }

    #[test]
    fn field_scene_has_unique_identity_and_preserves_runtime_binding() {
        let mut root = node(0, SemanticRole::Window, "Profile");
        let label = node(1, SemanticRole::Label, "Username");
        let mut input = node(2, SemanticRole::TextInput, "Username");
        input.text_input_kind = Some(TextInputKind::Plain);
        input.value = Some("alice".to_owned());
        input.capabilities.push(SemanticCapability::EditText);
        root.children = vec![label, input];
        let analysis = analyze_regions(&root);
        let scene = compile_scene(&root, &analysis);
        let field = scene
            .elements
            .iter()
            .find(|element| matches!(element.kind, SceneElementKind::Field { .. }))
            .unwrap();
        assert_eq!(
            field.binding.as_ref().unwrap().runtime_id,
            RuntimeNodeId::new(2)
        );
        assert_eq!(
            field.sources,
            vec![RuntimeNodeId::new(1), RuntimeNodeId::new(2)]
        );
    }

    #[test]
    fn form_compilation_removes_layout_nodes_and_assigns_unique_scene_ids() {
        let mut root = node(0, SemanticRole::Window, "Profile");
        let mut username = node(2, SemanticRole::TextInput, "Username");
        username.text_input_kind = Some(TextInputKind::Plain);
        let mut password = node(4, SemanticRole::TextInput, "Password");
        password.text_input_kind = Some(TextInputKind::Password);
        root.children = vec![
            node(1, SemanticRole::Label, "Username"),
            username,
            node(3, SemanticRole::Label, "Password"),
            password,
        ];

        let analysis = analyze_regions(&root);
        assert_eq!(analysis.root.kind, SemanticRegionKind::Form);
        let scene = compile_scene(&root, &analysis);
        assert_eq!(
            scene
                .elements
                .iter()
                .filter(|element| matches!(element.kind, SceneElementKind::Field { .. }))
                .count(),
            2
        );
        let mut ids = scene
            .elements
            .iter()
            .map(|element| element.id)
            .collect::<Vec<_>>();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), scene.elements.len());
    }

    #[test]
    fn command_set_is_summarized_in_scene_for_hierarchical_palette() {
        let mut root = node(0, SemanticRole::MenuBar, "Commands");
        let mut command = node(1, SemanticRole::MenuItem, "Save");
        command.actions.push(SemanticAction {
            index: 0,
            name: "Press".to_owned(),
            description: None,
            keybinding: None,
        });
        root.children.push(command);
        let analysis = analyze_regions(&root);
        assert_eq!(analysis.root.kind, SemanticRegionKind::CommandSet);
        let scene = compile_scene(&root, &analysis);
        assert_eq!(scene.metrics.commands, 0);
        assert_eq!(scene.commands().count(), 0);
        assert!(matches!(
            &scene.elements[0].kind,
            SceneElementKind::CommandHeader { label } if label.contains("1 available")
        ));
    }

    #[test]
    fn opaque_region_compiles_to_preserve_modality_block() {
        let mut root = node(
            0,
            SemanticRole::Unknown("drawing area".to_owned()),
            "Preview",
        );
        root.debug.geometry = Some(crate::semantic::Geometry {
            x: 0,
            y: 0,
            width: 640,
            height: 480,
        });
        let scene = compile_scene(&root, &analyze_regions(&root));
        assert!(matches!(
            scene.elements[0].kind,
            SceneElementKind::OpaqueContent {
                dimensions: Some((640, 480)),
                ..
            }
        ));
        assert_eq!(
            scene.elements[0].strategy,
            PresentationStrategy::PreserveModality
        );
    }

    #[test]
    fn public_unknown_role_labels_are_not_guessed_to_be_diagnostics() {
        let mut root = node(
            0,
            SemanticRole::Unknown("unsupported".to_owned()),
            "text unavailable through the application's accessibility interface",
        );
        root.children
            .push(node(1, SemanticRole::Button, "Still available"));
        let scene = compile_scene(&root, &analyze_regions(&root));
        assert!(scene.elements.iter().any(|element| {
            matches!(
                &element.kind,
                SceneElementKind::Unsupported { label }
                    if label.contains("unavailable through")
            )
        }));
        assert!(scene.elements.iter().any(|element| {
            matches!(
                &element.kind,
                SceneElementKind::Button { label } if label == "Still available"
            )
        }));

        let anonymous_graphics = node(2, SemanticRole::Unknown("drawing area".to_owned()), "");
        let graphics_scene =
            compile_scene(&anonymous_graphics, &analyze_regions(&anonymous_graphics));
        assert!(graphics_scene.elements.is_empty());
    }
}
