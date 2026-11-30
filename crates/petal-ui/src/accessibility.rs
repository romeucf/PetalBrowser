//! Native AccessKit integration, created only when accessibility is requested.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use accesskit::{
    Action, ActionHandler, ActionRequest, ActivationHandler, Node, NodeId, Rect, Role, TreeId,
    TreeInfo, TreeUpdate,
};
use petal_core::thread_affinity::ThreadAffine;

use crate::focus::{FocusRing, FocusTarget};

const ROOT: NodeId = NodeId(1);
const TARGETS: [FocusTarget; 4] = [
    FocusTarget::Tabs,
    FocusTarget::Address,
    FocusTarget::Bookmarks,
    FocusTarget::Web,
];

fn node_id(target: FocusTarget) -> NodeId {
    NodeId(match target {
        FocusTarget::Tabs => 2,
        FocusTarget::Address => 3,
        FocusTarget::Bookmarks => 4,
        FocusTarget::Web => 5,
    })
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Snapshot {
    pub(crate) ring: FocusRing,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) chrome_dpi: u32,
}

impl Snapshot {
    fn tree(self) -> TreeUpdate {
        let right = f64::from(self.width);
        let bottom = f64::from(self.height);
        let bookmarks = self.ring.contains(FocusTarget::Bookmarks);
        let dpi = self.chrome_dpi.max(96);
        let logical_width = u32::try_from((u64::from(self.width) * 96).div_ceil(u64::from(dpi)))
            .unwrap_or(self.width);
        let geom = crate::theme::ChromeGeometry::compute(logical_width, bookmarks);
        let pixels = |logical: u32| (f64::from(logical) * f64::from(dpi) / 96.0).round();
        let chrome_bottom = pixels(geom.total_height_px);
        let omni = geom.omnibox_rect;
        let mut nodes = Vec::with_capacity(5);
        let mut children = Vec::with_capacity(4);
        for (target, role, label, bounds) in [
            (
                FocusTarget::Tabs,
                Role::TabList,
                "Tabs",
                Rect::new(
                    0.0,
                    0.0,
                    right,
                    pixels(crate::theme::TAB_STRIP_ROW_HEIGHT_PX),
                ),
            ),
            (
                FocusTarget::Address,
                Role::TextInput,
                "Address bar",
                Rect::new(
                    pixels(omni.x1),
                    pixels(omni.y1),
                    pixels(omni.x2),
                    pixels(omni.y2),
                ),
            ),
            (
                FocusTarget::Bookmarks,
                Role::Toolbar,
                "Bookmarks bar",
                Rect::new(
                    0.0,
                    pixels(crate::CHROME_STRIP_HEIGHT_PX),
                    right,
                    chrome_bottom,
                ),
            ),
            (
                FocusTarget::Web,
                Role::Group,
                "Web content",
                Rect::new(0.0, chrome_bottom, right, bottom.max(chrome_bottom)),
            ),
        ] {
            if self.ring.contains(target) {
                let id = node_id(target);
                let mut node = Node::new(role);
                node.set_label(label);
                node.set_bounds(bounds);
                node.add_action(Action::Focus);
                if target == FocusTarget::Address {
                    node.set_read_only();
                }
                children.push(id);
                nodes.push((id, node));
            }
        }

        let mut root = Node::new(Role::Window);
        root.set_label("Petal");
        root.set_bounds(Rect::new(0.0, 0.0, right, bottom));
        root.set_children(children);
        nodes.push((ROOT, root));
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(ROOT)),
            tree_id: TreeId::ROOT,
            focus: node_id(self.ring.target()),
        }
    }
}

#[derive(Default)]
struct Shared {
    snapshot: Mutex<Snapshot>,
    nodes: AtomicUsize,
    requested_focus: AtomicU64,
}

#[derive(Clone)]
struct Handler(Arc<Shared>);

impl Handler {
    fn new(snapshot: Snapshot) -> Self {
        Self(Arc::new(Shared {
            snapshot: Mutex::new(snapshot),
            ..Shared::default()
        }))
    }

