//! Native Windows UI Automation transport. The COM apartment, providers, and
//! automation elements stay on one worker thread.

use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use thiserror::Error;
use windows::{
    Win32::{
        Foundation::{CloseHandle, E_NOTIMPL, E_POINTER, FILETIME, HANDLE, HWND, LPARAM, RECT},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize, SAFEARRAY,
            },
            Ole::{
                SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElemsize,
                SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData,
            },
            Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
            Variant::VARIANT,
        },
        UI::{
            Accessibility::*,
            WindowsAndMessaging::{
                EnumWindows, GW_OWNER, GetShellWindow, GetWindow, GetWindowThreadProcessId,
                IsIconic, IsWindow, IsWindowVisible,
            },
        },
    },
    core::{BOOL, BSTR, Interface},
};

use super::{ApplicationRef, InspectOptions, external_text_limit};
use crate::semantic::{
    BackendLocator, DebugInfo, Geometry, RuntimeIdAllocator, SemanticAction, SemanticCapability,
    SemanticNode, SemanticRole, SemanticState, TextInputKind, TreeTruncation, WindowsUiaLocator,
};

const MAX_RUNTIME_ID_LENGTH: usize = 128;
const MAX_SCOPE_DEPTH: usize = 128;
const MAX_MODAL_WINDOWS: i32 = 128;
const MAX_METADATA_UNITS: usize = 16 * 1024;
const MAX_GEOMETRY_CANDIDATES: usize = 320;
const GEOMETRY_BUDGET: Duration = Duration::from_millis(500);
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Error)]
pub enum WindowsUiaError {
    #[error("Windows UI Automation worker is unavailable")]
    WorkerUnavailable,
    #[error("Windows UI Automation could not {operation}: HRESULT {code:#010x}")]
    Native { operation: &'static str, code: i32 },
    #[error("the selected Windows UI Automation window or element is stale")]
    Stale,
    #[error("the Windows UI Automation target is outside the current window or modal scope")]
    OutsideScope,
    #[error("Windows UI Automation could not establish the current window or modal scope")]
    ScopeUnavailable,
    #[error("Windows UI Automation did not expose {0} in the required form")]
    Unsupported(&'static str),
    #[error("the Windows UI Automation text changed since it was read")]
    TextConflict,
    #[error("Windows UI Automation text exceeds the configured byte limit")]
    TextTooLarge,
    #[error("Windows UI Automation no longer advertises the exact action '{0}'")]
    ActionUnavailable(String),
}

type Result<T> = std::result::Result<T, WindowsUiaError>;
type Job = Box<dyn FnOnce(&mut NativeUia) + Send>;

#[derive(Clone)]
pub struct WindowsUiaBackend {
    worker: mpsc::Sender<Job>,
}

impl std::fmt::Debug for WindowsUiaBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowsUiaBackend").finish_non_exhaustive()
    }
}

impl WindowsUiaBackend {
    pub fn connect(timeout: Duration) -> Result<Self> {
        let (worker, jobs) = mpsc::channel::<Job>();
        let (ready, connection) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("gui2tui-windows-uia".into())
            .spawn(move || {
                let apartment = match ComApartment::initialize() {
                    Ok(apartment) => apartment,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                let mut native = match NativeUia::new(timeout) {
                    Ok(native) => native,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                if ready.send(Ok(())).is_ok() {
                    for job in jobs {
                        job(&mut native);
                    }
                }
                drop(native);
                drop(apartment);
            })
            .map_err(|_| WindowsUiaError::WorkerUnavailable)?;
        connection
            .recv()
            .map_err(|_| WindowsUiaError::WorkerUnavailable)??;
        Ok(Self { worker })
    }

    fn call<T: Send + 'static>(
        &self,
        action: impl FnOnce(&mut NativeUia) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (send, receive) = mpsc::sync_channel(1);
        self.worker
            .send(Box::new(move |native| {
                let _ = send.send(action(native));
            }))
            .map_err(|_| WindowsUiaError::WorkerUnavailable)?;
        receive
            .recv()
            .map_err(|_| WindowsUiaError::WorkerUnavailable)?
    }

    pub fn applications(&self) -> Result<Vec<ApplicationRef>> {
        self.call(NativeUia::applications)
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
            let window = locator.into();
            let options = InspectOptions {
                verbose,
                max_depth: 0,
                max_nodes: 1,
            };
            let current = native.current_target(locator)?;
            let mut reader = TreeReader::new(native, window, options);
            let mut node = reader.describe(&current.target, locator, None)?;
            if let Some(modal) = current.active_modal {
                publish_active(&mut node, modal);
            }
            reader.read_geometry(&mut node);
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
            if native.is_window_root(locator) {
                return native.inspect(locator, options);
            }
            let current = native.current_target(locator)?;
            let mut reader = TreeReader::new(native, locator.into(), options);
            let mut node = reader.read(current.target, None, 0)?;
            if let Some(modal) = current.active_modal {
                publish_active(&mut node, modal);
            }
            reader.read_geometry(&mut node);
            Ok(node)
        })
    }

    pub fn is_owner_alive(&self, locator: &BackendLocator) -> Result<bool> {
        let locator = native_locator(locator)?;
        self.call(move |native| Ok(native.live_window(locator).is_ok()))
    }

    pub fn read_text(&self, locator: &BackendLocator) -> Result<String> {
        let locator = native_locator(locator)?;
        self.call(move |native| {
            let target = native.current_target(locator)?.target.object;
            let pattern = text_value_pattern(&target)?;
            text_value(&pattern)
        })
    }

    /// Reports provider acceptance. The shared runtime confirms the requested
    /// text separately through fresh, scoped readback.
    pub fn deliver_set_text(
        &self,
        locator: &BackendLocator,
        expected: Option<&str>,
        desired: &str,
    ) -> Result<()> {
        if desired.len() > external_text_limit() {
            return Err(WindowsUiaError::TextTooLarge);
        }
        let locator = native_locator(locator)?;
        let expected = expected.map(str::to_owned);
        let desired = desired.to_owned();
        self.call(move |native| {
            let target = native.current_target(locator)?.target.object;
            native.require_live_target(locator, &target)?;
            let pattern = text_value_pattern(&target)?;
            // SAFETY: The live UIA element and pattern are confined to this COM apartment.
            if !native_call("read enabled state", unsafe { target.CurrentIsEnabled() })?.as_bool()
                || native_call("read Value pattern writability", unsafe {
                    pattern.CurrentIsReadOnly()
                })?
                .as_bool()
            {
                return Err(WindowsUiaError::Unsupported(
                    "an enabled, writable Value pattern",
                ));
            }
            let current = text_value(&pattern)?;
            if expected
                .as_ref()
                .is_some_and(|expected| *expected != current)
            {
                return Err(WindowsUiaError::TextConflict);
            }
            let value = BSTR::from(desired.as_str());
            // SAFETY: value owns the replacement BSTR and pattern is the verified current control.
            native_call("set the Value pattern string", unsafe {
                pattern.SetValue(&value)
            })
        })
    }

    pub fn invoke_action(&self, locator: &BackendLocator, name: &str) -> Result<SemanticAction> {
        let locator = native_locator(locator)?;
        let name = name.to_owned();
        self.call(move |native| {
            let target = native.current_target(locator)?.target.object;
            native.require_live_target(locator, &target)?;
            let actions = public_actions(&target)?;
            let Some((index, action)) = actions
                .iter()
                .enumerate()
                .find(|(_, action)| action.name() == name)
            else {
                return Err(WindowsUiaError::ActionUnavailable(name));
            };
            action.execute()?;
            Ok(SemanticAction {
                index: index as i32,
                name,
                description: None,
                keybinding: None,
            })
        })
    }
}

