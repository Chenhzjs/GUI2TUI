//! Native macOS Accessibility transport. AX and Objective-C objects remain on
//! one worker thread; the runtime exchanges owned snapshots and opaque IDs.

use std::{
    collections::{HashMap, HashSet},
    ffi::{c_char, c_void},
    ptr,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use thiserror::Error;

use super::{ApplicationRef, InspectOptions, external_text_limit};
use crate::semantic::{
    BackendLocator, DebugInfo, Geometry, MacAxLocator, RuntimeIdAllocator, SemanticAction,
    SemanticCapability, SemanticNode, SemanticRole, SemanticState, TextInputKind, TreeTruncation,
};

const APPLICATION_ROLE: &str = "AXApplication";
const WINDOW_ROLE: &str = "AXWindow";
const SHEET_ROLE: &str = "AXSheet";
const VALUE: &str = "AXValue";
const ROLE: &str = "AXRole";
const SUBROLE: &str = "AXSubrole";
const CHILDREN: &str = "AXChildren";
const MAX_SCOPE_CHILDREN: usize = 512;
const MAX_SCOPE_DEPTH: usize = 128;
const MAX_METADATA_BYTES: usize = 16 * 1024;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Error)]
pub enum MacAxError {
    #[error(
        "macOS Accessibility permission is required for this process; enable the launching application in System Settings → Privacy & Security → Accessibility"
    )]
    AccessibilityPermissionDenied,
    #[error("macOS Accessibility worker is unavailable")]
    WorkerUnavailable,
    #[error("macOS Accessibility could not {operation}: AXError {code}")]
    Native { operation: &'static str, code: i32 },
    #[error("the selected macOS Accessibility application or element is stale")]
    Stale,
    #[error("the macOS Accessibility target is outside the current window or modal scope")]
    OutsideScope,
    #[error("macOS Accessibility could not establish the current window or modal scope")]
    ScopeUnavailable,
    #[error("macOS Accessibility did not expose {0} in the required form")]
    Unsupported(&'static str),
    #[error("the macOS Accessibility text changed since it was read")]
    TextConflict,
    #[error("macOS Accessibility text exceeds the configured byte limit")]
    TextTooLarge,
    #[error("macOS Accessibility no longer advertises the exact action '{0}'")]
    ActionUnavailable(String),
}

type Result<T> = std::result::Result<T, MacAxError>;
type Job = Box<dyn FnOnce(&mut NativeAx) + Send>;

#[derive(Clone)]
pub struct MacAxBackend {
    worker: mpsc::Sender<Job>,
}

impl std::fmt::Debug for MacAxBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MacAxBackend").finish_non_exhaustive()
    }
}

impl MacAxBackend {
    pub fn connect(timeout: Duration) -> Result<Self> {
        // AXIsProcessTrusted only observes the grant. AXIsProcessTrustedWithOptions
        // is the API that could prompt the user.
        if !trusted() {
            return Err(MacAxError::AccessibilityPermissionDenied);
        }
        let (worker, jobs) = mpsc::channel::<Job>();
        thread::Builder::new()
            .name("gui2tui-macos-ax".into())
            .spawn(move || {
                let mut native = NativeAx::new(timeout);
                for job in jobs {
                    let _pool = AutoreleasePool::new();
                    job(&mut native);
                }
            })
            .map_err(|_| MacAxError::WorkerUnavailable)?;
        Ok(Self { worker })
    }

    fn call<T: Send + 'static>(
        &self,
        action: impl FnOnce(&mut NativeAx) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (send, receive) = mpsc::sync_channel(1);
        self.worker
            .send(Box::new(move |native| {
                let _ = send.send(action(native));
            }))
            .map_err(|_| MacAxError::WorkerUnavailable)?;
        receive.recv().map_err(|_| MacAxError::WorkerUnavailable)?
    }

    pub fn applications(&self) -> Result<Vec<ApplicationRef>> {
        self.call(NativeAx::applications)
    }

    pub fn inspect(
        &self,
        locator: &BackendLocator,
        options: InspectOptions,
    ) -> Result<SemanticNode> {
        let locator = native_locator(locator)?;
        self.call(move |native| native.inspect(locator, options))
    }

    pub fn refresh_node(&self, locator: &BackendLocator, verbose: bool) -> Result<SemanticNode> {
        let locator = native_locator(locator)?;
        self.call(move |native| {
            let (element, surface) = if native.is_application_root(locator) {
                native.require_owner(locator)?;
                (native.apps[&locator.into()].root.clone(), None)
            } else {
                let target = native.current_target(locator)?;
                (target.element, target.surface)
            };
            let options = InspectOptions {
                verbose,
                max_depth: 0,
                max_nodes: 1,
            };
            let mut reader = TreeReader::new(native, locator.into(), options);
            let mut node = reader.describe(&element, locator, None)?;
            if let Some(surface) = surface {
                surface.publish(&mut node);
            }
            Ok(node)
        })
    }

    pub fn refresh_subtree(
        &self,
        locator: &BackendLocator,
        options: InspectOptions,
    ) -> Result<SemanticNode> {
        let locator = native_locator(locator)?;
        self.call(move |native| {
            if native.is_application_root(locator) {
                return native.inspect(locator, options);
            }
            let target = native.current_target(locator)?;
            let mut node =
                TreeReader::new(native, locator.into(), options).read(target.element, None, 0)?;
            if let Some(surface) = target.surface {
                surface.publish(&mut node);
            }
            Ok(node)
        })
    }

    pub fn is_owner_alive(&self, locator: &BackendLocator) -> Result<bool> {
        let locator = native_locator(locator)?;
        self.call(move |native| Ok(native.is_owner_alive(locator)))
    }

    pub fn read_text(&self, locator: &BackendLocator) -> Result<String> {
        let locator = native_locator(locator)?;
        self.call(move |native| {
            let element = native.current_target(locator)?.element;
            native.require_plain_text(&element)?;
            native.text_value(&element)
        })
    }

    /// Returns after the provider accepts delivery. The caller must still
    /// confirm exact text using a fresh scoped read.
    pub fn deliver_set_text(
        &self,
        locator: &BackendLocator,
        expected: Option<&str>,
        desired: &str,
    ) -> Result<()> {
        if desired.len() > external_text_limit() {
            return Err(MacAxError::TextTooLarge);
        }
        let locator = native_locator(locator)?;
        let expected = expected.map(str::to_owned);
        let desired = desired.to_owned();
        self.call(move |native| {
            let element = native.current_target(locator)?.element;
            native.require_plain_text(&element)?;
            if native.boolean(&element, "AXEnabled")? == Some(false)
                || !native.settable(&element, VALUE)?
            {
                return Err(MacAxError::Unsupported("a writable AXValue"));
            }
            let element = native.current_target(locator)?.element;
            native.require_plain_text(&element)?;
            let current = native.text_value(&element)?;
            if expected
                .as_ref()
                .is_some_and(|expected| *expected != current)
            {
                return Err(MacAxError::TextConflict);
            }
            let desired = CfObject::string(&desired)?;
            let attribute = CfObject::string(VALUE)?;
            native.require_owner(locator)?;
            // SAFETY: Both arguments and the exact validated AXUIElement are retained.
            let code = unsafe { AXUIElementSetAttributeValue(element.0, attribute.0, desired.0) };
            check_ax("set AXValue", code)
        })
    }

    pub fn invoke_action(&self, locator: &BackendLocator, name: &str) -> Result<SemanticAction> {
        let locator = native_locator(locator)?;
        let name = name.to_owned();
        self.call(move |native| {
            let element = native.current_target(locator)?.element;
            if native.boolean(&element, "AXEnabled")? == Some(false) {
                return Err(MacAxError::ActionUnavailable(name));
            }
            let role = native
                .string_attribute(&element, ROLE, MAX_METADATA_BYTES)?
                .ok_or(MacAxError::Stale)?;
            let subrole = native.string_attribute(&element, SUBROLE, MAX_METADATA_BYTES)?;
            if is_secure_role(&role, subrole.as_deref()) {
                return Err(MacAxError::ActionUnavailable(name));
            }
            let actions = native.action_names(&element)?;
            let mut matches = actions
                .iter()
                .enumerate()
                .filter(|(_, action)| semantic_action_name(action, &role) == name);
            let Some((index, action)) = matches.next() else {
                return Err(MacAxError::ActionUnavailable(name));
            };
            if matches.next().is_some() {
                return Err(MacAxError::ActionUnavailable(name));
            }
            let action = CfObject::string(action)?;
            native.require_owner(locator)?;
            // SAFETY: The exact validated element and advertised CFString action are retained.
            let code = unsafe { AXUIElementPerformAction(element.0, action.0) };
            check_ax("perform the advertised action", code)?;
            Ok(SemanticAction {
                index: index as i32,
                name,
                description: None,
                keybinding: None,
            })
        })
    }
}

