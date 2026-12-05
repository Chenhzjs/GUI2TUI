use thiserror::Error;

use crate::semantic::{SemanticAction, SemanticCapability, SemanticRole, SemanticState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiIntent {
    RegionNext,
    RegionPrevious,
    SubregionNext,
    SubregionPrevious,
    FocusNext,
    FocusPrevious,
    Activate,
    Toggle,
    Select,
    Expand,
    Collapse,
    SwitchPage,
    BeginChoice,
    OpenMenu,
    ClosePopup,
    OpenCommandPalette,
    BeginRead,
    OpenOutline,
    OpenContentSearch,
    BeginEdit,
    BeginExternalEdit,
    CommitEdit,
    Submit,
    SendKeyEnter,
    CancelEdit,
    IncreaseValue,
    DecreaseValue,
    Refresh,
    ScrollLines(i16),
    ScrollPages(i16),
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractionCapability {
    None,
    Activate,
    Toggle,
    Select,
    Expand,
    Collapse,
    SwitchPage,
    Choose,
    OpenMenu,
    EditText,
    AdjustValue,
    BrowseContent,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ActionResolutionError {
    #[error("the focused control exposes no AT-SPI actions")]
    NoActions,
    #[error("no compatible action was found; available actions: {available}")]
    NoCompatibleAction { available: String },
}

pub fn resolve_action<'a>(
    role: &SemanticRole,
    actions: &'a [SemanticAction],
    intent: UiIntent,
) -> Result<&'a SemanticAction, ActionResolutionError> {
    if actions.is_empty() {
        return Err(ActionResolutionError::NoActions);
    }

    let preferred = compatible_action_names(role, intent);

    preferred
        .iter()
        .find_map(|name| {
            actions
                .iter()
                .find(|action| action.name.eq_ignore_ascii_case(name))
        })
        .or_else(|| {
            let mut named = actions
                .iter()
                .filter(|action| !action.name.trim().is_empty());
            let only = named.next()?;
            (named.next().is_none() && is_direct_action_name(&only.name)).then_some(only)
        })
        .ok_or_else(|| ActionResolutionError::NoCompatibleAction {
            available: actions
                .iter()
                .map(|action| action.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        })
}

fn is_direct_action_name(name: &str) -> bool {
    if name.contains('.') {
        return false;
    }
    !matches!(
        name.to_ascii_lowercase().as_str(),
        "activate"
            | "click"
            | "collapse"
            | "decrease"
            | "delete"
            | "destroy"
            | "expand"
            | "increase"
            | "open"
            | "press"
            | "remove"
            | "reset"
            | "clear"
            | "select"
            | "show-menu"
            | "showmenu"
            | "submit"
            | "toggle"
            | "toggle-expand"
    )
}

pub fn interaction_capability(
    role: &SemanticRole,
    states: &[SemanticState],
    actions: &[SemanticAction],
    capabilities: &[SemanticCapability],
    parent_capabilities: &[SemanticCapability],
    parent_states: &[SemanticState],
) -> InteractionCapability {
    let expanded = states.contains(&SemanticState::Expanded);
    let expandable = states
        .iter()
        .any(|state| matches!(state, SemanticState::Other(value) if value == "expandable"));
    if expandable && is_current_action_target(states) {
        let intent = if expanded {
            UiIntent::Collapse
        } else {
            UiIntent::Expand
        };
        if resolve_action(role, actions, intent).is_ok() {
            return if expanded {
                InteractionCapability::Collapse
            } else {
                InteractionCapability::Expand
            };
        }
    }
    if capabilities.contains(&SemanticCapability::EditText) {
        return InteractionCapability::EditText;
    }
    if capabilities.contains(&SemanticCapability::Value) {
        return InteractionCapability::AdjustValue;
    }
    if *role == SemanticRole::Table {
        let visible = states.iter().any(
            |state| matches!(state, SemanticState::Other(value) if value == "showing" || value == "visible"),
        );
        let defunct = states
            .iter()
            .any(|state| matches!(state, SemanticState::Other(value) if value == "defunct"));
        return if visible && !defunct {
            InteractionCapability::BrowseContent
        } else {
            InteractionCapability::None
        };
    }
    let intent = match role {
        SemanticRole::ToggleButton | SemanticRole::CheckBox | SemanticRole::RadioButton
            if is_current_action_target(states) =>
        {
            UiIntent::Toggle
        }
        SemanticRole::ToggleButton | SemanticRole::CheckBox | SemanticRole::RadioButton => {
            return InteractionCapability::None;
        }
        SemanticRole::Button if is_current_action_target(states) => UiIntent::Activate,
        SemanticRole::Button => return InteractionCapability::None,
        SemanticRole::Container
            if is_current_action_target(states)
                && states.iter().any(
                    |state| matches!(state, SemanticState::Other(value) if value == "showing" || value == "visible"),
                )
                && matches!(actions, [action] if compatible_action_names(role, UiIntent::Activate)
                    .iter()
                    .any(|name| action.name.eq_ignore_ascii_case(name))) =>
        {
            UiIntent::Activate
        }
        SemanticRole::ListItem => {
            let enabled = states.iter().any(|state| {
                matches!(state, SemanticState::Enabled)
                    || matches!(state, SemanticState::Other(value) if value == "sensitive")
            });
            let visible = states.iter().any(
                |state| matches!(state, SemanticState::Other(value) if value == "showing" || value == "visible"),
            );
            let multiselectable = parent_states.iter().chain(states).any(
                |state| matches!(state, SemanticState::Other(value) if value == "multiselectable"),
            );
            if enabled
                && visible
                && !multiselectable
                && (resolve_action(role, actions, UiIntent::Select).is_ok()
                    || parent_capabilities.contains(&SemanticCapability::SelectCurrentChild))
            {
                return InteractionCapability::Select;
            }
            return InteractionCapability::None;
        }
        SemanticRole::Menu | SemanticRole::MenuItem => {
            if !is_current_action_target(states) {
                return InteractionCapability::None;
            }
            if resolve_action(role, actions, UiIntent::OpenMenu).is_ok() {
                return InteractionCapability::OpenMenu;
            }
            UiIntent::Activate
        }
        SemanticRole::Link if is_current_action_target(states) => UiIntent::Activate,
        SemanticRole::Link => return InteractionCapability::None,
        SemanticRole::Tab => {
            let multiselectable = parent_states.iter().chain(states).any(
                |state| matches!(state, SemanticState::Other(value) if value == "multiselectable"),
            );
            if is_current_action_target(states)
                && !multiselectable
                && (resolve_action(role, actions, UiIntent::SwitchPage).is_ok()
                    || parent_capabilities.contains(&SemanticCapability::SelectChildren))
            {
                return InteractionCapability::SwitchPage;
            }
            return InteractionCapability::None;
        }
        // Choice interactivity depends on exposed named options and their safe
        // selection strategies. It is assigned by the ChoiceCatalog, not by role.
        SemanticRole::ComboBox => return InteractionCapability::None,
        SemanticRole::TextInput
        | SemanticRole::Text
        | SemanticRole::Label
        | SemanticRole::Document
        | SemanticRole::Container
        | SemanticRole::Application
        | SemanticRole::Window
        | SemanticRole::Dialog
        | SemanticRole::Toolbar
        | SemanticRole::Navigation
        | SemanticRole::Search
        | SemanticRole::Main
        | SemanticRole::Section
        | SemanticRole::Article
        | SemanticRole::Sidebar
        | SemanticRole::Footer
        | SemanticRole::Heading
        | SemanticRole::Paragraph
        | SemanticRole::Image
        | SemanticRole::Quote
        | SemanticRole::Landmark
        | SemanticRole::Form
        | SemanticRole::Comment
        | SemanticRole::Audio
        | SemanticRole::Video
        | SemanticRole::MenuBar
        | SemanticRole::List
        | SemanticRole::TabList
        | SemanticRole::Tree
        | SemanticRole::Table
        | SemanticRole::Row
        | SemanticRole::Cell
        | SemanticRole::ProgressBar
        | SemanticRole::StatusBar => return InteractionCapability::None,
        _ => {
            // A role outside the concrete widget set is still actionable when
            // it exposes an explicit compatible activation action. This is the
            // generic fallback for extended/search/custom accessibility roles;
            // arbitrary action names are never accepted.
            if is_current_action_target(states)
                && resolve_action(role, actions, UiIntent::Activate).is_ok()
                && (capabilities.contains(&SemanticCapability::Activate)
                    || actions.iter().any(|action| {
                        matches!(
                            action.name.to_ascii_lowercase().as_str(),
                            "activate" | "click" | "press"
                        )
                    }))
            {
                return InteractionCapability::Activate;
            }
            return InteractionCapability::None;
        }
    };
    if resolve_action(role, actions, intent).is_err() {
        InteractionCapability::None
    } else if intent == UiIntent::Toggle {
        InteractionCapability::Toggle
    } else {
        InteractionCapability::Activate
    }
}

fn compatible_action_names(role: &SemanticRole, intent: UiIntent) -> &'static [&'static str] {
    match (role, intent) {
        (_, UiIntent::Expand) => &[
            "expand",
            "listitem.expand",
            "toggle-expand",
            "listitem.toggle-expand",
        ],
        (_, UiIntent::Collapse) => &[
            "collapse",
            "listitem.collapse",
            "toggle-expand",
            "listitem.toggle-expand",
        ],
        (SemanticRole::Tab, UiIntent::SwitchPage) => &["press", "activate", "click"],
        (SemanticRole::Button, UiIntent::Activate | UiIntent::Toggle) => {
            &["click", "press", "activate"]
        }
        (SemanticRole::ToggleButton, UiIntent::Activate | UiIntent::Toggle) => {
            &["toggle", "click", "press", "activate"]
        }
        (SemanticRole::CheckBox, UiIntent::Activate | UiIntent::Toggle) => {
            &["toggle", "click", "press"]
        }
        (SemanticRole::RadioButton, UiIntent::Activate | UiIntent::Toggle) => {
            &["toggle", "click", "press"]
        }
        // Qt 6 QListWidgetItem exposes Toggle, but the user operation is Select.
        (SemanticRole::ListItem, UiIntent::Select) => &["select", "toggle", "activate", "click"],
        (SemanticRole::MenuItem, UiIntent::OpenMenu) => &["showmenu", "show-menu"],
        (SemanticRole::Menu, UiIntent::OpenMenu) => {
            &["showmenu", "show-menu", "click", "press", "activate"]
        }
        (SemanticRole::Menu | SemanticRole::MenuItem, UiIntent::Activate) => {
            &["activate", "click", "press"]
        }
        (SemanticRole::Link, UiIntent::Activate) => &["activate", "click", "press"],
        // Table content view may expose this exact public action for the
        // current TableCell. It does not imply a file/directory kind.
        (SemanticRole::Cell, UiIntent::Activate) => &["activate"],
        // `click`/`press` are accepted only after the relational analyzer has
        // identified the unique action-bearing disclosure child of a ComboBox.
        (SemanticRole::ComboBox, UiIntent::OpenMenu) => {
            &["showmenu", "show-menu", "click", "press"]
        }
        // Opening actions are not assumed to be reversible. Qt advertises
        // both `ShowMenu` and `Press` as "Open the combo box selection popup";
        // invoking either after a selection can reselect an item or leave the
        // popup open. Until a backend advertises an explicit, verified close
        // semantic, closing remains unavailable rather than guessed.
        (SemanticRole::ComboBox, UiIntent::ClosePopup) => &[],
        // Submit is deliberately narrower than generic activation. A plain
        // editable control may use an explicitly advertised submit/activate
        // action, while every other role must advertise Submit itself. Raw
        // Enter is a separate user intent and never reaches this resolver.
        (SemanticRole::TextInput | SemanticRole::ComboBox, UiIntent::Submit) => {
            &["submit", "activate", "press"]
        }
        (_, UiIntent::Submit) => &["submit"],
        // Extended/unknown roles may expose only a generic but explicit
        // activation name. The resolver still requires one of these names;
        // it never falls back to an action index.
        (_, UiIntent::Activate) => &["activate", "click", "press"],
        _ => &[],
    }
}

pub(crate) fn is_current_action_target(states: &[SemanticState]) -> bool {
    if states.is_empty() {
        return true;
    }
    // Accessibility providers do not all expose the Enabled state on custom
    // or web controls.  Absence is therefore not the same as disabled; an
    // explicit disabled/defunct/read-only state remains authoritative below.
    let enabled = states.is_empty()
        || states.iter().any(|state| {
            matches!(state, SemanticState::Enabled)
                || matches!(state, SemanticState::Other(value) if value == "sensitive")
        })
        || !states
            .iter()
            .any(|state| matches!(state, SemanticState::Other(value) if value == "disabled"));
    let visible = states.iter().any(
        |state| matches!(state, SemanticState::Other(value) if value == "showing" || value == "visible"),
    );
    let explicit_live_visibility = ["sensitive", "focusable"].into_iter().all(|expected| {
        states
            .iter()
            .any(|state| matches!(state, SemanticState::Other(value) if value == expected))
    });
    let unavailable = states.iter().any(|state| {
        matches!(state, SemanticState::ReadOnly)
            || matches!(state, SemanticState::Other(value) if value == "defunct" || value == "disabled")
    });
    enabled && (visible || !explicit_live_visibility) && !unavailable
}

/// ReadOnly describes editable content, not whether an explicitly advertised
/// Action (for example copy) can be invoked.
pub(crate) fn is_public_action_target(states: &[SemanticState]) -> bool {
    let states: Vec<_> = states
        .iter()
        .filter(|s| **s != SemanticState::ReadOnly)
        .cloned()
        .collect();
    is_current_action_target(&states)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_action_is_independent_of_content_readonly_state() {
        assert!(is_public_action_target(&[SemanticState::ReadOnly]));
        assert!(!is_public_action_target(&[SemanticState::Other(
            "defunct".into()
        )]));
    }

    fn actions(names: &[&str]) -> Vec<SemanticAction> {
        names
            .iter()
            .enumerate()
            .map(|(index, name)| SemanticAction {
                index: index as i32,
                name: (*name).to_owned(),
                description: None,
                keybinding: None,
            })
            .collect()
    }

    #[test]
    fn menu_entry_requires_an_explicit_public_opening_action() {
        assert_eq!(
            interaction_capability(
                &SemanticRole::Menu,
                &[],
                &actions(&["click"]),
                &[],
                &[],
                &[]
            ),
            InteractionCapability::OpenMenu
        );
        assert_eq!(
            interaction_capability(&SemanticRole::Menu, &[], &[], &[], &[], &[]),
            InteractionCapability::None
        );
    }

    #[test]
    fn resolves_button_action_by_semantic_preference_case_insensitively() {
        let available = actions(&["show-menu", "Click", "press"]);
        let resolved =
            resolve_action(&SemanticRole::Button, &available, UiIntent::Activate).unwrap();
        assert_eq!(resolved.index, 1);
        assert_eq!(resolved.name, "Click");
    }

    #[test]
    fn reports_missing_compatible_action() {
        let available = actions(&["show-menu"]);
        assert!(matches!(
            resolve_action(&SemanticRole::Button, &available, UiIntent::Activate),
            Err(ActionResolutionError::NoCompatibleAction { .. })
        ));
        assert_eq!(
            resolve_action(&SemanticRole::Button, &[], UiIntent::Activate),
            Err(ActionResolutionError::NoActions)
        );
    }

    #[test]
    fn resolves_a_single_explicit_custom_action() {
        let available = actions(&["open-document"]);
        let resolved =
            resolve_action(&SemanticRole::Button, &available, UiIntent::Activate).unwrap();
        assert_eq!(resolved.name, "open-document");
    }

    #[test]
    fn does_not_guess_between_multiple_custom_actions() {
        let available = actions(&["open-document", "open-properties"]);
        assert!(matches!(
            resolve_action(&SemanticRole::Button, &available, UiIntent::Activate),
            Err(ActionResolutionError::NoCompatibleAction { .. })
        ));
    }

    #[test]
    fn resolver_is_role_aware_and_never_falls_back_to_action_zero() {
        let distinct_operations = actions(&["delete", "open", "properties"]);
        assert!(matches!(
            resolve_action(
                &SemanticRole::Button,
                &distinct_operations,
                UiIntent::Activate
            ),
            Err(ActionResolutionError::NoCompatibleAction { .. })
        ));
        assert!(matches!(
            resolve_action(
                &SemanticRole::Unknown("custom".to_owned()),
                &distinct_operations,
                UiIntent::Activate
            ),
            Err(ActionResolutionError::NoCompatibleAction { .. })
        ));
    }

    #[test]
    fn capability_requires_a_role_compatible_advertised_action() {
        let selectable = [
            SemanticState::Enabled,
            SemanticState::Other("showing".to_owned()),
        ];
        assert_eq!(
            interaction_capability(
                &SemanticRole::Button,
                &[],
                &actions(&["Click"]),
                &[],
                &[],
                &[]
            ),
            InteractionCapability::Activate
        );
        assert_eq!(
            interaction_capability(&SemanticRole::CheckBox, &[], &[], &[], &[], &[]),
            InteractionCapability::None
        );
        assert_eq!(
            interaction_capability(
                &SemanticRole::TextInput,
                &[],
                &actions(&["Activate"]),
                &[],
                &[],
                &[]
            ),
            InteractionCapability::None
        );
        assert_eq!(
            interaction_capability(
                &SemanticRole::ListItem,
                &selectable,
                &actions(&["Toggle"]),
                &[],
                &[],
                &[]
            ),
            InteractionCapability::Select
        );
        assert_eq!(
            interaction_capability(
                &SemanticRole::RadioButton,
                &[],
                &actions(&["Toggle"]),
                &[],
                &[],
                &[]
            ),
            InteractionCapability::Toggle
        );
    }

    #[test]
    fn menu_open_and_leaf_activation_are_distinct() {
        let submenu = actions(&["ShowMenu"]);
        assert!(resolve_action(&SemanticRole::MenuItem, &submenu, UiIntent::Activate).is_err());
        assert_eq!(
            resolve_action(&SemanticRole::MenuItem, &submenu, UiIntent::OpenMenu)
                .unwrap()
                .name,
            "ShowMenu"
        );

        let leaf = actions(&["Press"]);
        assert!(resolve_action(&SemanticRole::MenuItem, &leaf, UiIntent::OpenMenu).is_err());
        assert_eq!(
            resolve_action(&SemanticRole::MenuItem, &leaf, UiIntent::Activate)
                .unwrap()
                .name,
            "Press"
        );
    }

    #[test]
    fn combo_role_alone_never_claims_choice_or_disclosure_capability() {
        assert_eq!(
            interaction_capability(
                &SemanticRole::ComboBox,
                &[],
                &actions(&["ShowMenu", "Press"]),
                &[],
                &[],
                &[],
            ),
            InteractionCapability::None
        );
        assert!(
            resolve_action(&SemanticRole::ComboBox, &actions(&[""]), UiIntent::OpenMenu).is_err()
        );
        assert!(
            resolve_action(
                &SemanticRole::ComboBox,
                &actions(&["ShowMenu", "Press"]),
                UiIntent::ClosePopup
            )
            .is_err()
        );
    }

    #[test]
    fn extended_role_uses_advertised_capability_and_compatible_activation_name() {
        let mut editable_states = vec![SemanticState::Other("focusable".to_owned())];
        assert_eq!(
            interaction_capability(
                &SemanticRole::Unknown("search-box".to_owned()),
                &editable_states,
                &[],
                &[SemanticCapability::EditText],
                &[],
                &[],
            ),
            InteractionCapability::EditText
        );
        editable_states.push(SemanticState::Other("disabled".to_owned()));
        assert_eq!(
            interaction_capability(
                &SemanticRole::Unknown("custom control".to_owned()),
                &editable_states,
                &actions(&["click"]),
                &[SemanticCapability::Activate],
                &[],
                &[],
            ),
            InteractionCapability::None
        );
        assert_eq!(
            interaction_capability(
                &SemanticRole::Unknown("custom control".to_owned()),
                &[SemanticState::Other("focusable".to_owned())],
                &actions(&["click"]),
                &[SemanticCapability::Activate],
                &[],
                &[],
            ),
            InteractionCapability::Activate
        );
    }

    #[test]
    fn expansion_requires_an_explicit_expansion_action_and_never_generic_toggle() {
        let collapsed = [
            SemanticState::Enabled,
            SemanticState::Other("expandable".to_owned()),
            SemanticState::Other("showing".to_owned()),
        ];
        assert_eq!(
            interaction_capability(
                &SemanticRole::TreeItem,
                &collapsed,
                &actions(&["Toggle"]),
                &[],
                &[],
                &[],
            ),
            InteractionCapability::None
        );
        assert_eq!(
            interaction_capability(
                &SemanticRole::TreeItem,
                &collapsed,
                &actions(&["listitem.toggle-expand"]),
                &[],
                &[],
                &[],
            ),
            InteractionCapability::Expand
        );
    }

    #[test]
    fn parent_selection_makes_a_gtk_style_list_item_selectable() {
        assert_eq!(
            interaction_capability(
                &SemanticRole::ListItem,
                &[
                    SemanticState::Enabled,
                    SemanticState::Other("selectable".to_owned()),
                    SemanticState::Other("showing".to_owned()),
                ],
                &actions(&["listitem.scroll-to"]),
                &[],
                &[SemanticCapability::SelectCurrentChild],
                &[],
            ),
            InteractionCapability::Select
        );
    }

    #[test]
    fn text_edit_capability_is_explicit_and_independent_of_actions() {
        assert_eq!(
            interaction_capability(
                &SemanticRole::TextInput,
                &[],
                &[],
                &[SemanticCapability::EditText],
                &[],
                &[],
            ),
            InteractionCapability::EditText
        );
        assert_eq!(
            interaction_capability(
                &SemanticRole::TextInput,
                &[],
                &actions(&["Activate"]),
                &[],
                &[],
                &[]
            ),
            InteractionCapability::None
        );
    }
}