fn native_locator(locator: &BackendLocator) -> Result<WindowsUiaLocator> {
    locator.as_windows_uia().ok_or(WindowsUiaError::Stale)
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Process {
    pid: u32,
    start: u64,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Window {
    process: Process,
    handle: u64,
}

impl From<WindowsUiaLocator> for Window {
    fn from(locator: WindowsUiaLocator) -> Self {
        Self {
            process: Process {
                pid: locator.process_id,
                start: locator.process_start,
            },
            handle: locator.window,
        }
    }
}

impl Window {
    fn hwnd(self) -> HWND {
        HWND(self.handle as usize as *mut c_void)
    }
}

struct WindowEntry {
    root: Element,
    token: u64,
}

#[derive(Clone)]
struct Element {
    object: IUIAutomationElement,
    process: Process,
    runtime_id: Vec<i32>,
}

struct ElementEntry {
    element: Element,
    window: Window,
}

struct Scope {
    root: Element,
    modal: bool,
}

struct CurrentTarget {
    target: Element,
    active_modal: Option<bool>,
}

struct NativeUia {
    client: IUIAutomation,
    walker: IUIAutomationTreeWalker,
    tree_timeout: Duration,
    session: u64,
    next_element: u64,
    windows: HashMap<Window, WindowEntry>,
    elements: HashMap<u64, ElementEntry>,
    by_runtime_id: HashMap<(Window, Vec<i32>), u64>,
}

impl NativeUia {
    fn new(timeout: Duration) -> Result<Self> {
        // SAFETY: The caller initialized this worker's COM MTA and retains its guard.
        let client: IUIAutomation = native_call("create the UI Automation client", unsafe {
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
        })?;
        let controls: IUIAutomation2 =
            native_call("configure UI Automation deadlines", client.cast())?;
        let milliseconds = timeout.as_millis().clamp(50, 5000) as u32;
        // SAFETY: The COM interfaces remain on their owning apartment.
        unsafe {
            native_call(
                "configure the connection deadline",
                controls.SetConnectionTimeout(milliseconds),
            )?;
            native_call(
                "configure the transaction deadline",
                controls.SetTransactionTimeout(milliseconds),
            )?;
            native_call(
                "disable implicit focus changes",
                controls.SetAutoSetFocus(false),
            )?;
        }
        // SAFETY: client is the initialized UI Automation client on this worker.
        let walker = native_call("get the control tree", unsafe {
            client.ControlViewWalker()
        })?;
        Ok(Self {
            client,
            walker,
            tree_timeout: timeout
                .saturating_mul(2)
                .clamp(Duration::from_secs(4), Duration::from_secs(12)),
            session: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            next_element: 1,
            windows: HashMap::new(),
            elements: HashMap::new(),
            by_runtime_id: HashMap::new(),
        })
    }

    fn applications(&mut self) -> Result<Vec<ApplicationRef>> {
        let discovered = desktop_windows()?;
        let mut results = Vec::new();
        let mut seen = HashSet::new();
        // SAFETY: GetShellWindow takes no arguments and returns a borrowed handle.
        let shell = unsafe { GetShellWindow() };
        for hwnd in discovered {
            if hwnd == shell || !window_visible(hwnd) {
                continue;
            }
            let Some(process) = window_process(hwnd) else {
                continue;
            };
            if process.pid == std::process::id() {
                continue;
            }
            let window = Window {
                process,
                handle: hwnd.0 as usize as u64,
            };
            let Ok(root) = self.window_element(window) else {
                continue;
            };
            // SAFETY: The root represents an OS-enumerated top-level window on this apartment.
            let Ok(raw_name) = (unsafe { root.object.CurrentName() }) else {
                continue;
            };
            let Ok(name) = decode_text(&raw_name, MAX_METADATA_UNITS) else {
                continue;
            };
            if name.trim().is_empty() {
                continue;
            }
            seen.insert(window);
            let known = self
                .windows
                .get(&window)
                .filter(|previous| self.same_element(&root, &previous.root).unwrap_or(false));
            let token = if let Some(previous) = known {
                previous.token
            } else {
                self.clear_window_elements(window);
                self.allocate()
            };
            self.windows.insert(window, WindowEntry { root, token });
            self.elements.insert(
                token,
                ElementEntry {
                    element: self.windows[&window].root.clone(),
                    window,
                },
            );
            results.push(ApplicationRef {
                index: 0,
                name,
                backend_locator: BackendLocator::windows_uia(self.locator(window, token)),
            });
        }
        self.windows.retain(|window, _| seen.contains(window));
        self.elements
            .retain(|_, entry| seen.contains(&entry.window));
        self.by_runtime_id
            .retain(|_, token| self.elements.contains_key(token));
        results.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then_with(|| {
                    left.backend_locator
                        .encode()
                        .cmp(&right.backend_locator.encode())
                })
        });
        for (index, result) in results.iter_mut().enumerate() {
            result.index = index + 1;
        }
        Ok(results)
    }

    fn inspect(
        &mut self,
        locator: WindowsUiaLocator,
        options: InspectOptions,
    ) -> Result<SemanticNode> {
        if !self.is_window_root(locator) {
            return Err(WindowsUiaError::Stale);
        }
        let window = locator.into();
        let selected = self.live_window(locator)?;
        let scope = self.scope(locator)?;
        let inside_modal = scope.modal && !self.same_element(&selected, &scope.root)?;
        let mut reader = TreeReader::new(self, window, options);
        let mut node = if inside_modal {
            let mut root = reader.describe(&selected, locator, None)?;
            root.actions.clear();
            root.capabilities.clear();
            if options.max_depth == 0 {
                root.truncations.push(TreeTruncation::MaxDepth {
                    limit: options.max_depth,
                });
            } else if options.max_nodes <= 1 {
                root.truncations.push(TreeTruncation::MaxNodes {
                    limit: options.max_nodes,
                });
            } else {
                reader.remaining -= 1;
                let mut modal = reader.read(scope.root, Some(0), 1)?;
                publish_active(&mut modal, true);
                root.children.push(modal);
            }
            root
        } else {
            let mut root = reader.read(scope.root, None, 0)?;
            publish_active(&mut root, scope.modal);
            root
        };
        reader.read_geometry(&mut node);
        let seen = reader.seen;
        self.live_window(locator)?;
        self.elements.retain(|token, entry| {
            entry.window != window || *token == locator.element || seen.contains(token)
        });
        self.by_runtime_id
            .retain(|_, token| self.elements.contains_key(token));
        Ok(node)
    }

    fn is_window_root(&self, locator: WindowsUiaLocator) -> bool {
        locator.session == self.session
            && self
                .windows
                .get(&locator.into())
                .is_some_and(|window| window.token == locator.element)
    }

    fn live_window(&self, locator: WindowsUiaLocator) -> Result<Element> {
        let window: Window = locator.into();
        let previous = self
            .windows
            .get(&window)
            .filter(|_| locator.session == self.session)
            .ok_or(WindowsUiaError::Stale)?;
        let root = self.window_element(window)?;
        if !self.same_element(&root, &previous.root)? {
            return Err(WindowsUiaError::Stale);
        }
        Ok(root)
    }

    fn window_element(&self, window: Window) -> Result<Element> {
        let hwnd = window.hwnd();
        if window_process(hwnd) != Some(window.process) {
            return Err(WindowsUiaError::Stale);
        }
        // SAFETY: hwnd was resolved to the current owning process before the UIA query.
        let object = native_call("get the selected window", unsafe {
            self.client.ElementFromHandle(hwnd)
        })?;
        let element = Element::read(object, Some(window.process))?;
        if element.process != window.process || window_process(hwnd) != Some(window.process) {
            return Err(WindowsUiaError::Stale);
        }
        // SAFETY: This UIA element is expected to represent the supplied real top-level HWND.
        let native_handle = native_call("identify the window handle", unsafe {
            element.object.CurrentNativeWindowHandle()
        })?;
        if native_handle != hwnd {
            return Err(WindowsUiaError::Stale);
        }
        Ok(element)
    }

    fn same_element(&self, left: &Element, right: &Element) -> Result<bool> {
        if left.process != right.process || left.runtime_id != right.runtime_id {
            return Ok(false);
        }
        // SAFETY: Both UIA proxies are on this client apartment and refer to live registry entries.
        native_call("compare exact UI Automation identities", unsafe {
            self.client.CompareElements(&left.object, &right.object)
        })
        .map(|equal| equal.as_bool())
    }

    fn locator(&self, window: Window, element: u64) -> WindowsUiaLocator {
        WindowsUiaLocator {
            process_id: window.process.pid,
            process_start: window.process.start,
            window: window.handle,
            session: self.session,
            element,
        }
    }

    fn allocate(&mut self) -> u64 {
        let next = self.next_element;
        self.next_element += 1;
        next
    }

    fn intern(&mut self, window: Window, element: &Element) -> Result<WindowsUiaLocator> {
        let root = &self.windows[&window];
        if self.same_element(element, &root.root)? {
            return Ok(self.locator(window, root.token));
        }
        let key = (window, element.runtime_id.clone());
        if let Some(token) = self.by_runtime_id.get(&key).copied() {
            if self.same_element(element, &self.elements[&token].element)? {
                return Ok(self.locator(window, token));
            }
            self.elements.remove(&token);
        }
        let token = self.allocate();
        self.elements.insert(
            token,
            ElementEntry {
                element: element.clone(),
                window,
            },
        );
        self.by_runtime_id.insert(key, token);
        Ok(self.locator(window, token))
    }

    fn clear_window_elements(&mut self, window: Window) {
        self.elements.retain(|_, entry| entry.window != window);
        self.by_runtime_id.retain(|(key, _), _| *key != window);
    }

    fn scope(&self, locator: WindowsUiaLocator) -> Result<Scope> {
        let window: Window = locator.into();
        let root = self.live_window(locator)?;
        let hwnd = window.hwnd();
        if !window_visible(hwnd) || window_minimized(hwnd) {
            return Err(WindowsUiaError::ScopeUnavailable);
        }
        let mut owned_modal = None;
        for candidate in desktop_windows()? {
            if candidate == hwnd
                || !window_visible(candidate)
                || window_minimized(candidate)
                || !owned_by(candidate, hwnd)
            {
                continue;
            }
            let Some(process) = window_process(candidate) else {
                return Err(WindowsUiaError::ScopeUnavailable);
            };
            let element = self.window_element(Window {
                process,
                handle: candidate.0 as usize as u64,
            })?;
            let Some(pattern) = window_pattern(&element.object)? else {
                continue;
            };
            // SAFETY: This pattern is the current owned top-level window on the worker.
            if native_call("read owned window modality", unsafe {
                pattern.CurrentIsModal()
            })?
            .as_bool()
            {
                if owned_modal.is_some() {
                    return Err(WindowsUiaError::ScopeUnavailable);
                }
                owned_modal = Some(element);
            }
        }
        let (surface, mut modal) = if let Some(owned) = owned_modal {
            (owned, true)
        } else {
            let modal = window_pattern(&root.object)?
                .map(|pattern| -> Result<_> {
                    // SAFETY: pattern represents the selected, retained window in this apartment.
                    native_call("read window modal state", unsafe {
                        pattern.CurrentIsModal()
                    })
                })
                .transpose()?;
            (root, modal.is_some_and(|modal| modal.as_bool()))
        };
        let scoped = if let Some(nested) = self.nested_modal(&surface)? {
            modal = true;
            nested
        } else {
            surface
        };
        if let Some(pattern) = window_pattern(&scoped.object)? {
            // SAFETY: This Window pattern belongs to the current scope root.
            let interaction = native_call("read current window interaction state", unsafe {
                pattern.CurrentWindowInteractionState()
            })?;
            if [
                WindowInteractionState_BlockedByModalWindow,
                WindowInteractionState_Closing,
                WindowInteractionState_NotResponding,
            ]
            .contains(&interaction)
            {
                return Err(WindowsUiaError::ScopeUnavailable);
            }
        }
        // SAFETY: The current UIA element has been resolved from the selected visible owner.
        if !native_call("read the scope root enabled state", unsafe {
            scoped.object.CurrentIsEnabled()
        })?
        .as_bool()
        {
            return Err(WindowsUiaError::ScopeUnavailable);
        }
        Ok(Scope {
            root: scoped,
            modal,
        })
    }

    fn nested_modal(&self, root: &Element) -> Result<Option<Element>> {
        let value = VARIANT::from(UIA_WindowControlTypeId.0);
        // SAFETY: This query uses a built-in control type and confines matches to this live root.
        let condition = native_call("build the nested window query", unsafe {
            self.client
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &value)
        })?;
        let array = native_call("find windows inside the current scope", unsafe {
            root.object.FindAll(TreeScope_Descendants, &condition)
        })?;
        // SAFETY: The returned IUIAutomationElementArray lives on this worker.
        let count = native_call("count nested windows", unsafe { array.Length() })?;
        if !(0..=MAX_MODAL_WINDOWS).contains(&count) {
            return Err(WindowsUiaError::ScopeUnavailable);
        }
        let mut modal = None;
        for index in 0..count {
            // SAFETY: index is in bounds for the fixed UIA result array.
            let object = native_call("read a nested window", unsafe { array.GetElement(index) })?;
            // SAFETY: This live window describes its own visibility and modal state.
            if native_call("read nested window visibility", unsafe {
                object.CurrentIsOffscreen()
            })?
            .as_bool()
            {
                continue;
            }
            let Some(pattern) = window_pattern(&object)? else {
                continue;
            };
            let is_modal = native_call("read nested window modality", unsafe {
                pattern.CurrentIsModal()
            })?;
            if is_modal.as_bool() {
                if modal.is_some() {
                    return Err(WindowsUiaError::ScopeUnavailable);
                }
                modal = Some(Element::read(object, None)?);
            }
        }
        Ok(modal)
    }

    fn current_target(&self, locator: WindowsUiaLocator) -> Result<CurrentTarget> {
        let window = locator.into();
        let entry = self
            .elements
            .get(&locator.element)
            .filter(|entry| entry.window == window && locator.session == self.session)
            .ok_or(WindowsUiaError::Stale)?;
        let scope = self.scope(locator)?;
        let current = Element::read(entry.element.object.clone(), Some(entry.element.process))?;
        if !self.same_element(&current, &entry.element)?
            || process_start(current.process.pid) != Some(current.process.start)
        {
            return Err(WindowsUiaError::Stale);
        }
        let active_modal = if self.same_element(&scope.root, &current)? {
            Some(scope.modal)
        } else {
            let mut parent = current.object.clone();
            let mut found = false;
            for _ in 0..MAX_SCOPE_DEPTH {
                // SAFETY: Each parent belongs to the fresh public control view of this client.
                let Some(next) = optional_element("read current element ancestry", unsafe {
                    self.walker.GetParentElement(&parent)
                })?
                else {
                    break;
                };
                // SAFETY: Both proxies are on this apartment.
                if native_call("confirm scope ancestry", unsafe {
                    self.client.CompareElements(&next, &scope.root.object)
                })?
                .as_bool()
                {
                    found = true;
                    break;
                }
                parent = next;
            }
            if !found {
                return Err(WindowsUiaError::OutsideScope);
            }
            None
        };
        self.live_window(locator)?;
        Ok(CurrentTarget {
            target: current,
            active_modal,
        })
    }

    fn require_live_target(
        &self,
        locator: WindowsUiaLocator,
        target: &IUIAutomationElement,
    ) -> Result<()> {
        let current = self.current_target(locator)?.target.object;
        // SAFETY: The object being delivered to must equal the freshly scoped object.
        if !native_call("confirm exact scope immediately before delivery", unsafe {
            self.client.CompareElements(&current, target)
        })?
        .as_bool()
        {
            return Err(WindowsUiaError::Stale);
        }
        // SAFETY: The current target is the exact live, scoped UIA object.
        if native_call("recheck password state", unsafe {
            current.CurrentIsPassword()
        })?
        .as_bool()
            || !native_call("recheck enabled state", unsafe {
                current.CurrentIsEnabled()
            })?
            .as_bool()
        {
            return Err(WindowsUiaError::Unsupported(
                "an enabled non-secret UIA target",
            ));
        }
        Ok(())
    }
}