fn native_locator(locator: &BackendLocator) -> Result<MacAxLocator> {
    locator.as_macos_ax().ok_or(MacAxError::Stale)
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Process {
    pid: i32,
    start: u64,
}

impl From<MacAxLocator> for Process {
    fn from(locator: MacAxLocator) -> Self {
        Self {
            pid: locator.process_id,
            start: locator.process_start,
        }
    }
}

struct RunningApp {
    name: String,
    token: u64,
    root: CfObject,
}

struct RegisteredElement {
    object: CfObject,
    process: Process,
}

struct NativeAx {
    session: u64,
    next_element: u64,
    message_timeout: f32,
    tree_timeout: Duration,
    apps: HashMap<Process, RunningApp>,
    elements: HashMap<u64, RegisteredElement>,
    by_hash: HashMap<usize, Vec<u64>>,
}

impl NativeAx {
    fn new(timeout: Duration) -> Self {
        Self {
            session: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            next_element: 1,
            message_timeout: timeout.as_secs_f32().clamp(0.05, 5.0),
            tree_timeout: timeout
                .saturating_mul(2)
                .clamp(Duration::from_secs(4), Duration::from_secs(12)),
            apps: HashMap::new(),
            elements: HashMap::new(),
            by_hash: HashMap::new(),
        }
    }

    fn applications(&mut self) -> Result<Vec<ApplicationRef>> {
        if !trusted() {
            return Err(MacAxError::AccessibilityPermissionDenied);
        }
        let mut processes = discover_applications()?;
        self.apps
            .retain(|process, _| process_start(process.pid) == Some(process.start));
        self.elements
            .retain(|_, entry| self.apps.contains_key(&entry.process));
        self.rebuild_hashes();
        processes.sort_by(|(first, left), (second, right)| {
            left.to_lowercase()
                .cmp(&right.to_lowercase())
                .then(first.pid.cmp(&second.pid))
        });
        let mut results = Vec::new();
        for (process, name) in processes {
            if !self.apps.contains_key(&process) {
                // SAFETY: The positive PID came from the application inventory.
                let Some(root) =
                    CfObject::owned(unsafe { AXUIElementCreateApplication(process.pid) })
                else {
                    continue;
                };
                self.configure(&root)?;
                let token = self.allocate();
                self.apps.insert(
                    process,
                    RunningApp {
                        name: name.clone(),
                        token,
                        root,
                    },
                );
            }
            let locator = self.locator(process, self.apps[&process].token);
            results.push(ApplicationRef::from_macos_ax(
                results.len() + 1,
                name,
                BackendLocator::macos_ax(locator),
            ));
        }
        Ok(results)
    }

    fn inspect(&mut self, locator: MacAxLocator, options: InspectOptions) -> Result<SemanticNode> {
        self.require_owner(locator)?;
        if !self.is_application_root(locator) {
            return Err(MacAxError::Stale);
        }
        let process: Process = locator.into();
        let app = &self.apps[&process];
        let root = app.root.clone();
        let name = app.name.clone();
        let scope = self.scope(&root, process)?;
        let mut reader = TreeReader::new(self, process, options);
        let mut tree = reader.describe(&root, locator, None)?;
        tree.role = SemanticRole::Application;
        tree.actions.clear();
        tree.capabilities.clear();
        if tree.name.is_none() {
            tree.name = Some(name);
        }
        if let Some(scope) = scope {
            if options.max_depth == 0 {
                tree.truncations.push(TreeTruncation::MaxDepth {
                    limit: options.max_depth,
                });
            } else if options.max_nodes <= 1 {
                tree.truncations.push(TreeTruncation::MaxNodes {
                    limit: options.max_nodes,
                });
            } else {
                let mut window = reader.read(scope.anchor, Some(0), 1)?;
                scope.surface.publish(&mut window);
                tree.children.push(window);
            }
        }
        let seen = reader.seen;
        self.require_owner(locator)?;
        self.elements
            .retain(|token, entry| entry.process != process || seen.contains(token));
        self.rebuild_hashes();
        Ok(tree)
    }

    fn is_application_root(&self, locator: MacAxLocator) -> bool {
        locator.session == self.session
            && self
                .apps
                .get(&locator.into())
                .is_some_and(|app| app.token == locator.element)
    }

    fn is_owner_alive(&self, locator: MacAxLocator) -> bool {
        locator.session == self.session
            && self.apps.contains_key(&locator.into())
            && process_start(locator.process_id) == Some(locator.process_start)
    }

    fn require_owner(&self, locator: MacAxLocator) -> Result<()> {
        if !trusted() {
            return Err(MacAxError::AccessibilityPermissionDenied);
        }
        if self.is_owner_alive(locator) {
            Ok(())
        } else {
            Err(MacAxError::Stale)
        }
    }

    fn current_target(&self, locator: MacAxLocator) -> Result<CurrentTarget> {
        self.require_owner(locator)?;
        let process: Process = locator.into();
        let target = self
            .elements
            .get(&locator.element)
            .filter(|entry| entry.process == process)
            .ok_or(MacAxError::Stale)?;
        let app = &self.apps[&process].root;
        let scope = self.scope(app, process)?.ok_or(MacAxError::OutsideScope)?;
        self.validate_pid(&target.object, process)?;
        self.require_in_scope(&target.object, &scope, process)?;
        self.require_owner(locator)?;
        Ok(CurrentTarget {
            element: target.object.clone(),
            surface: target.object.equal(&scope.anchor).then_some(scope.surface),
        })
    }

    fn require_in_scope(&self, target: &CfObject, scope: &Scope, process: Process) -> Result<()> {
        if let Some(window) = self.element(target, "AXWindow")?
            && !window.equal(&scope.window)
            && !window.equal(&scope.anchor)
        {
            return Err(MacAxError::OutsideScope);
        }
        let mut current = target.clone();
        for _ in 0..MAX_SCOPE_DEPTH {
            if self.boolean(&current, "AXHidden")? == Some(true) {
                return Err(MacAxError::OutsideScope);
            }
            if current.equal(&scope.anchor) {
                return Ok(());
            }
            let parent = self
                .element(&current, "AXParent")?
                .ok_or(MacAxError::OutsideScope)?;
            self.validate_pid(&parent, process)?;
            if parent.equal(&current) {
                break;
            }
            current = parent;
        }
        Err(MacAxError::OutsideScope)
    }

    fn scope(&self, app: &CfObject, process: Process) -> Result<Option<Scope>> {
        if self.boolean(app, "AXHidden")? == Some(true) {
            return Ok(None);
        }
        let windows = self.scope_children(app, "AXWindows")?;
        let focused = self.element(app, "AXFocusedWindow")?;
        let main = self.element(app, "AXMainWindow")?;
        let mut modal_windows = Vec::new();
        for window in &windows {
            self.validate_pid(window, process)?;
            if self.boolean(window, "AXModal")? == Some(true)
                && self.boolean(window, "AXHidden")? != Some(true)
            {
                modal_windows.push(window);
            }
        }
        let window = match modal_windows.as_slice() {
            [window] => (*window).clone(),
            [] => {
                let candidate = focused
                    .or(main)
                    .or_else(|| (windows.len() == 1).then(|| windows[0].clone()));
                let Some(candidate) = candidate else {
                    return if windows.is_empty() {
                        Ok(None)
                    } else {
                        Err(MacAxError::ScopeUnavailable)
                    };
                };
                candidate
            }
            _ => return Err(MacAxError::ScopeUnavailable),
        };
        self.validate_pid(&window, process)?;
        if self.boolean(&window, "AXHidden")? == Some(true) {
            return Ok(None);
        }
        let role = self.string_attribute(&window, ROLE, MAX_METADATA_BYTES)?;
        if role.as_deref() == Some(SHEET_ROLE) {
            let owner = self
                .element(&window, "AXParent")?
                .ok_or(MacAxError::ScopeUnavailable)?;
            self.validate_pid(&owner, process)?;
            if self
                .string_attribute(&owner, ROLE, MAX_METADATA_BYTES)?
                .as_deref()
                != Some(WINDOW_ROLE)
            {
                return Err(MacAxError::ScopeUnavailable);
            }
            if self.boolean(&owner, "AXHidden")? == Some(true)
                || self.boolean(&owner, "AXMinimized")? == Some(true)
            {
                return Ok(None);
            }
            return Ok(Some(Scope {
                window: owner,
                anchor: window,
                surface: Surface::Modal,
            }));
        }
        if role.as_deref() != Some(WINDOW_ROLE) {
            return Err(MacAxError::ScopeUnavailable);
        }
        if self.boolean(&window, "AXMinimized")? == Some(true) {
            return Ok(None);
        }
        let mut active_sheets = Vec::new();
        for child in self.scope_children(&window, CHILDREN)? {
            self.validate_pid(&child, process)?;
            if self
                .string_attribute(&child, ROLE, MAX_METADATA_BYTES)?
                .as_deref()
                == Some(SHEET_ROLE)
                && self.boolean(&child, "AXHidden")? != Some(true)
            {
                active_sheets.push(child);
            }
        }
        let modal = !modal_windows.is_empty()
            || !active_sheets.is_empty()
            || self.boolean(&window, "AXModal")? == Some(true);
        let anchor = match active_sheets.as_slice() {
            [sheet] => sheet.clone(),
            [] => window.clone(),
            _ => return Err(MacAxError::ScopeUnavailable),
        };
        Ok(Some(Scope {
            window,
            anchor,
            surface: if modal {
                Surface::Modal
            } else {
                Surface::Window
            },
        }))
    }

    fn scope_children(&self, element: &CfObject, attribute: &str) -> Result<Vec<CfObject>> {
        let count = self.element_count(element, attribute)?;
        if count > MAX_SCOPE_CHILDREN {
            return Err(MacAxError::ScopeUnavailable);
        }
        let children = self.element_array(element, attribute, count)?;
        if children.len() != count {
            return Err(MacAxError::ScopeUnavailable);
        }
        Ok(children)
    }

    fn validate_pid(&self, element: &CfObject, process: Process) -> Result<()> {
        let mut pid = 0;
        // SAFETY: A retained AXUIElement and writable pid_t are passed.
        check_ax("identify the element owner", unsafe {
            AXUIElementGetPid(element.0, &mut pid)
        })?;
        if pid == process.pid {
            Ok(())
        } else {
            Err(MacAxError::OutsideScope)
        }
    }

    fn require_plain_text(&self, element: &CfObject) -> Result<()> {
        let role = self.string_attribute(element, ROLE, MAX_METADATA_BYTES)?;
        let subrole = self.string_attribute(element, SUBROLE, MAX_METADATA_BYTES)?;
        if !is_text_role(role.as_deref().unwrap_or_default())
            || is_secure_role(role.as_deref().unwrap_or_default(), subrole.as_deref())
        {
            return Err(MacAxError::Unsupported("a non-secret text control"));
        }
        Ok(())
    }

    fn text_value(&self, element: &CfObject) -> Result<String> {
        self.string_attribute(element, VALUE, external_text_limit())?
            .ok_or(MacAxError::Unsupported("a complete string AXValue"))
    }

    fn configure(&self, element: &CfObject) -> Result<()> {
        // SAFETY: A retained AXUIElement and a positive finite timeout are passed.
        check_ax("configure a messaging deadline", unsafe {
            AXUIElementSetMessagingTimeout(element.0, self.message_timeout)
        })
    }

    fn locator(&self, process: Process, element: u64) -> MacAxLocator {
        MacAxLocator {
            process_id: process.pid,
            process_start: process.start,
            session: self.session,
            element,
        }
    }

    fn allocate(&mut self) -> u64 {
        let token = self.next_element;
        self.next_element += 1;
        token
    }

    fn intern(&mut self, process: Process, object: &CfObject) -> MacAxLocator {
        let hash = object.hash();
        if let Some(tokens) = self.by_hash.get(&hash) {
            for token in tokens {
                let entry = &self.elements[token];
                if entry.process == process && entry.object.equal(object) {
                    return self.locator(process, *token);
                }
            }
        }
        let token = self.allocate();
        self.elements.insert(
            token,
            RegisteredElement {
                object: object.clone(),
                process,
            },
        );
        self.by_hash.entry(hash).or_default().push(token);
        self.locator(process, token)
    }

    fn rebuild_hashes(&mut self) {
        self.by_hash.clear();
        for (token, entry) in &self.elements {
            self.by_hash
                .entry(entry.object.hash())
                .or_default()
                .push(*token);
        }
    }
}

struct Scope {
    window: CfObject,
    anchor: CfObject,
    surface: Surface,
}

struct CurrentTarget {
    element: CfObject,
    surface: Option<Surface>,
}

#[derive(Clone, Copy)]
enum Surface {
    Window,
    Modal,
}

impl Surface {
    fn publish(self, node: &mut SemanticNode) {
        if !node.states.contains(&SemanticState::Other("hidden".into())) {
            // AX selected this app-local surface. macOS does not report whether
            // it is occluded or showing, so expose only its interaction status.
            node.states.push(SemanticState::Other("active".into()));
            if matches!(self, Self::Modal) {
                node.role = SemanticRole::Dialog;
                node.states.push(SemanticState::Other("modal".into()));
            }
        }
    }
}

impl NativeAx {
    fn attribute(&self, element: &CfObject, name: &str) -> Result<Option<CfObject>> {
        let name = CfObject::string(name)?;
        let mut value = ptr::null();
        // SAFETY: The retained element and attribute remain valid, and value is writable.
        let code = unsafe { AXUIElementCopyAttributeValue(element.0, name.0, &mut value) };
        optional_ax("read an attribute", code)?;
        Ok(CfObject::owned(value).filter(|value| !value.is_null()))
    }

    fn string_attribute(
        &self,
        element: &CfObject,
        name: &str,
        limit: usize,
    ) -> Result<Option<String>> {
        self.attribute(element, name)?
            .map(|value| value.as_string(limit))
            .transpose()
    }

    fn boolean(&self, element: &CfObject, name: &str) -> Result<Option<bool>> {
        self.attribute(element, name)?
            .map(|value| {
                value
                    .as_bool()
                    .ok_or(MacAxError::Unsupported("a boolean AX attribute"))
            })
            .transpose()
    }

    fn element(&self, element: &CfObject, name: &str) -> Result<Option<CfObject>> {
        let Some(value) = self.attribute(element, name)? else {
            return Ok(None);
        };
        if !value.is_element() {
            return Err(MacAxError::Unsupported("an AX element reference"));
        }
        self.configure(&value)?;
        Ok(Some(value))
    }

    fn element_count(&self, element: &CfObject, attribute: &str) -> Result<usize> {
        let name = CfObject::string(attribute)?;
        let mut count = 0;
        // SAFETY: The retained arguments have their expected types and count is writable.
        let code = unsafe { AXUIElementGetAttributeValueCount(element.0, name.0, &mut count) };
        optional_ax("count AX child elements", code)?;
        usize::try_from(count).map_err(|_| MacAxError::Unsupported("an AX array length"))
    }

    fn element_array(
        &self,
        element: &CfObject,
        attribute: &str,
        count: usize,
    ) -> Result<Vec<CfObject>> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let name = CfObject::string(attribute)?;
        let count = isize::try_from(count).unwrap_or(isize::MAX);
        let mut value = ptr::null();
        // SAFETY: The retained arguments have their expected types and value is writable.
        let code =
            unsafe { AXUIElementCopyAttributeValues(element.0, name.0, 0, count, &mut value) };
        optional_ax("read bounded AX child elements", code)?;
        let Some(value) = CfObject::owned(value) else {
            return Ok(Vec::new());
        };
        let values = value.members()?;
        for value in &values {
            if !value.is_element() {
                return Err(MacAxError::Unsupported("an AX element array"));
            }
            self.configure(value)?;
        }
        Ok(values)
    }

    fn settable(&self, element: &CfObject, attribute: &str) -> Result<bool> {
        let name = CfObject::string(attribute)?;
        let mut settable = 0;
        // SAFETY: The retained arguments have their expected types and settable is writable.
        let code = unsafe { AXUIElementIsAttributeSettable(element.0, name.0, &mut settable) };
        optional_ax("query whether an attribute is settable", code)?;
        Ok(settable != 0)
    }

    fn action_names(&self, element: &CfObject) -> Result<Vec<String>> {
        let mut actions = ptr::null();
        // SAFETY: The retained AXUIElement and a writable result are passed.
        let code = unsafe { AXUIElementCopyActionNames(element.0, &mut actions) };
        if code == AX_ACTION_UNSUPPORTED {
            return Ok(Vec::new());
        }
        optional_ax("read advertised action names", code)?;
        let Some(actions) = CfObject::owned(actions) else {
            return Ok(Vec::new());
        };
        actions
            .members()?
            .iter()
            .map(|action| action.as_string(MAX_METADATA_BYTES))
            .collect()
    }

    fn metadata(&self, element: &CfObject) -> Result<Metadata> {
        let names = [
            ROLE,
            SUBROLE,
            "AXTitle",
            "AXDescription",
            "AXPlaceholderValue",
            "AXEnabled",
            "AXFocused",
            "AXSelected",
            "AXExpanded",
            "AXHidden",
            "AXBusy",
            "AXPosition",
            "AXSize",
        ];
        let strings = names
            .iter()
            .map(|name| CfObject::string(name))
            .collect::<Result<Vec<_>>>()?;
        let values: Vec<_> = strings.iter().map(|string| string.0).collect();
        // SAFETY: Null callbacks borrow the retained strings, which are held until after
        // the temporary CFArray is released.
        let names_array = CfObject::owned(unsafe {
            CFArrayCreate(
                ptr::null(),
                values.as_ptr(),
                values.len() as isize,
                ptr::null(),
            )
        })
        .ok_or(MacAxError::Unsupported("an AX metadata request"))?;
        let mut result = ptr::null();
        // SAFETY: The element and attributes are valid CF objects of the expected types.
        let code = unsafe {
            AXUIElementCopyMultipleAttributeValues(element.0, names_array.0, 0, &mut result)
        };
        check_ax("read AX element metadata", code)?;
        let values = CfObject::owned(result)
            .ok_or(MacAxError::Unsupported("an AX metadata response"))?
            .members()?;
        let [
            role,
            subrole,
            title,
            description,
            placeholder,
            enabled,
            focused,
            selected,
            expanded,
            hidden,
            busy,
            position,
            size,
        ] = values.as_slice()
        else {
            return Err(MacAxError::Unsupported(
                "an AX metadata response of the requested size",
            ));
        };
        Ok(Metadata {
            role: role.as_string(MAX_METADATA_BYTES)?,
            subrole: subrole.optional_metadata_text()?,
            title: title.metadata_text(),
            description: description.metadata_text(),
            placeholder: placeholder.metadata_text(),
            enabled: enabled.as_bool(),
            focused: focused.as_bool(),
            selected: selected.as_bool(),
            expanded: expanded.as_bool(),
            hidden: hidden.as_bool(),
            busy: busy.as_bool(),
            geometry: position
                .ax_coordinate_pair(AX_VALUE_POINT)
                .zip(size.ax_coordinate_pair(AX_VALUE_SIZE))
                .and_then(|(position, size)| screen_geometry(position, size)),
        })
    }
}