    fn set_snapshot(&self, snapshot: Snapshot) {
        *self
            .0
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    fn tree(&self) -> TreeUpdate {
        let snapshot = *self
            .0
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let update = snapshot.tree();
        self.0.nodes.store(update.nodes.len(), Ordering::Relaxed);
        update
    }
}

impl ActivationHandler for Handler {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        Some(self.tree())
    }
}

impl ActionHandler for Handler {
    fn do_action(&mut self, request: ActionRequest) {
        if request.action == Action::Focus && request.target_tree == TreeId::ROOT {
            self.0
                .requested_focus
                .store(request.target_node.0, Ordering::Relaxed);
        }
    }
}

#[cfg(target_os = "linux")]
impl accesskit::DeactivationHandler for Handler {
    fn deactivate_accessibility(&mut self) {
        self.0.nodes.store(0, Ordering::Relaxed);
        self.0.requested_focus.store(0, Ordering::Relaxed);
    }
}

#[cfg(windows)]
type NativeAdapter = accesskit_windows::Adapter;
#[cfg(target_os = "macos")]
type NativeAdapter = accesskit_macos::Adapter;
#[cfg(target_os = "linux")]
type NativeAdapter = accesskit_unix::Adapter;

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
type NativeAdapter = ();

struct PlatformAccessKitAdapter {
    native: NativeAdapter,
    handler: Handler,
}

/// The native adapter and its tree are absent until an accessibility request.
pub struct LazyAccessibilityBridge {
    adapter: ThreadAffine<Option<PlatformAccessKitAdapter>>,
}

impl std::fmt::Debug for LazyAccessibilityBridge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LazyAccessibilityBridge")
            .field("installed", &self.is_installed())
            .field("node_count", &self.node_count())
            .finish()
    }
}

impl Default for LazyAccessibilityBridge {
    fn default() -> Self {
        Self {
            adapter: ThreadAffine::new(None),
        }
    }
}

impl LazyAccessibilityBridge {
    /// Whether this window has installed its platform adapter.
    pub fn is_installed(&self) -> bool {
        self.adapter.is_some()
    }

    /// Node count from the most recently published tree. Dormant windows report zero.
    pub fn node_count(&self) -> usize {
        self.adapter
            .as_ref()
            .map_or(0, |adapter| adapter.handler.0.nodes.load(Ordering::Relaxed))
    }

    /// Drop the adapter and release this window's tree.
    pub fn deactivate(&mut self) {
        *self.adapter = None;
    }

    pub(crate) fn take_focus_request(&self) -> Option<FocusTarget> {
        let adapter = self.adapter.as_ref()?;
        let id = adapter.handler.0.requested_focus.swap(0, Ordering::Relaxed);
        TARGETS.into_iter().find(|&target| node_id(target).0 == id)
    }

    pub(crate) fn set_snapshot(&self, snapshot: Snapshot) {
        if let Some(adapter) = self.adapter.as_ref() {
            adapter.handler.set_snapshot(snapshot);
        }
    }

    #[cfg(windows)]
    pub(crate) fn install_windows(
        &mut self,
        hwnd: accesskit_windows::HWND,
        focused: bool,
        snapshot: Snapshot,
    ) {
        if !self.is_installed() {
            let handler = Handler::new(snapshot);
            let native = NativeAdapter::new(hwnd, focused, handler.clone());
            *self.adapter = Some(PlatformAccessKitAdapter { native, handler });
        }
    }

    #[cfg(windows)]
    pub(crate) fn windows_get_object(
        &mut self,
        wparam: accesskit_windows::WPARAM,
        lparam: accesskit_windows::LPARAM,
    ) -> Option<impl Into<accesskit_windows::LRESULT> + use<>> {
        let adapter = self.adapter.as_mut()?;
        adapter
            .native
            .handle_wm_getobject(wparam, lparam, &mut adapter.handler)
    }

    #[cfg(windows)]
    pub(crate) fn windows_update(&mut self) -> Option<accesskit_windows::QueuedEvents> {
        let adapter = self.adapter.as_mut()?;
        adapter.native.update_if_active(|| adapter.handler.tree())
    }