impl Element {
    fn read(object: IUIAutomationElement, known_process: Option<Process>) -> Result<Self> {
        // SAFETY: Every element passed here came from a live UIA client on the owning worker.
        let pid = native_call("read element process identity", unsafe {
            object.CurrentProcessId()
        })?;
        let pid = u32::try_from(pid).map_err(|_| WindowsUiaError::Stale)?;
        let process = match known_process {
            Some(process) if process.pid == pid => process,
            Some(_) => return Err(WindowsUiaError::Stale),
            None => Process {
                pid,
                start: process_start(pid).ok_or(WindowsUiaError::Stale)?,
            },
        };
        let runtime_id = element_runtime_id(&object)?;
        Ok(Self {
            object,
            process,
            runtime_id,
        })
    }
}

fn publish_active(node: &mut SemanticNode, modal: bool) {
    node.states.push(SemanticState::Other("active".into()));
    node.role = if modal {
        SemanticRole::Dialog
    } else {
        SemanticRole::Window
    };
    if modal {
        node.states.push(SemanticState::Other("modal".into()));
    }
}

struct TreeReader<'a> {
    native: &'a mut NativeUia,
    window: Window,
    options: InspectOptions,
    deadline: Instant,
    remaining: usize,
    ids: RuntimeIdAllocator,
    seen: HashSet<u64>,
}

