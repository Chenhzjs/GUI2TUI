use std::fmt;

use atspi::{Role, State};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use thiserror::Error;

const NODE_ID_PREFIX: &str = "atspi1_";
const MAC_AX_ID_PREFIX: &str = "macax1_";
const WINDOWS_UIA_ID_PREFIX: &str = "winuia1_";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BackendLocator(BackendLocatorKind);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum BackendLocatorKind {
    Atspi {
        bus_name: String,
        object_path: String,
    },
    MacAx(MacAxLocator),
    WindowsUia(WindowsUiaLocator),
}

/// Identity assigned by one macOS Accessibility backend session. Resolving an
/// element also requires the owning backend's live registry of AX objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MacAxLocator {
    pub process_id: i32,
    pub process_start: u64,
    pub session: u64,
    pub element: u64,
}

/// A UI Automation locator scoped to a live backend, process incarnation and
/// exact top-level window. The element token belongs to the backend registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowsUiaLocator {
    pub process_id: u32,
    pub process_start: u64,
    pub window: u64,
    pub session: u64,
    pub element: u64,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum BackendLocatorError {
    #[error("node ID must start with '{NODE_ID_PREFIX}'")]
    MissingPrefix,
    #[error("native Accessibility node IDs are local to the owning backend session")]
    SessionLocal,
    #[error("node ID payload is not valid URL-safe Base64")]
    InvalidBase64,
    #[error("node ID payload is not valid UTF-8")]
    InvalidUtf8,
    #[error("node ID payload does not contain a bus name and object path")]
    MissingSeparator,
    #[error("node ID contains an invalid AT-SPI unique bus name: {0}")]
    InvalidBusName(String),
    #[error("node ID contains an invalid D-Bus object path: {0}")]
    InvalidObjectPath(String),
}

impl BackendLocator {
    pub fn new(bus_name: impl Into<String>, object_path: impl Into<String>) -> Self {
        Self(BackendLocatorKind::Atspi {
            bus_name: bus_name.into(),
            object_path: object_path.into(),
        })
    }

    pub fn macos_ax(identity: MacAxLocator) -> Self {
        Self(BackendLocatorKind::MacAx(identity))
    }

    pub fn windows_uia(identity: WindowsUiaLocator) -> Self {
        Self(BackendLocatorKind::WindowsUia(identity))
    }

    pub fn as_atspi(&self) -> Option<(&str, &str)> {
        match &self.0 {
            BackendLocatorKind::Atspi {
                bus_name,
                object_path,
            } => Some((bus_name, object_path)),
            BackendLocatorKind::MacAx(_) | BackendLocatorKind::WindowsUia(_) => None,
        }
    }

    pub fn as_macos_ax(&self) -> Option<MacAxLocator> {
        match self.0 {
            BackendLocatorKind::Atspi { .. } | BackendLocatorKind::WindowsUia(_) => None,
            BackendLocatorKind::MacAx(identity) => Some(identity),
        }
    }

    pub fn as_windows_uia(&self) -> Option<WindowsUiaLocator> {
        match self.0 {
            BackendLocatorKind::WindowsUia(identity) => Some(identity),
            BackendLocatorKind::Atspi { .. } | BackendLocatorKind::MacAx(_) => None,
        }
    }

    /// AT-SPI-only access. Shared code should use `as_atspi` if it needs a
    /// D-Bus address for a locator of unknown origin.
    pub fn bus_name(&self) -> &str {
        self.as_atspi().expect("AT-SPI locator required").0
    }

    /// AT-SPI-only access. See `as_atspi` for mixed-backend code.
    pub fn object_path(&self) -> &str {
        self.as_atspi().expect("AT-SPI locator required").1
    }

    pub fn encode(&self) -> String {
        match &self.0 {
            BackendLocatorKind::Atspi {
                bus_name,
                object_path,
            } => {
                let raw = format!("{bus_name}\0{object_path}");
                format!("{NODE_ID_PREFIX}{}", URL_SAFE_NO_PAD.encode(raw))
            }
            BackendLocatorKind::MacAx(identity) => format!(
                "{MAC_AX_ID_PREFIX}{:x}_{:x}_{:x}_{:x}",
                identity.process_id, identity.process_start, identity.session, identity.element
            ),
            BackendLocatorKind::WindowsUia(identity) => format!(
                "{WINDOWS_UIA_ID_PREFIX}{:x}_{:x}_{:x}_{:x}_{:x}",
                identity.process_id,
                identity.process_start,
                identity.window,
                identity.session,
                identity.element
            ),
        }
    }