    #[cfg(windows)]
    pub(crate) fn windows_focus(
        &mut self,
        focused: bool,
    ) -> Option<accesskit_windows::QueuedEvents> {
        let adapter = self.adapter.as_mut()?;
        adapter.native.update_window_focus_state(focused)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn install_unix(&mut self, snapshot: Snapshot) {
        if !self.is_installed() {
            let handler = Handler::new(snapshot);
            let native = NativeAdapter::new(handler.clone(), handler.clone(), handler.clone());
            *self.adapter = Some(PlatformAccessKitAdapter { native, handler });
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn unix_focus(&mut self, focused: bool) {
        if let Some(adapter) = self.adapter.as_mut() {
            adapter.native.update_window_focus_state(focused);
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn unix_update(&mut self) {
        if let Some(adapter) = self.adapter.as_mut() {
            adapter.native.update_if_active(|| adapter.handler.tree());
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) unsafe fn install_macos(
        &mut self,
        view: *mut std::ffi::c_void,
        focused: bool,
        snapshot: Snapshot,
    ) {
        if !self.is_installed() {
            let handler = Handler::new(snapshot);
            // SAFETY: The AppKit host guarantees a live NSView on the main thread.
            let native = unsafe { NativeAdapter::new(view, focused, handler.clone()) };
            *self.adapter = Some(PlatformAccessKitAdapter { native, handler });
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn macos_children(&mut self) -> *mut std::ffi::c_void {
        self.adapter
            .as_mut()
            .map_or(std::ptr::null_mut(), |adapter| {
                adapter.native.view_children(&mut adapter.handler).cast()
            })
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn macos_focus(&mut self, focused: bool) -> Option<accesskit_macos::QueuedEvents> {
        let adapter = self.adapter.as_mut()?;
        adapter.native.update_view_focus_state(focused)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn macos_update(&mut self) -> Option<accesskit_macos::QueuedEvents> {
        let adapter = self.adapter.as_mut()?;
        adapter.native.update_if_active(|| adapter.handler.tree())
    }
}

pub(crate) fn sync_web_request(
    requested: &mut Option<petal_core::TabId>,
    next: Option<petal_core::TabId>,
    commands: &mut std::collections::VecDeque<crate::UiCommand>,
) {
    if *requested == next {
        return;
    }
    if let Some(tab) = requested.take() {
        commands.push_back(crate::UiCommand::SetWebAccessibility {
            tab,
            enabled: false,
        });
    }
    if let Some(tab) = next {
        commands.push_back(crate::UiCommand::SetWebAccessibility { tab, enabled: true });
    }
    *requested = next;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Default)]
pub(crate) struct HostedAccessibility {
    pub(crate) bridge: LazyAccessibilityBridge,
    pub(crate) snapshot: Snapshot,
    pub(crate) web_tab: Option<petal_core::TabId>,
    requested_web: Option<petal_core::TabId>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl HostedAccessibility {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self {
            snapshot: Snapshot {
                width,
                height,
                chrome_dpi: 96,
                ..Snapshot::default()
            },
            ..Self::default()
        }
    }

    pub(crate) fn update_model(&mut self, model: &crate::ChromeViewModel, width: u32, height: u32) {
        self.web_tab = model
            .tabs
            .iter()
            .find(|tab| tab.is_active && !model.showing_native_home)
            .map(|tab| tab.id);
        self.snapshot.width = width;
        self.snapshot.height = height;
        self.snapshot
            .ring
            .configure(model.show_bookmarks_bar, self.web_tab.is_some());
    }

    pub(crate) fn sync(&mut self, commands: &mut std::collections::VecDeque<crate::UiCommand>) {
        self.bridge.set_snapshot(self.snapshot);
        let tab = self.web_tab.filter(|_| self.bridge.is_installed());
        sync_web_request(&mut self.requested_web, tab, commands);
        #[cfg(target_os = "linux")]
        self.bridge.unix_update();
        #[cfg(target_os = "macos")]
        if let Some(events) = self.bridge.macos_update() {
            events.raise();
        }
    }
}