impl<'a> TreeReader<'a> {
    fn new(native: &'a mut NativeUia, window: Window, mut options: InspectOptions) -> Self {
        let deadline = Instant::now() + native.tree_timeout;
        options.max_depth = options.max_depth.min(256);
        Self {
            native,
            window,
            options,
            deadline,
            remaining: options.max_nodes.saturating_sub(1),
            ids: RuntimeIdAllocator::default(),
            seen: HashSet::new(),
        }
    }

    /// Probe exact retained elements after reading the semantic tree. A
    /// missing or slow optional rectangle must not truncate semantic nodes.
    fn read_geometry(&self, root: &mut SemanticNode) {
        let deadline = self.deadline.min(Instant::now() + GEOMETRY_BUDGET);
        let mut candidates = Vec::new();
        collect_geometry_candidates(root, 0, &mut candidates);
        candidates.sort_by_key(|candidate| (candidate.priority, candidate.depth));
        for candidate in candidates.into_iter().take(MAX_GEOMETRY_CANDIDATES) {
            if Instant::now() >= deadline {
                break;
            }
            let Some(entry) = self.native.elements.get(&candidate.element) else {
                continue;
            };
            // SAFETY: This retained, exact UIA element belongs to the tree
            // reader's apartment. UIA returns physical screen coordinates.
            *candidate.geometry = unsafe { entry.element.object.CurrentBoundingRectangle() }
                .ok()
                .and_then(screen_geometry);
        }
    }