struct Metadata {
    role: String,
    subrole: Option<String>,
    title: Option<String>,
    description: Option<String>,
    placeholder: Option<String>,
    enabled: Option<bool>,
    focused: Option<bool>,
    selected: Option<bool>,
    expanded: Option<bool>,
    hidden: Option<bool>,
    busy: Option<bool>,
    geometry: Option<Geometry>,
}

struct TreeReader<'a> {
    native: &'a mut NativeAx,
    process: Process,
    options: InspectOptions,
    deadline: Instant,
    remaining: usize,
    ids: RuntimeIdAllocator,
    seen: HashSet<u64>,
}

impl<'a> TreeReader<'a> {
    fn new(native: &'a mut NativeAx, process: Process, options: InspectOptions) -> Self {
        let deadline = Instant::now() + native.tree_timeout;
        Self {
            native,
            process,
            options,
            deadline,
            remaining: options.max_nodes,
            ids: RuntimeIdAllocator::default(),
            seen: HashSet::new(),
        }
    }

    fn read(
        &mut self,
        element: CfObject,
        index: Option<usize>,
        depth: usize,
    ) -> Result<SemanticNode> {
        self.native.validate_pid(&element, self.process)?;
        let locator = self.native.intern(self.process, &element);
        let mut node = self.describe(&element, locator, index)?;
        if node.text_input_kind == Some(TextInputKind::Password) {
            return Ok(node);
        }
        let count = match self.native.element_count(&element, CHILDREN) {
            Ok(count) => count,
            Err(error) => {
                node.truncations
                    .push(truncation(&error, "read children", &node.backend_locator));
                return Ok(node);
            }
        };
        if count == 0 {
            return Ok(node);
        }
        if depth >= self.options.max_depth {
            node.truncations.push(TreeTruncation::MaxDepth {
                limit: self.options.max_depth,
            });
            return Ok(node);
        }
        let requested = self.remaining.min(count);
        if requested < count {
            node.truncations.push(TreeTruncation::MaxNodes {
                limit: self.options.max_nodes,
            });
        }
        let children = match self.native.element_array(&element, CHILDREN, requested) {
            Ok(children) => children,
            Err(error) => {
                node.truncations
                    .push(truncation(&error, "read children", &node.backend_locator));
                return Ok(node);
            }
        };
        if children.len() != requested {
            node.truncations.push(TreeTruncation::ReadFailure {
                operation: "read children",
                node_id: node.backend_locator.encode(),
            });
        }
        for (index, child) in children.into_iter().enumerate() {
            if Instant::now() >= self.deadline {
                node.truncations.push(TreeTruncation::OperationTimeout {
                    operation: "read children",
                    node_id: node.backend_locator.encode(),
                });
                break;
            }
            if self.remaining == 0 {
                let limit = TreeTruncation::MaxNodes {
                    limit: self.options.max_nodes,
                };
                if !node.truncations.contains(&limit) {
                    node.truncations.push(limit);
                }
                break;
            }
            match self.read(child, Some(index), depth + 1) {
                Ok(child) => node.children.push(child),
                Err(error) => {
                    let truncation = truncation(&error, "read children", &node.backend_locator);
                    if !node.truncations.contains(&truncation) {
                        node.truncations.push(truncation);
                    }
                }
            }
        }
        Ok(node)
    }