    /// Decode an AT-SPI address supplied through the existing inspector wire
    /// format. Native IDs are display references owned by their live backend.
    pub fn decode(encoded: &str) -> Result<Self, BackendLocatorError> {
        if encoded.starts_with(MAC_AX_ID_PREFIX) || encoded.starts_with(WINDOWS_UIA_ID_PREFIX) {
            return Err(BackendLocatorError::SessionLocal);
        }
        let payload = encoded
            .strip_prefix(NODE_ID_PREFIX)
            .ok_or(BackendLocatorError::MissingPrefix)?;
        let raw = URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| BackendLocatorError::InvalidBase64)?;
        let raw = String::from_utf8(raw).map_err(|_| BackendLocatorError::InvalidUtf8)?;
        let (bus_name, object_path) = raw
            .split_once('\0')
            .ok_or(BackendLocatorError::MissingSeparator)?;

        zbus::names::UniqueName::try_from(bus_name)
            .map_err(|_| BackendLocatorError::InvalidBusName(bus_name.to_owned()))?;
        zbus::zvariant::ObjectPath::try_from(object_path)
            .map_err(|_| BackendLocatorError::InvalidObjectPath(object_path.to_owned()))?;

        Ok(Self::new(bus_name, object_path))
    }
}

impl fmt::Display for BackendLocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode())
    }
}

/// Compact identity assigned while building one semantic snapshot.
///
/// Runtime IDs are suitable for focus, renderer state, and hit testing. They are
/// deliberately regenerated on refresh and cannot address backend objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RuntimeNodeId(u64);

impl RuntimeNodeId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for RuntimeNodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SemanticRole {
    Application,
    Window,
    Dialog,
    Container,
    Label,
    Button,
    ToggleButton,
    CheckBox,
    RadioButton,
    Text,
    TextInput,
    Document,
    Toolbar,
    Navigation,
    Search,
    Main,
    Section,
    Article,
    Sidebar,
    Footer,
    Heading,
    Paragraph,
    Link,
    Image,
    Quote,
    Landmark,
    Form,
    Comment,
    Audio,
    Video,
    ComboBox,
    MenuBar,
    Menu,
    MenuItem,
    List,
    ListItem,
    Tab,
    TabList,
    Tree,
    TreeItem,
    Table,
    Row,
    Cell,
    Slider,
    ProgressBar,
    StatusBar,
    Unknown(String),
}

/// Semantic kind for editable text controls.
///
/// This is intentionally separate from AT-SPI's `sensitive` state, which means
/// that a control can respond to user input and says nothing about secrecy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextInputKind {
    Plain,
    Password,
}

impl From<Role> for SemanticRole {
    fn from(role: Role) -> Self {
        match role {
            Role::Application => Self::Application,
            Role::Frame | Role::Window | Role::InternalFrame => Self::Window,
            Role::Dialog | Role::Alert | Role::FileChooser | Role::ColorChooser => Self::Dialog,
            Role::Panel
            | Role::Filler
            | Role::RootPane
            | Role::ScrollPane
            | Role::Viewport
            | Role::Grouping => Self::Container,
            Role::Section => Self::Section,
            Role::Article => Self::Article,
            Role::Form => Self::Form,
            Role::Label | Role::Static | Role::Caption => Self::Label,
            Role::Button | Role::PushButtonMenu => Self::Button,
            Role::ToggleButton => Self::ToggleButton,
            Role::CheckBox | Role::CheckMenuItem => Self::CheckBox,
            Role::RadioButton | Role::RadioMenuItem => Self::RadioButton,
            Role::Text | Role::Terminal => Self::Text,
            Role::Paragraph => Self::Paragraph,
            Role::Entry | Role::PasswordText | Role::DateEditor | Role::Editbar => Self::TextInput,
            Role::DocumentFrame
            | Role::DocumentSpreadsheet
            | Role::DocumentPresentation
            | Role::DocumentText
            | Role::DocumentWeb
            | Role::DocumentEmail
            | Role::HTMLContainer => Self::Document,
            Role::ToolBar => Self::Toolbar,
            Role::DirectoryPane => Self::Sidebar,
            Role::Footer => Self::Footer,
            Role::Heading | Role::Header => Self::Heading,
            Role::Link => Self::Link,
            Role::Image | Role::ImageMap | Role::Icon => Self::Image,
            Role::BlockQuote => Self::Quote,
            Role::Landmark => Self::Landmark,
            Role::Comment | Role::Footnote => Self::Comment,
            Role::Audio => Self::Audio,
            Role::Video => Self::Video,
            Role::ComboBox => Self::ComboBox,
            Role::MenuBar => Self::MenuBar,
            Role::Menu | Role::PopupMenu => Self::Menu,
            Role::MenuItem | Role::TearoffMenuItem => Self::MenuItem,
            Role::List | Role::ListBox => Self::List,
            Role::ListItem => Self::ListItem,
            Role::PageTab => Self::Tab,
            Role::PageTabList => Self::TabList,
            Role::Tree | Role::TreeTable => Self::Tree,
            Role::TreeItem => Self::TreeItem,
            Role::Table => Self::Table,
            Role::TableRow => Self::Row,
            Role::TableCell | Role::ColumnHeader | Role::RowHeader => Self::Cell,
            Role::Slider | Role::ScrollBar | Role::SpinButton | Role::Dial => Self::Slider,
            Role::ProgressBar | Role::LevelBar => Self::ProgressBar,
            Role::StatusBar => Self::StatusBar,
            other => Self::Unknown(other.name().to_owned()),
        }
    }
}