    fn read(
        &mut self,
        element: Element,
        index: Option<usize>,
        depth: usize,
    ) -> Result<SemanticNode> {
        let locator = self.native.intern(self.window, &element)?;
        let mut node = self.describe(&element, locator, index)?;
        if node.text_input_kind == Some(TextInputKind::Password) {
            return Ok(node);
        }
        if Instant::now() >= self.deadline {
            node.truncations.push(TreeTruncation::OperationTimeout {
                operation: "read children",
                node_id: node.backend_locator.encode(),
            });
            return Ok(node);
        }
        // SAFETY: This retained element belongs to the same apartment as the control walker.
        let child = optional_element("read first child", unsafe {
            self.native.walker.GetFirstChildElement(&element.object)
        });
        let mut child = match child {
            Ok(child) => child,
            Err(error) => {
                node.truncations
                    .push(truncation(&error, "read children", &node.backend_locator));
                return Ok(node);
            }
        };
        let mut index = 0;
        while let Some(current) = child {
            if Instant::now() >= self.deadline {
                node.truncations.push(TreeTruncation::OperationTimeout {
                    operation: "read children",
                    node_id: node.backend_locator.encode(),
                });
                break;
            }
            if depth >= self.options.max_depth {
                node.truncations.push(TreeTruncation::MaxDepth {
                    limit: self.options.max_depth,
                });
                break;
            }
            if self.remaining == 0 {
                node.truncations.push(TreeTruncation::MaxNodes {
                    limit: self.options.max_nodes,
                });
                break;
            }
            // A node with inaccessible properties still consumes the traversal budget.
            self.remaining -= 1;
            let result = Element::read(current.clone(), None)
                .and_then(|element| self.read(element, Some(index), depth + 1));
            match result {
                Ok(child) => node.children.push(child),
                Err(error) => {
                    let problem = truncation(&error, "read children", &node.backend_locator);
                    if !node.truncations.contains(&problem) {
                        node.truncations.push(problem);
                    }
                }
            }
            index += 1;
            // SAFETY: current belongs to the same apartment as the control walker.
            child = match optional_element("read next sibling", unsafe {
                self.native.walker.GetNextSiblingElement(&current)
            }) {
                Ok(sibling) => sibling,
                Err(error) => {
                    node.truncations.push(truncation(
                        &error,
                        "read children",
                        &node.backend_locator,
                    ));
                    break;
                }
            };
        }
        Ok(node)
    }