    fn describe(
        &mut self,
        element: &CfObject,
        locator: MacAxLocator,
        index_in_parent: Option<usize>,
    ) -> Result<SemanticNode> {
        if !self.seen.insert(locator.element) {
            return Err(MacAxError::Unsupported("a unique AX element in the tree"));
        }
        self.remaining = self.remaining.saturating_sub(1);
        let metadata = self.native.metadata(element)?;
        let role = semantic_role(&metadata.role, metadata.subrole.as_deref());
        let secure = is_secure_role(&metadata.role, metadata.subrole.as_deref());
        let text_input_kind = (role == SemanticRole::TextInput).then_some(if secure {
            TextInputKind::Password
        } else {
            TextInputKind::Plain
        });
        let mut states = metadata.states();
        let mut capabilities = Vec::new();
        let mut interfaces = Vec::new();
        let mut truncations = Vec::new();
        let backend_locator = BackendLocator::macos_ax(locator);
        let value = if text_input_kind == Some(TextInputKind::Plain) {
            match self.native.text_value(element) {
                Ok(value) => {
                    interfaces.push("Text".into());
                    interfaces.push(VALUE.into());
                    match self.native.settable(element, VALUE) {
                        Ok(true)
                            if metadata.enabled != Some(false) && metadata.hidden != Some(true) =>
                        {
                            interfaces.push("EditableText".into());
                            states.push(SemanticState::Editable);
                            capabilities.push(SemanticCapability::EditText);
                            if metadata.role == "AXTextArea" {
                                capabilities.push(SemanticCapability::EditComplexText);
                            }
                        }
                        Ok(_) => states.push(SemanticState::ReadOnly),
                        Err(error) => {
                            truncations.push(truncation(&error, "query AXValue", &backend_locator));
                        }
                    }
                    Some(value)
                }
                Err(error) => {
                    truncations.push(truncation(&error, "read value", &backend_locator));
                    None
                }
            }
        } else if matches!(
            role,
            SemanticRole::Text | SemanticRole::CheckBox | SemanticRole::RadioButton
        ) {
            match self.native.attribute(element, VALUE) {
                Ok(Some(value)) => {
                    if matches!(role, SemanticRole::CheckBox | SemanticRole::RadioButton) {
                        match value.as_number() {
                            Some(0) => {}
                            Some(1) => states.push(SemanticState::Checked),
                            Some(2) => states.push(SemanticState::Indeterminate),
                            _ => truncations.push(TreeTruncation::ReadFailure {
                                operation: "read states",
                                node_id: backend_locator.encode(),
                            }),
                        }
                    }
                    value.metadata_text()
                }
                Ok(None) => {
                    if matches!(role, SemanticRole::CheckBox | SemanticRole::RadioButton) {
                        truncations.push(TreeTruncation::ReadFailure {
                            operation: "read states",
                            node_id: backend_locator.encode(),
                        });
                    }
                    None
                }
                Err(error) => {
                    let operation =
                        if matches!(role, SemanticRole::CheckBox | SemanticRole::RadioButton) {
                            "read states"
                        } else {
                            "read value"
                        };
                    truncations.push(truncation(&error, operation, &backend_locator));
                    None
                }
            }
        } else {
            None
        };
        let actions = if secure || metadata.enabled == Some(false) || metadata.hidden == Some(true)
        {
            Vec::new()
        } else {
            match self.native.action_names(element) {
                Ok(actions) => actions
                    .into_iter()
                    .enumerate()
                    .map(|(index, name)| SemanticAction {
                        index: index as i32,
                        name: semantic_action_name(&name, &metadata.role).to_owned(),
                        description: None,
                        keybinding: None,
                    })
                    .collect::<Vec<_>>(),
                Err(error) => {
                    truncations.push(truncation(&error, "read actions", &backend_locator));
                    Vec::new()
                }
            }
        };
        if actions.iter().any(|action| action.name == "press") {
            capabilities.push(SemanticCapability::Activate);
        }
        let title = metadata.title.filter(|title| !title.is_empty());
        let name = title
            .or_else(|| metadata.description.clone())
            .or(metadata.placeholder);
        let geometry = if secure || metadata.hidden == Some(true) {
            None
        } else {
            metadata.geometry
        };
        Ok(SemanticNode {
            runtime_id: self.ids.allocate(),
            debug: DebugInfo {
                atspi_role: metadata.role,
                object_path: backend_locator.encode(),
                interfaces,
                geometry,
                ..DebugInfo::default()
            },
            backend_locator,
            index_in_parent,
            role,
            name,
            description: metadata.description,
            value,
            text_input_kind,
            states,
            actions,
            capabilities,
            children: Vec::new(),
            truncations,
        })
    }
}