impl SemanticRole {
    pub fn from_atspi(role: Role, editable: bool) -> Self {
        // Some providers expose editable controls such as search boxes as an
        // unknown/extended text role. EditableText is the stronger semantic
        // signal, so normalize those nodes to the common text-input model.
        if matches!(role, Role::Text | Role::Unknown) && editable {
            Self::TextInput
        } else {
            Self::from(role)
        }
    }
}

impl fmt::Display for SemanticRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Application => f.write_str("Application"),
            Self::Window => f.write_str("Window"),
            Self::Dialog => f.write_str("Dialog"),
            Self::Container => f.write_str("Container"),
            Self::Label => f.write_str("Label"),
            Self::Button => f.write_str("Button"),
            Self::ToggleButton => f.write_str("ToggleButton"),
            Self::CheckBox => f.write_str("CheckBox"),
            Self::RadioButton => f.write_str("RadioButton"),
            Self::Text => f.write_str("Text"),
            Self::TextInput => f.write_str("TextInput"),
            Self::Document => f.write_str("Document"),
            Self::Toolbar => f.write_str("Toolbar"),
            Self::Navigation => f.write_str("Navigation"),
            Self::Search => f.write_str("Search"),
            Self::Main => f.write_str("Main"),
            Self::Section => f.write_str("Section"),
            Self::Article => f.write_str("Article"),
            Self::Sidebar => f.write_str("Sidebar"),
            Self::Footer => f.write_str("Footer"),
            Self::Heading => f.write_str("Heading"),
            Self::Paragraph => f.write_str("Paragraph"),
            Self::Link => f.write_str("Link"),
            Self::Image => f.write_str("Image"),
            Self::Quote => f.write_str("Quote"),
            Self::Landmark => f.write_str("Landmark"),
            Self::Form => f.write_str("Form"),
            Self::Comment => f.write_str("Comment"),
            Self::Audio => f.write_str("Audio"),
            Self::Video => f.write_str("Video"),
            Self::ComboBox => f.write_str("ComboBox"),
            Self::MenuBar => f.write_str("MenuBar"),
            Self::Menu => f.write_str("Menu"),
            Self::MenuItem => f.write_str("MenuItem"),
            Self::List => f.write_str("List"),
            Self::ListItem => f.write_str("ListItem"),
            Self::Tab => f.write_str("Tab"),
            Self::TabList => f.write_str("TabList"),
            Self::Tree => f.write_str("Tree"),
            Self::TreeItem => f.write_str("TreeItem"),
            Self::Table => f.write_str("Table"),
            Self::Row => f.write_str("Row"),
            Self::Cell => f.write_str("Cell"),
            Self::Slider => f.write_str("Slider"),
            Self::ProgressBar => f.write_str("ProgressBar"),
            Self::StatusBar => f.write_str("StatusBar"),
            Self::Unknown(original) => write!(f, "Unknown({original})"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SemanticState {
    Checked,
    Selected,
    Expanded,
    Collapsed,
    Enabled,
    Focused,
    Editable,
    Pressed,
    Busy,
    Indeterminate,
    ReadOnly,
    Other(String),
}

impl From<State> for SemanticState {
    fn from(state: State) -> Self {
        match state {
            State::Checked => Self::Checked,
            State::Selected => Self::Selected,
            State::Expanded => Self::Expanded,
            State::Collapsed => Self::Collapsed,
            State::Enabled => Self::Enabled,
            State::Focused => Self::Focused,
            State::Editable => Self::Editable,
            State::Pressed => Self::Pressed,
            State::Busy => Self::Busy,
            State::Indeterminate => Self::Indeterminate,
            State::ReadOnly => Self::ReadOnly,
            other => Self::Other(other.to_string()),
        }
    }
}

impl fmt::Display for SemanticState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = match self {
            Self::Checked => "checked",
            Self::Selected => "selected",
            Self::Expanded => "expanded",
            Self::Collapsed => "collapsed",
            Self::Enabled => "enabled",
            Self::Focused => "focused",
            Self::Editable => "editable",
            Self::Pressed => "pressed",
            Self::Busy => "busy",
            Self::Indeterminate => "indeterminate",
            Self::ReadOnly => "read-only",
            Self::Other(value) => value,
        };
        f.write_str(value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticAction {
    pub index: i32,
    pub name: String,
    pub description: Option<String>,
    pub keybinding: Option<String>,
}

/// Backend-independent capabilities advertised by a semantic node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SemanticCapability {
    /// The node advertises a safe generic activation operation.
    Activate,
    /// The container can select one of its direct children.
    SelectChildren,
    /// A single-selection collection can select one exact current direct child.
    ///
    /// The child index is deliberately not part of this capability: it is
    /// resolved from fresh structure immediately before the backend call.
    SelectCurrentChild,
    /// A single-selection Table can select the row containing one exact
    /// current realized cell through the public Table interface.
    SelectCurrentTableRow,
    /// A plain text input supports atomic replacement through AT-SPI.
    EditText,
    /// A finite bounded AT-SPI Value with a positive advertised increment.
    Value,
    /// A runtime-qualified complete, leaf, multiline plain-text target.
    EditComplexText,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebugInfo {
    pub atspi_role: String,
    pub bus_name: String,
    pub object_path: String,
    pub interfaces: Vec<String>,
    pub geometry: Option<Geometry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeTruncation {
    /// Provider-managed logical descendants are not fully realized.
    ManagedDescendants,
    MaxDepth {
        limit: usize,
    },
    MaxNodes {
        limit: usize,
    },
    OperationTimeout {
        operation: &'static str,
        node_id: String,
    },
    ReadFailure {
        operation: &'static str,
        node_id: String,
    },
}

impl fmt::Display for TreeTruncation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ManagedDescendants => {
                write!(f, "tree partial: provider manages unrealized descendants")
            }
            Self::MaxDepth { limit } => write!(f, "tree truncated: max depth={limit}"),
            Self::MaxNodes { limit } => write!(f, "tree truncated: max nodes={limit}"),
            Self::OperationTimeout { operation, node_id } => {
                write!(f, "tree incomplete: {operation} timed out on {node_id}")
            }
            Self::ReadFailure { operation, node_id } => {
                write!(f, "tree incomplete: {operation} unavailable on {node_id}")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticNode {
    pub runtime_id: RuntimeNodeId,
    pub backend_locator: BackendLocator,
    /// Original child position in the direct parent, if this is not a root.
    pub index_in_parent: Option<usize>,
    pub role: SemanticRole,
    pub name: Option<String>,
    pub description: Option<String>,
    pub value: Option<String>,
    /// Present only when `role` is `SemanticRole::TextInput`.
    pub text_input_kind: Option<TextInputKind>,
    pub states: Vec<SemanticState>,
    pub actions: Vec<SemanticAction>,
    pub capabilities: Vec<SemanticCapability>,
    pub children: Vec<SemanticNode>,
    pub truncations: Vec<TreeTruncation>,
    pub debug: DebugInfo,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_locator_round_trip() {
        let id = BackendLocator::new(":1.42", "/org/a11y/atspi/accessible/17");
        let encoded = id.encode();
        assert_eq!(
            encoded,
            "atspi1_OjEuNDIAL29yZy9hMTF5L2F0c3BpL2FjY2Vzc2libGUvMTc"
        );
        assert_eq!(BackendLocator::decode(&encoded).unwrap(), id);
    }

    #[test]
    fn macos_locator_preserves_session_and_process_identity() {
        let identity = MacAxLocator {
            process_id: 20,
            process_start: 1234,
            session: 1,
            element: 2,
        };
        let locator = BackendLocator::macos_ax(identity);
        assert_eq!(locator.as_macos_ax(), Some(identity));
        assert_eq!(locator.as_atspi(), None);
        assert_eq!(
            BackendLocator::decode(&locator.encode()),
            Err(BackendLocatorError::SessionLocal)
        );
        for other in [
            MacAxLocator {
                process_start: 1235,
                ..identity
            },
            MacAxLocator {
                session: 2,
                ..identity
            },
        ] {
            let other = BackendLocator::macos_ax(other);
            assert_ne!(locator, other);
            assert_ne!(locator.encode(), other.encode());
        }
    }

    #[test]
    fn windows_locator_is_scoped_to_process_window_and_session() {
        let identity = WindowsUiaLocator {
            process_id: 7,
            process_start: 8,
            window: 9,
            session: 10,
            element: 11,
        };
        let locator = BackendLocator::windows_uia(identity);
        assert_eq!(locator.as_windows_uia(), Some(identity));
        assert_eq!(locator.as_atspi(), None);
        assert_eq!(
            BackendLocator::decode(&locator.encode()),
            Err(BackendLocatorError::SessionLocal)
        );
        for other in [
            WindowsUiaLocator {
                process_start: 18,
                ..identity
            },
            WindowsUiaLocator {
                window: 19,
                ..identity
            },
            WindowsUiaLocator {
                session: 20,
                ..identity
            },
        ] {
            assert_ne!(locator, BackendLocator::windows_uia(other));
        }
    }

    #[test]
    fn invalid_node_ids_are_rejected() {
        assert_eq!(
            BackendLocator::decode("abc"),
            Err(BackendLocatorError::MissingPrefix)
        );
        assert!(matches!(
            BackendLocator::decode("atspi1_!!!"),
            Err(BackendLocatorError::InvalidBase64)
        ));
    }

    #[test]
    fn runtime_node_id_is_compact_and_copyable() {
        let id = RuntimeNodeId::new(42);
        let copied = id;
        assert_eq!(copied.get(), 42);
        assert_eq!(std::mem::size_of::<RuntimeNodeId>(), 8);
    }

    #[test]
    fn maps_representative_roles() {
        assert_eq!(
            SemanticRole::from(Role::Application),
            SemanticRole::Application
        );
        assert_eq!(SemanticRole::from(Role::Entry), SemanticRole::TextInput);
        assert_eq!(SemanticRole::from(Role::ComboBox), SemanticRole::ComboBox);
        assert_eq!(SemanticRole::from(Role::ToolBar), SemanticRole::Toolbar);
        assert_eq!(SemanticRole::from(Role::Section), SemanticRole::Section);
        assert_eq!(SemanticRole::from(Role::Article), SemanticRole::Article);
        assert_eq!(SemanticRole::from(Role::Footer), SemanticRole::Footer);
        assert_eq!(SemanticRole::from(Role::PageTab), SemanticRole::Tab);
        assert_eq!(
            SemanticRole::from_atspi(Role::Text, true),
            SemanticRole::TextInput
        );
        assert_eq!(
            SemanticRole::from_atspi(Role::Text, false),
            SemanticRole::Text
        );
        assert_eq!(
            SemanticRole::from_atspi(Role::Unknown, true),
            SemanticRole::TextInput
        );
        assert_eq!(SemanticRole::from(Role::Image), SemanticRole::Image);
        assert_eq!(
            SemanticRole::from(Role::DocumentWeb),
            SemanticRole::Document
        );
        assert_eq!(SemanticRole::from(Role::Heading), SemanticRole::Heading);
    }

    #[test]
    fn maps_representative_states() {
        assert_eq!(SemanticState::from(State::Checked), SemanticState::Checked);
        assert_eq!(
            SemanticState::from(State::Focusable),
            SemanticState::Other("focusable".to_owned())
        );
        assert_eq!(
            SemanticState::from(State::Sensitive),
            SemanticState::Other("sensitive".to_owned())
        );
    }
}