    fn describe(
        &mut self,
        element: &Element,
        locator: WindowsUiaLocator,
        index_in_parent: Option<usize>,
    ) -> Result<SemanticNode> {
        if !self.seen.insert(locator.element) {
            return Err(WindowsUiaError::Unsupported(
                "a unique element in the UI Automation tree",
            ));
        }
        let object = &element.object;
        // SAFETY: All calls in this block read properties of the retained element in this apartment.
        let (control, secret, enabled, focused, focusable, offscreen) = unsafe {
            (
                native_call("read control type", object.CurrentControlType())?,
                native_call("read password state", object.CurrentIsPassword())?.as_bool(),
                native_call("read enabled state", object.CurrentIsEnabled())?.as_bool(),
                object
                    .CurrentHasKeyboardFocus()
                    .ok()
                    .is_some_and(|value| value.as_bool()),
                object
                    .CurrentIsKeyboardFocusable()
                    .ok()
                    .is_some_and(|value| value.as_bool()),
                object
                    .CurrentIsOffscreen()
                    .ok()
                    .map(|value| value.as_bool()),
            )
        };
        let mut role = semantic_role(control);
        let backend_locator = BackendLocator::windows_uia(locator);
        let mut states = Vec::new();
        let mut actions = Vec::new();
        let mut capabilities = Vec::new();
        let mut interfaces = Vec::new();
        let mut truncations = Vec::new();
        let mut value = None;
        if enabled {
            states.push(SemanticState::Enabled);
        } else {
            states.push(SemanticState::Other("disabled".into()));
        }
        if focused {
            states.push(SemanticState::Focused);
        }
        if focusable {
            states.push(SemanticState::Other("focusable".into()));
        }
        if offscreen == Some(false) {
            states.push(SemanticState::Other("showing".into()));
        }
        let (name, description) = if secret {
            role = SemanticRole::TextInput;
            (None, None)
        } else {
            // SAFETY: The element's password state was read above.
            unsafe {
                (
                    metadata_text(object.CurrentName()),
                    metadata_text(object.CurrentHelpText()),
                )
            }
        };
        if !secret && matches!(role, SemanticRole::TextInput | SemanticRole::Document) {
            match pattern::<IUIAutomationValuePattern>(object, UIA_ValuePatternId) {
                Ok(Some(pattern)) => {
                    interfaces.push("ValuePattern".into());
                    match text_value(&pattern) {
                        Ok(text) => {
                            interfaces.push("Text".into());
                            // SAFETY: pattern is the element's current Value pattern.
                            match native_call("read Value pattern writability", unsafe {
                                pattern.CurrentIsReadOnly()
                            }) {
                                Ok(read_only) if enabled && !read_only.as_bool() => {
                                    let multiline = role == SemanticRole::Document
                                        || text.contains(['\r', '\n']);
                                    role = SemanticRole::TextInput;
                                    states.push(SemanticState::Editable);
                                    interfaces.push("EditableText".into());
                                    capabilities.push(SemanticCapability::EditText);
                                    if multiline {
                                        states.push(SemanticState::Other("multi-line".into()));
                                        capabilities.push(SemanticCapability::EditComplexText);
                                    }
                                }
                                Ok(_) => states.push(SemanticState::ReadOnly),
                                Err(error) => truncations.push(truncation(
                                    &error,
                                    "read value",
                                    &backend_locator,
                                )),
                            }
                            value = Some(text);
                        }
                        Err(error) => {
                            truncations.push(truncation(&error, "read value", &backend_locator))
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => truncations.push(truncation(&error, "read value", &backend_locator)),
            }
        }
        if !secret {
            let current = element_patterns(object, control);
            states.extend(current.states);
            if current.state_unavailable {
                truncations.push(TreeTruncation::ReadFailure {
                    operation: "read states",
                    node_id: backend_locator.encode(),
                });
            }
            if enabled {
                actions = current
                    .actions
                    .iter()
                    .enumerate()
                    .map(|(index, action)| SemanticAction {
                        index: index as i32,
                        name: action.name().into(),
                        description: None,
                        keybinding: None,
                    })
                    .collect();
                if actions.iter().any(|action| action.name == "press") {
                    capabilities.push(SemanticCapability::Activate);
                }
            }
        }
        let text_input_kind = (role == SemanticRole::TextInput).then_some(if secret {
            TextInputKind::Password
        } else {
            TextInputKind::Plain
        });
        Ok(SemanticNode {
            runtime_id: self.ids.allocate(),
            debug: DebugInfo {
                atspi_role: format!("UIA control {}", control.0),
                object_path: backend_locator.encode(),
                interfaces,
                ..DebugInfo::default()
            },
            backend_locator,
            index_in_parent,
            role,
            name,
            description,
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

struct GeometryCandidate<'a> {
    priority: u8,
    depth: usize,
    element: u64,
    geometry: &'a mut Option<Geometry>,
}

fn collect_geometry_candidates<'a>(
    node: &'a mut SemanticNode,
    depth: usize,
    candidates: &mut Vec<GeometryCandidate<'a>>,
) {
    if node.text_input_kind == Some(TextInputKind::Password) {
        return;
    }
    // Showing is emitted only after UIA explicitly reports IsOffscreen=false.
    if node
        .states
        .iter()
        .any(|state| matches!(state, SemanticState::Other(value) if value == "showing"))
        && let Some(locator) = node.backend_locator.as_windows_uia()
    {
        let priority = if node.states.contains(&SemanticState::Focused) {
            Some(0)
        } else if matches!(
            node.role,
            SemanticRole::Window
                | SemanticRole::Dialog
                | SemanticRole::Document
                | SemanticRole::TextInput
        ) {
            Some(1)
        } else if !node.actions.is_empty() || !node.capabilities.is_empty() {
            Some(2)
        } else if !node.children.is_empty() || node.name.is_some() || node.value.is_some() {
            Some(3)
        } else {
            None
        };
        if let Some(priority) = priority {
            candidates.push(GeometryCandidate {
                priority,
                depth,
                element: locator.element,
                geometry: &mut node.debug.geometry,
            });
        }
    }
    for child in &mut node.children {
        collect_geometry_candidates(child, depth + 1, candidates);
    }
}

fn screen_geometry(rect: RECT) -> Option<Geometry> {
    // Reject sentinel and implausible edges before the layout performs
    // arithmetic on coordinates, widths and areas. Monitors may lie left of
    // or above the primary screen, so valid negative positions stay intact.
    if [rect.left, rect.top, rect.right, rect.bottom]
        .into_iter()
        .any(|edge| edge.unsigned_abs() >= 1_000_000)
    {
        return None;
    }
    let width = rect.right.checked_sub(rect.left)?;
    let height = rect.bottom.checked_sub(rect.top)?;
    (width > 0 && height > 0).then_some(Geometry {
        x: rect.left,
        y: rect.top,
        width,
        height,
    })
}

fn semantic_role(control: UIA_CONTROLTYPE_ID) -> SemanticRole {
    use SemanticRole::*;
    // Generated Win32 constants use the Windows SDK's casing.
    #[allow(non_upper_case_globals)]
    match control {
        UIA_WindowControlTypeId => Window,
        UIA_GroupControlTypeId | UIA_PaneControlTypeId => Container,
        UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId => Button,
        UIA_CheckBoxControlTypeId => CheckBox,
        UIA_RadioButtonControlTypeId => RadioButton,
        UIA_EditControlTypeId => TextInput,
        UIA_TextControlTypeId => Text,
        UIA_DocumentControlTypeId => Document,
        UIA_ToolBarControlTypeId | UIA_AppBarControlTypeId => Toolbar,
        UIA_HyperlinkControlTypeId => Link,
        UIA_ImageControlTypeId => Image,
        UIA_ComboBoxControlTypeId => ComboBox,
        UIA_MenuBarControlTypeId => MenuBar,
        UIA_MenuControlTypeId => Menu,
        UIA_MenuItemControlTypeId => MenuItem,
        UIA_ListControlTypeId => List,
        UIA_ListItemControlTypeId => ListItem,
        UIA_TabItemControlTypeId => Tab,
        UIA_TabControlTypeId => TabList,
        UIA_TreeControlTypeId => Tree,
        UIA_TreeItemControlTypeId => TreeItem,
        UIA_TableControlTypeId | UIA_DataGridControlTypeId => Table,
        UIA_DataItemControlTypeId => Row,
        UIA_HeaderItemControlTypeId => Cell,
        UIA_SliderControlTypeId | UIA_ScrollBarControlTypeId | UIA_SpinnerControlTypeId => Slider,
        UIA_ProgressBarControlTypeId => ProgressBar,
        UIA_StatusBarControlTypeId => StatusBar,
        other => Unknown(format!("UIA control {}", other.0)),
    }
}

fn pattern<T: Interface>(element: &IUIAutomationElement, id: UIA_PATTERN_ID) -> Result<Option<T>> {
    // SAFETY: The UIA element is retained on this worker and the pattern uses the exact COM IID.
    match unsafe { element.GetCurrentPatternAs::<T>(id) } {
        Ok(pattern) => Ok(Some(pattern)),
        Err(error)
            if null_object(&error)
                || error.code() == E_NOTIMPL
                || error.code().0 as u32 == UIA_E_NOTSUPPORTED =>
        {
            Ok(None)
        }
        Err(error) => Err(map_error("query a control pattern", error)),
    }
}

fn window_pattern(element: &IUIAutomationElement) -> Result<Option<IUIAutomationWindowPattern>> {
    pattern(element, UIA_WindowPatternId)
}

fn text_value_pattern(element: &IUIAutomationElement) -> Result<IUIAutomationValuePattern> {
    // SAFETY: The live scoped element remains on the COM worker.
    let (control, secret) = unsafe {
        (
            native_call("read text control type", element.CurrentControlType())?,
            native_call("read password state", element.CurrentIsPassword())?,
        )
    };
    if secret.as_bool() || !is_text_control(control) {
        return Err(WindowsUiaError::Unsupported("a non-secret text control"));
    }
    pattern(element, UIA_ValuePatternId)?.ok_or(WindowsUiaError::Unsupported(
        "a readable string Value pattern",
    ))
}

fn text_value(pattern: &IUIAutomationValuePattern) -> Result<String> {
    // SAFETY: pattern owns the current scoped Value interface on this worker.
    let value = native_call("read the current Value pattern string", unsafe {
        pattern.CurrentValue()
    })?;
    decode_text(&value, external_text_limit())
}

fn decode_text(value: &BSTR, limit: usize) -> Result<String> {
    if value.len() > limit {
        return Err(WindowsUiaError::TextTooLarge);
    }
    let text = String::from_utf16(value)
        .map_err(|_| WindowsUiaError::Unsupported("a valid Unicode UI Automation string"))?;
    if text.len() > limit {
        return Err(WindowsUiaError::TextTooLarge);
    }
    Ok(text)
}

fn metadata_text(value: windows::core::Result<BSTR>) -> Option<String> {
    value
        .ok()
        .and_then(|value| decode_text(&value, MAX_METADATA_UNITS).ok())
        .filter(|value| !value.is_empty())
}

enum PublicAction {
    Invoke(IUIAutomationInvokePattern, &'static str),
    Toggle(IUIAutomationTogglePattern),
    Expand(IUIAutomationExpandCollapsePattern),
    Collapse(IUIAutomationExpandCollapsePattern),
    Select(IUIAutomationSelectionItemPattern),
}

impl PublicAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Invoke(_, name) => name,
            Self::Toggle(_) => "toggle",
            Self::Expand(_) => "expand",
            Self::Collapse(_) => "collapse",
            Self::Select(_) => "select",
        }
    }

    fn execute(&self) -> Result<()> {
        // SAFETY: The exact advertised pattern was freshly read on the live scoped element.
        let result = unsafe {
            match self {
                Self::Invoke(pattern, _) => pattern.Invoke(),
                Self::Toggle(pattern) => pattern.Toggle(),
                Self::Expand(pattern) => pattern.Expand(),
                Self::Collapse(pattern) => pattern.Collapse(),
                Self::Select(pattern) => pattern.Select(),
            }
        };
        native_call("deliver the advertised UI Automation action", result)
    }
}

struct PatternEvidence {
    actions: Vec<PublicAction>,
    states: Vec<SemanticState>,
    state_unavailable: bool,
}

fn public_actions(element: &IUIAutomationElement) -> Result<Vec<PublicAction>> {
    // SAFETY: The element was freshly validated for identity and scope.
    let control = native_call("read action control type", unsafe {
        element.CurrentControlType()
    })?;
    Ok(element_patterns(element, control).actions)
}

// Match the Windows SDK's names for its generated state constants.
#[allow(non_upper_case_globals)]
fn element_patterns(
    element: &IUIAutomationElement,
    control: UIA_CONTROLTYPE_ID,
) -> PatternEvidence {
    let mut evidence = PatternEvidence {
        actions: Vec::new(),
        states: Vec::new(),
        state_unavailable: false,
    };
    match pattern(element, UIA_InvokePatternId) {
        Ok(Some(invoke)) => {
            evidence
                .actions
                .push(PublicAction::Invoke(invoke, invoke_name(control)));
        }
        Ok(None) => {}
        Err(_) => evidence.state_unavailable = true,
    }
    match pattern::<IUIAutomationTogglePattern>(element, UIA_TogglePatternId) {
        Ok(Some(toggle)) => {
            // SAFETY: toggle is this element's advertised Toggle pattern.
            match unsafe { toggle.CurrentToggleState() } {
                Ok(ToggleState_On) => evidence.states.push(SemanticState::Checked),
                Ok(ToggleState_Indeterminate) => evidence.states.push(SemanticState::Indeterminate),
                Ok(ToggleState_Off) => {}
                _ => evidence.state_unavailable = true,
            }
            evidence.actions.push(PublicAction::Toggle(toggle));
        }
        Ok(None) if control == UIA_CheckBoxControlTypeId => evidence.state_unavailable = true,
        Ok(None) => {}
        Err(_) => evidence.state_unavailable = true,
    }
    match pattern::<IUIAutomationExpandCollapsePattern>(element, UIA_ExpandCollapsePatternId) {
        Ok(Some(expand)) => {
            // SAFETY: expand is this element's advertised ExpandCollapse pattern.
            match unsafe { expand.CurrentExpandCollapseState() } {
                Ok(ExpandCollapseState_Collapsed) => {
                    evidence.states.push(SemanticState::Collapsed);
                    evidence
                        .states
                        .push(SemanticState::Other("expandable".into()));
                    evidence.actions.push(PublicAction::Expand(expand));
                }
                Ok(ExpandCollapseState_Expanded) => {
                    evidence.states.push(SemanticState::Expanded);
                    evidence
                        .states
                        .push(SemanticState::Other("expandable".into()));
                    evidence.actions.push(PublicAction::Collapse(expand));
                }
                Ok(ExpandCollapseState_PartiallyExpanded) => {
                    // Both exact operations are available, but neither
                    // complete UIA state may be inferred for default focus.
                    evidence.actions.push(PublicAction::Expand(expand.clone()));
                    evidence.actions.push(PublicAction::Collapse(expand));
                }
                Ok(ExpandCollapseState_LeafNode) => {}
                _ => {
                    evidence.state_unavailable = true;
                    evidence.actions.push(PublicAction::Expand(expand.clone()));
                    evidence.actions.push(PublicAction::Collapse(expand));
                }
            }
        }
        Ok(None) => {}
        Err(_) => evidence.state_unavailable = true,
    }
    match pattern::<IUIAutomationSelectionItemPattern>(element, UIA_SelectionItemPatternId) {
        Ok(Some(select)) => {
            // SAFETY: select is the element's advertised SelectionItem pattern.
            match unsafe { select.CurrentIsSelected() } {
                Ok(selected) if selected.as_bool() => {
                    evidence.states.push(SemanticState::Selected);
                    if control == UIA_RadioButtonControlTypeId {
                        evidence.states.push(SemanticState::Checked);
                    }
                }
                Ok(_) => {}
                Err(_) => evidence.state_unavailable = true,
            }
            evidence.actions.push(PublicAction::Select(select));
        }
        Ok(None) if control == UIA_RadioButtonControlTypeId => evidence.state_unavailable = true,
        Ok(None) => {}
        Err(_) => evidence.state_unavailable = true,
    }
    evidence
}

fn is_text_control(control: UIA_CONTROLTYPE_ID) -> bool {
    control == UIA_EditControlTypeId || control == UIA_DocumentControlTypeId
}

fn invoke_name(control: UIA_CONTROLTYPE_ID) -> &'static str {
    // Shared "press" can qualify semantic Submit on an editor or ComboBox.
    // UIA Invoke on those controls is only their advertised native action.
    if is_text_control(control) || control == UIA_ComboBoxControlTypeId {
        "UIA Invoke"
    } else {
        "press"
    }
}

fn native_call<T>(operation: &'static str, value: windows::core::Result<T>) -> Result<T> {
    value.map_err(|error| map_error(operation, error))
}

fn map_error(operation: &'static str, error: windows::core::Error) -> WindowsUiaError {
    let code = error.code().0;
    if code as u32 == UIA_E_ELEMENTNOTAVAILABLE {
        WindowsUiaError::Stale
    } else {
        WindowsUiaError::Native { operation, code }
    }
}

fn null_object(error: &windows::core::Error) -> bool {
    error.code().is_ok() || error.code() == E_POINTER
}

fn optional_element(
    operation: &'static str,
    value: windows::core::Result<IUIAutomationElement>,
) -> Result<Option<IUIAutomationElement>> {
    match value {
        Ok(element) => Ok(Some(element)),
        Err(error) if null_object(&error) => Ok(None),
        Err(error) => Err(map_error(operation, error)),
    }
}

fn truncation(
    error: &WindowsUiaError,
    operation: &'static str,
    locator: &BackendLocator,
) -> TreeTruncation {
    let node_id = locator.encode();
    if matches!(error, WindowsUiaError::Native { code, .. } if *code as u32 == UIA_E_TIMEOUT) {
        TreeTruncation::OperationTimeout { operation, node_id }
    } else {
        TreeTruncation::ReadFailure { operation, node_id }
    }
}

fn desktop_windows() -> Result<Vec<HWND>> {
    unsafe extern "system" fn record(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: EnumWindows calls synchronously with the Vec pointer supplied below.
        let windows = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
        windows.push(hwnd);
        true.into()
    }
    let mut windows = Vec::<HWND>::new();
    // SAFETY: The callback uses data only during this synchronous call.
    native_call("enumerate top-level windows", unsafe {
        EnumWindows(
            Some(record),
            LPARAM((&mut windows as *mut Vec<HWND>) as isize),
        )
    })?;
    Ok(windows)
}

fn window_visible(hwnd: HWND) -> bool {
    // SAFETY: Win32 accepts a borrowed HWND and returns false if it is invalid.
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

fn window_minimized(hwnd: HWND) -> bool {
    // SAFETY: Win32 accepts a borrowed HWND.
    unsafe { IsIconic(hwnd).as_bool() }
}

fn owned_by(mut hwnd: HWND, owner: HWND) -> bool {
    for _ in 0..MAX_SCOPE_DEPTH {
        // SAFETY: Win32 accepts a borrowed HWND and supplies a borrowed owner handle.
        let Ok(parent) = (unsafe { GetWindow(hwnd, GW_OWNER) }) else {
            return false;
        };
        if parent == owner {
            return true;
        }
        if parent == hwnd {
            return false;
        }
        hwnd = parent;
    }
    false
}

fn window_process(hwnd: HWND) -> Option<Process> {
    // SAFETY: Win32 accepts a borrowed HWND without dereferencing it in client memory.
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return None;
    }
    let mut pid = 0;
    // SAFETY: pid is writable for the synchronous call.
    let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if tid == 0 || pid == 0 {
        return None;
    }
    Some(Process {
        pid,
        start: process_start(pid)?,
    })
}

struct ProcessHandle(HANDLE);

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: The handle was acquired through OpenProcess and is closed exactly once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn process_start(pid: u32) -> Option<u64> {
    // SAFETY: OpenProcess validates the PID. Only query rights are requested.
    let handle =
        ProcessHandle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    let mut birth = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: All four FILETIME locations are valid and writable, and the handle is owned.
    unsafe { GetProcessTimes(handle.0, &mut birth, &mut exit, &mut kernel, &mut user) }.ok()?;
    let stamp = (u64::from(birth.dwHighDateTime) << 32) | u64::from(birth.dwLowDateTime);
    (stamp != 0).then_some(stamp)
}

struct RuntimeIdArray(*mut SAFEARRAY);

impl Drop for RuntimeIdArray {
    fn drop(&mut self) {
        // SAFETY: GetRuntimeId returned ownership, and the data lock was released after copying.
        let _ = unsafe { SafeArrayDestroy(self.0) };
    }
}

fn element_runtime_id(element: &IUIAutomationElement) -> Result<Vec<i32>> {
    // SAFETY: The retained UIA element remains on the worker COM apartment.
    let raw = native_call("read UI Automation runtime identity", unsafe {
        element.GetRuntimeId()
    })?;
    if raw.is_null() {
        return Err(WindowsUiaError::Unsupported("a UI Automation runtime ID"));
    }
    let id = RuntimeIdArray(raw);
    // SAFETY: id is an owned SAFEARRAY returned by the system UI Automation client.
    unsafe {
        if SafeArrayGetDim(id.0) != 1 || SafeArrayGetElemsize(id.0) != size_of::<i32>() as u32 {
            return Err(WindowsUiaError::Unsupported(
                "a one-dimensional UI Automation runtime ID",
            ));
        }
        let low = native_call("read runtime ID bounds", SafeArrayGetLBound(id.0, 1))?;
        let high = native_call("read runtime ID bounds", SafeArrayGetUBound(id.0, 1))?;
        let length = i64::from(high) - i64::from(low) + 1;
        if !(1..=MAX_RUNTIME_ID_LENGTH as i64).contains(&length) {
            return Err(WindowsUiaError::Unsupported(
                "a bounded UI Automation runtime ID",
            ));
        }
        let mut data = std::ptr::null_mut();
        native_call("lock runtime ID data", SafeArrayAccessData(id.0, &mut data))?;
        let vector = if data.is_null() || !data.cast::<i32>().is_aligned() {
            Err(WindowsUiaError::Unsupported(
                "aligned UI Automation runtime ID data",
            ))
        } else {
            Ok(std::slice::from_raw_parts(data.cast::<i32>(), length as usize).to_vec())
        };
        native_call("unlock runtime ID data", SafeArrayUnaccessData(id.0))?;
        vector
    }
}

struct ComApartment;

impl ComApartment {
    fn initialize() -> Result<Self> {
        // SAFETY: This runs once on a new worker thread; Drop pairs successful initialization.
        native_call("initialize COM MTA", unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()
        })?;
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: The creating thread is still running and all UIA objects were dropped.
        unsafe { CoUninitialize() };
    }
}

#[cfg(test)]
mod tests {
    use super::{BSTR, Geometry, RECT, WindowsUiaError, decode_text, invoke_name, screen_geometry};
    use windows::Win32::UI::Accessibility::{
        UIA_ButtonControlTypeId, UIA_ComboBoxControlTypeId, UIA_DocumentControlTypeId,
        UIA_EditControlTypeId,
    };