impl Metadata {
    fn states(&self) -> Vec<SemanticState> {
        let mut states = Vec::new();
        if let Some(enabled) = self.enabled {
            states.push(if enabled {
                SemanticState::Enabled
            } else {
                SemanticState::Other("disabled".into())
            });
        }
        if self.focused == Some(true) {
            states.push(SemanticState::Focused);
        }
        if self.focused.is_some() {
            states.push(SemanticState::Other("focusable".into()));
        }
        if self.selected == Some(true) {
            states.push(SemanticState::Selected);
        }
        if let Some(expanded) = self.expanded {
            states.push(if expanded {
                SemanticState::Expanded
            } else {
                SemanticState::Collapsed
            });
        }
        if let Some(hidden) = self.hidden {
            states.push(SemanticState::Other(
                if hidden { "hidden" } else { "showing" }.into(),
            ));
        }
        if self.busy == Some(true) {
            states.push(SemanticState::Busy);
        }
        if self.role == "AXTextArea" {
            states.push(SemanticState::Other("multi-line".into()));
        }
        states
    }
}

fn truncation(
    error: &MacAxError,
    operation: &'static str,
    locator: &BackendLocator,
) -> TreeTruncation {
    let node_id = locator.encode();
    if matches!(
        error,
        MacAxError::Native {
            code: AX_CANNOT_COMPLETE,
            ..
        }
    ) {
        TreeTruncation::OperationTimeout { operation, node_id }
    } else {
        TreeTruncation::ReadFailure { operation, node_id }
    }
}