    #[test]
    fn screen_bounds_preserve_negative_multi_monitor_coordinates() {
        let rect = RECT {
            left: -800,
            top: -400,
            right: -100,
            bottom: 200,
        };
        assert_eq!(
            screen_geometry(rect),
            Some(Geometry {
                x: -800,
                y: -400,
                width: 700,
                height: 600,
            })
        );
    }

    #[test]
    fn screen_bounds_reject_empty_inverted_and_overflowing_rectangles() {
        for (left, top, right, bottom) in [
            (0, 0, 0, 0),
            (100, 0, 10, 8),
            (0, 100, 10, 8),
            (i32::MIN, 0, i32::MAX, 10),
            (i32::MAX - 10, 0, i32::MAX, 10),
        ] {
            assert_eq!(
                screen_geometry(RECT {
                    left,
                    top,
                    right,
                    bottom
                }),
                None
            );
        }
    }

    #[test]
    fn value_readback_preserves_exact_text_and_byte_limit() {
        for text in ["", "字👋\0\r\n "] {
            let value = BSTR::from(text);
            assert_eq!(decode_text(&value, text.len()).unwrap(), text);
        }
        let value = BSTR::from("字");
        assert!(matches!(
            decode_text(&value, 2),
            Err(WindowsUiaError::TextTooLarge)
        ));
    }

    #[test]
    fn editor_invoke_does_not_publish_a_semantic_submit_alias() {
        assert_eq!(invoke_name(UIA_EditControlTypeId), "UIA Invoke");
        assert_eq!(invoke_name(UIA_DocumentControlTypeId), "UIA Invoke");
        assert_eq!(invoke_name(UIA_ComboBoxControlTypeId), "UIA Invoke");
        assert_eq!(invoke_name(UIA_ButtonControlTypeId), "press");
    }
}