fn is_secure_role(role: &str, subrole: Option<&str>) -> bool {
    role == "AXSecureTextField" || subrole == Some("AXSecureTextField")
}

fn is_text_role(role: &str) -> bool {
    matches!(
        role,
        "AXTextField" | "AXTextArea" | "AXSearchField" | "AXSecureTextField"
    )
}

fn semantic_role(role: &str, subrole: Option<&str>) -> SemanticRole {
    use SemanticRole::*;
    if is_text_role(role) || is_secure_role(role, subrole) {
        return TextInput;
    }
    match role {
        APPLICATION_ROLE => Application,
        WINDOW_ROLE if matches!(subrole, Some("AXDialog" | "AXSystemDialog")) => Dialog,
        WINDOW_ROLE => Window,
        SHEET_ROLE | "AXDialog" => Dialog,
        "AXGroup" | "AXScrollArea" | "AXSplitGroup" | "AXLayoutArea" => Container,
        "AXButton" => Button,
        "AXToggle" => ToggleButton,
        "AXCheckBox" => CheckBox,
        "AXRadioButton" => RadioButton,
        "AXStaticText" => Text,
        "AXWebArea" | "AXDocument" => Document,
        "AXToolbar" => Toolbar,
        "AXHeading" => Heading,
        "AXLink" => Link,
        "AXImage" => Image,
        "AXComboBox" => ComboBox,
        "AXMenuBar" => MenuBar,
        "AXMenu" => Menu,
        "AXMenuBarItem" | "AXMenuItem" => MenuItem,
        "AXList" => List,
        "AXListItem" => ListItem,
        "AXTab" => Tab,
        "AXTabGroup" => TabList,
        "AXOutline" => Tree,
        "AXTable" | "AXGrid" => Table,
        "AXRow" => Row,
        "AXCell" => Cell,
        "AXSlider" | "AXScrollBar" => Slider,
        "AXProgressIndicator" => ProgressBar,
        other => Unknown(other.to_owned()),
    }
}

fn semantic_action_name<'a>(name: &'a str, role: &str) -> &'a str {
    match name {
        // AXPress on text and combo controls might focus the editor or open the
        // popup. Preserve the explicit action without implying semantic submit.
        "AXPress" if !is_text_role(role) && role != "AXComboBox" => "press",
        "AXShowMenu" => "show-menu",
        other => other,
    }
}

// Values are from the public AXError and AXValue SDK headers.
const AX_SUCCESS: i32 = 0;
const AX_INVALID_ELEMENT: i32 = -25202;
const AX_CANNOT_COMPLETE: i32 = -25204;
const AX_ATTRIBUTE_UNSUPPORTED: i32 = -25205;
const AX_ACTION_UNSUPPORTED: i32 = -25206;
const AX_NOT_IMPLEMENTED: i32 = -25208;
const AX_API_DISABLED: i32 = -25211;
const AX_NO_VALUE: i32 = -25212;
const AX_VALUE_POINT: u32 = 1;
const AX_VALUE_SIZE: u32 = 2;
const AX_VALUE_ERROR: u32 = 5;
const CF_STRING_UTF8: u32 = 0x0800_0100;
const CF_NUMBER_I64: i32 = 4;
const PROC_PIDTBSDINFO: i32 = 3;
const PROC_FLAG_INEXIT: u32 = 4;

fn screen_geometry([x, y]: [f64; 2], [width, height]: [f64; 2]) -> Option<Geometry> {
    if !(width > 0.0 && height > 0.0) {
        return None;
    }
    let edges = [
        x.floor(),
        y.floor(),
        (x + width).ceil(),
        (y + height).ceil(),
    ];
    // Keep negative positions for secondary displays. Reject sentinel and
    // implausible edges before integer layout arithmetic.
    if !edges.iter().all(|edge| edge.abs() < 1_000_000.0) {
        return None;
    }
    let [x, y, right, bottom] = edges.map(|edge| edge as i32);
    let width = right.checked_sub(x)?;
    let height = bottom.checked_sub(y)?;
    (width > 0 && height > 0).then_some(Geometry {
        x,
        y,
        width,
        height,
    })
}

fn check_ax(operation: &'static str, code: i32) -> Result<()> {
    match code {
        AX_SUCCESS => Ok(()),
        AX_INVALID_ELEMENT => Err(MacAxError::Stale),
        AX_API_DISABLED => Err(MacAxError::AccessibilityPermissionDenied),
        code => Err(MacAxError::Native { operation, code }),
    }
}

fn optional_ax(operation: &'static str, code: i32) -> Result<()> {
    match code {
        AX_ATTRIBUTE_UNSUPPORTED | AX_NO_VALUE | AX_NOT_IMPLEMENTED => Ok(()),
        _ => check_ax(operation, code),
    }
}

fn trusted() -> bool {
    // SAFETY: The non-prompting API takes no arguments and has no retained result.
    unsafe { AXIsProcessTrusted() != 0 }
}

fn process_start(pid: i32) -> Option<u64> {
    if pid <= 0 {
        return None;
    }
    let mut info = std::mem::MaybeUninit::<ProcBsdInfo>::uninit();
    let size = size_of::<ProcBsdInfo>() as i32;
    // SAFETY: The kernel receives a suitably aligned writable buffer of the known SDK size.
    if unsafe { proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size) } != size {
        return None;
    }
    // SAFETY: The kernel reported writing the complete struct.
    let info = unsafe { info.assume_init() };
    if info.pid != pid as u32 || info.flags & PROC_FLAG_INEXIT != 0 {
        return None;
    }
    info.start_seconds
        .checked_mul(1_000_000)?
        .checked_add(info.start_microseconds)
        .filter(|stamp| *stamp != 0)
}

fn discover_applications() -> Result<Vec<(Process, String)>> {
    // NSWorkspace's inventory and NSRunningApplication properties are public and
    // thread safe. Only regular and accessory apps can own interactive windows.
    // SAFETY: Selectors and signatures match NSWorkspace, NSArray and NSRunningApplication.
    unsafe {
        let workspace =
            objc_send_object(objc_getClass(c"NSWorkspace".as_ptr()), c"sharedWorkspace");
        let apps = objc_send_object(workspace, c"runningApplications");
        if apps.is_null() {
            return Err(MacAxError::Unsupported("a running application inventory"));
        }
        let count = objc_send_word(apps, c"count");
        let mut results = Vec::with_capacity(count);
        for index in 0..count {
            let app = objc_send_index(apps, c"objectAtIndex:", index);
            if objc_send_word(app, c"activationPolicy") > 1 {
                continue;
            }
            let pid = objc_send_int(app, c"processIdentifier");
            if pid <= 0 || pid as u32 == std::process::id() {
                continue;
            }
            let Some(start) = process_start(pid) else {
                continue;
            };
            let name = objc_send_object(app, c"localizedName");
            let name = CfObject::retained(name.cast_const())
                .and_then(|name| name.metadata_text())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| format!("Application {pid}"));
            results.push((Process { pid, start }, name));
        }
        Ok(results)
    }
}

type CfRef = *const c_void;
type ObjcRef = *mut c_void;

struct CfObject(CfRef);

impl CfObject {
    fn owned(raw: CfRef) -> Option<Self> {
        (!raw.is_null()).then(|| Self(raw))
    }

    fn retained(raw: CfRef) -> Option<Self> {
        if raw.is_null() {
            return None;
        }
        // SAFETY: Call sites supply a live borrowed CF object, and this retains it.
        Some(Self(unsafe { CFRetain(raw) }))
    }

    fn string(text: &str) -> Result<Self> {
        // SAFETY: text points to text.len() readable UTF-8 bytes during this call.
        let value = unsafe {
            CFStringCreateWithBytes(
                ptr::null(),
                text.as_ptr(),
                text.len() as isize,
                CF_STRING_UTF8,
                0,
            )
        };
        Self::owned(value).ok_or(MacAxError::Unsupported("a CFString allocation"))
    }

    fn as_string(&self, limit: usize) -> Result<String> {
        // SAFETY: CFGetTypeID accepts any CF object retained by Self.
        if self.type_id() != unsafe { CFStringGetTypeID() } {
            return Err(MacAxError::Unsupported("a string AX attribute"));
        }
        // SAFETY: The object's CFString type was checked above.
        let length = unsafe { CFStringGetLength(self.0) };
        if length < 0 || length as usize > limit {
            return Err(MacAxError::TextTooLarge);
        }
        let mut bytes = vec![0; limit.min((length as usize).saturating_mul(3))];
        let range = CfRange {
            location: 0,
            length,
        };
        let mut written = 0;
        // SAFETY: The range spans the checked CFString, and bytes exposes the supplied,
        // writable capacity. A zero loss byte prevents replacement of invalid Unicode.
        let converted = unsafe {
            CFStringGetBytes(
                self.0,
                range,
                CF_STRING_UTF8,
                0,
                0,
                bytes.as_mut_ptr(),
                bytes.len() as isize,
                &mut written,
            )
        };
        if converted != length || written < 0 || written as usize > bytes.len() {
            return Err(MacAxError::Unsupported(
                "a complete AX string within the byte limit",
            ));
        }
        bytes.truncate(written as usize);
        String::from_utf8(bytes).map_err(|_| MacAxError::Unsupported("valid Unicode AX text"))
    }

    fn metadata_text(&self) -> Option<String> {
        self.as_string(MAX_METADATA_BYTES).ok()
    }

    fn ax_coordinate_pair(&self, value_type: u32) -> Option<[f64; 2]> {
        // SAFETY: CF type is checked before reading the AXValue's layout tag.
        if self.type_id() != unsafe { AXValueGetTypeID() }
            || unsafe { AXValueGetType(self.0) } != value_type
        {
            return None;
        }
        let mut pair = [0.0_f64; 2];
        // SAFETY: The only callers request CGPoint or CGSize. On supported
        // macOS targets each is two consecutive, aligned 64-bit CGFloat values.
        let copied = unsafe { AXValueGetValue(self.0, value_type, pair.as_mut_ptr().cast()) };
        (copied != 0).then_some(pair)
    }

    fn optional_metadata_text(&self) -> Result<Option<String>> {
        if self.is_null() {
            return Ok(None);
        }
        // SAFETY: The object is live; an AXValue's type is checked before reading it.
        if self.type_id() == unsafe { AXValueGetTypeID() }
            && unsafe { AXValueGetType(self.0) } == AX_VALUE_ERROR
        {
            let mut code = AX_SUCCESS;
            // SAFETY: The AXValue type is AXError, and code has its documented C layout.
            let read =
                unsafe { AXValueGetValue(self.0, AX_VALUE_ERROR, (&mut code as *mut i32).cast()) };
            if read == 0 {
                return Err(MacAxError::Unsupported("the AX metadata attribute error"));
            }
            optional_ax("read AX metadata attribute", code)?;
            return Ok(None);
        }
        self.as_string(MAX_METADATA_BYTES).map(Some)
    }

    fn as_bool(&self) -> Option<bool> {
        // SAFETY: The value's type is checked before passing it to CFBooleanGetValue.
        if self.type_id() == unsafe { CFBooleanGetTypeID() } {
            return Some(unsafe { CFBooleanGetValue(self.0) } != 0);
        }
        None
    }

    fn as_number(&self) -> Option<i64> {
        if let Some(value) = self.as_bool() {
            return Some(i64::from(value));
        }
        // SAFETY: The value's type is checked before passing it to CFNumberGetValue.
        if self.type_id() != unsafe { CFNumberGetTypeID() } {
            return None;
        }
        let mut number = 0i64;
        // SAFETY: CF_NUMBER_I64 specifies the layout of number.
        let represented =
            unsafe { CFNumberGetValue(self.0, CF_NUMBER_I64, (&mut number as *mut i64).cast()) };
        (represented != 0).then_some(number)
    }

    fn is_element(&self) -> bool {
        // SAFETY: AXUIElementGetTypeID takes no arguments.
        self.type_id() == unsafe { AXUIElementGetTypeID() }
    }

    fn is_null(&self) -> bool {
        // SAFETY: CFNullGetTypeID takes no arguments.
        self.type_id() == unsafe { CFNullGetTypeID() }
    }

    fn type_id(&self) -> usize {
        // SAFETY: Self owns a live CF object.
        unsafe { CFGetTypeID(self.0) }
    }

    fn members(&self) -> Result<Vec<Self>> {
        // SAFETY: CFArray operations are guarded by a type check and index bounds.
        if self.type_id() != unsafe { CFArrayGetTypeID() } {
            return Err(MacAxError::Unsupported("an AX array attribute"));
        }
        let count = unsafe { CFArrayGetCount(self.0) };
        (0..count)
            .map(|index| {
                let element = unsafe { CFArrayGetValueAtIndex(self.0, index) };
                Self::retained(element).ok_or(MacAxError::Unsupported("a valid AX array member"))
            })
            .collect()
    }

    fn equal(&self, other: &Self) -> bool {
        // SAFETY: Both arguments are retained CF objects.
        unsafe { CFEqual(self.0, other.0) != 0 }
    }

    fn hash(&self) -> usize {
        // SAFETY: Self owns a live CF object.
        unsafe { CFHash(self.0) }
    }
}

impl Clone for CfObject {
    fn clone(&self) -> Self {
        // SAFETY: Self owns a retained CF object and the clone takes its own reference.
        Self(unsafe { CFRetain(self.0) })
    }
}

impl Drop for CfObject {
    fn drop(&mut self) {
        // SAFETY: Self releases its single owned reference.
        unsafe { CFRelease(self.0) }
    }
}

struct AutoreleasePool(ObjcRef);

impl AutoreleasePool {
    fn new() -> Self {
        // SAFETY: NSAutoreleasePool's public new method creates a pool on this thread.
        Self(unsafe { objc_send_object(objc_getClass(c"NSAutoreleasePool".as_ptr()), c"new") })
    }
}

impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        // SAFETY: This pool is dropped on its creating thread in stack order.
        unsafe { objc_send_void(self.0, c"drain") };
    }
}

// objc_msgSend must be called with a typed function pointer. In particular, its
// variadic calling convention does not pass indexed arguments correctly on arm64.
unsafe fn objc_send_object(object: ObjcRef, selector: &std::ffi::CStr) -> ObjcRef {
    // SAFETY: Call sites supply a selector returning an Objective-C object without arguments.
    unsafe {
        let send: unsafe extern "C" fn(ObjcRef, ObjcRef) -> ObjcRef =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        send(object, sel_registerName(selector.as_ptr()))
    }
}

unsafe fn objc_send_word(object: ObjcRef, selector: &std::ffi::CStr) -> usize {
    // SAFETY: Call sites supply a selector accepting no arguments and returning a machine word.
    unsafe {
        let send: unsafe extern "C" fn(ObjcRef, ObjcRef) -> usize =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        send(object, sel_registerName(selector.as_ptr()))
    }
}

unsafe fn objc_send_int(object: ObjcRef, selector: &std::ffi::CStr) -> i32 {
    // SAFETY: Call sites supply a selector accepting no arguments and returning a 32-bit int.
    unsafe {
        let send: unsafe extern "C" fn(ObjcRef, ObjcRef) -> i32 =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        send(object, sel_registerName(selector.as_ptr()))
    }
}

unsafe fn objc_send_index(object: ObjcRef, selector: &std::ffi::CStr, index: usize) -> ObjcRef {
    // SAFETY: Call sites pass an index in range and a selector with the documented signature.
    unsafe {
        let send: unsafe extern "C" fn(ObjcRef, ObjcRef, usize) -> ObjcRef =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        send(object, sel_registerName(selector.as_ptr()), index)
    }
}

unsafe fn objc_send_void(object: ObjcRef, selector: &std::ffi::CStr) {
    // SAFETY: Call sites supply a selector accepting no arguments or result.
    unsafe {
        let send: unsafe extern "C" fn(ObjcRef, ObjcRef) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        send(object, sel_registerName(selector.as_ptr()));
    }
}

#[repr(C)]
struct CfRange {
    location: isize,
    length: isize,
}

// Public struct proc_bsdinfo from <sys/proc_info.h>. MAXCOMLEN is 16 in the SDK.
#[repr(C)]
struct ProcBsdInfo {
    flags: u32,
    status: u32,
    exit_status: u32,
    pid: u32,
    parent_pid: u32,
    uids_gids_and_reserved: [u32; 7],
    command: [c_char; 16],
    name: [c_char; 32],
    file_count: u32,
    process_group: u32,
    job_control_count: u32,
    controlling_device: u32,
    controlling_group: u32,
    nice: i32,
    start_seconds: u64,
    start_microseconds: u64,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXUIElementGetTypeID() -> usize;
    fn AXUIElementCreateApplication(pid: i32) -> CfRef;
    fn AXUIElementGetPid(element: CfRef, pid: *mut i32) -> i32;
    fn AXUIElementSetMessagingTimeout(element: CfRef, seconds: f32) -> i32;
    fn AXUIElementCopyAttributeValue(element: CfRef, attribute: CfRef, value: *mut CfRef) -> i32;
    fn AXUIElementCopyMultipleAttributeValues(
        element: CfRef,
        attributes: CfRef,
        options: u32,
        values: *mut CfRef,
    ) -> i32;
    fn AXUIElementGetAttributeValueCount(
        element: CfRef,
        attribute: CfRef,
        count: *mut isize,
    ) -> i32;
    fn AXUIElementCopyAttributeValues(
        element: CfRef,
        attribute: CfRef,
        index: isize,
        count: isize,
        values: *mut CfRef,
    ) -> i32;
    fn AXUIElementIsAttributeSettable(element: CfRef, attribute: CfRef, settable: *mut u8) -> i32;
    fn AXUIElementSetAttributeValue(element: CfRef, attribute: CfRef, value: CfRef) -> i32;
    fn AXUIElementCopyActionNames(element: CfRef, actions: *mut CfRef) -> i32;
    fn AXUIElementPerformAction(element: CfRef, action: CfRef) -> i32;
    fn AXValueGetTypeID() -> usize;
    fn AXValueGetType(value: CfRef) -> u32;
    fn AXValueGetValue(value: CfRef, value_type: u32, result: *mut c_void) -> u8;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFGetTypeID(value: CfRef) -> usize;
    fn CFEqual(first: CfRef, second: CfRef) -> u8;
    fn CFHash(value: CfRef) -> usize;
    fn CFRetain(value: CfRef) -> CfRef;
    fn CFRelease(value: CfRef);
    fn CFNullGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(value: CfRef) -> u8;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(value: CfRef, number_type: i32, result: *mut c_void) -> u8;
    fn CFStringGetTypeID() -> usize;
    fn CFStringCreateWithBytes(
        allocator: CfRef,
        bytes: *const u8,
        len: isize,
        encoding: u32,
        external: u8,
    ) -> CfRef;
    fn CFStringGetLength(value: CfRef) -> isize;
    fn CFStringGetBytes(
        value: CfRef,
        range: CfRange,
        encoding: u32,
        loss_byte: u8,
        external: u8,
        buffer: *mut u8,
        capacity: isize,
        written: *mut isize,
    ) -> isize;
    fn CFArrayGetTypeID() -> usize;
    fn CFArrayGetCount(value: CfRef) -> isize;
    fn CFArrayGetValueAtIndex(value: CfRef, index: isize) -> CfRef;
    fn CFArrayCreate(
        allocator: CfRef,
        values: *const CfRef,
        count: isize,
        callbacks: CfRef,
    ) -> CfRef;
}

#[link(name = "AppKit", kind = "framework")]
#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> ObjcRef;
    fn sel_registerName(name: *const c_char) -> ObjcRef;
    fn objc_msgSend();
}

unsafe extern "C" {
    fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut c_void, size: i32) -> i32;
}

#[cfg(test)]
mod tests {
    use super::{
        CfObject, Geometry, MacAxError, process_start, screen_geometry, semantic_action_name,
    };

    #[test]
    fn ax_geometry_encloses_fractional_bounds_on_secondary_displays() {
        assert_eq!(
            screen_geometry([-20.25, -3.25], [40.0, 9.0]),
            Some(Geometry {
                x: -21,
                y: -4,
                width: 41,
                height: 10
            })
        );
    }

    #[test]
    fn ax_geometry_rejects_nonfinite_and_empty_bounds() {
        assert_eq!(screen_geometry([f64::NAN, 0.0], [10.0, 10.0]), None);
        assert_eq!(screen_geometry([0.0, 0.0], [f64::INFINITY, 10.0]), None);
        assert_eq!(screen_geometry([0.0, 0.0], [0.0, 10.0]), None);
        assert_eq!(screen_geometry([1_000_000.0, 0.0], [10.0, 10.0]), None);
    }

    #[test]
    fn cf_text_round_trips_exact_unicode_and_empty_values() {
        for content in ["", " 青\u{0301} 👋\0\r\n "] {
            let value = CfObject::string(content).expect("valid CFString");
            assert_eq!(value.as_string(content.len()).unwrap(), content);
        }
        let oversize = CfObject::string("中文").expect("valid CFString");
        assert!(matches!(
            oversize.as_string(1),
            Err(MacAxError::TextTooLarge)
        ));
    }

    #[test]
    fn current_process_has_a_stable_incarnation() {
        let pid = i32::try_from(std::process::id()).unwrap();
        let start = process_start(pid).expect("live process start");
        assert_eq!(process_start(pid), Some(start));
        assert_eq!(process_start(-1), None);
    }

    #[test]
    fn native_text_press_does_not_publish_the_shared_submit_alias() {
        assert_eq!(semantic_action_name("AXPress", "AXTextArea"), "AXPress");
        assert_eq!(semantic_action_name("AXPress", "AXTextField"), "AXPress");
        assert_eq!(semantic_action_name("AXPress", "AXComboBox"), "AXPress");
        assert_eq!(semantic_action_name("AXPress", "AXButton"), "press");
    }
}
