//! Screen reader provider over the widget list. T19.
//!
//! The answers come from the widget list, which belongs to the window's thread. So the providers
//! ask for COM threading and are not agile: UI Automation then calls them on that thread, from its
//! message loop. A call that arrives while the window is in use, on another thread or after the
//! window closed finds no list and returns `UIA_E_ELEMENTNOTAVAILABLE`. Nothing here waits.
//!
//! `UIAutomationCore.dll` is loaded by hand, when a client first asks for the tree. The crate's own
//! functions must not be called: they would make Windows load it at every start.
//!
//! The program runs as administrator. Windows keeps programs without those rights from reading or
//! using the widgets, except those it trusts with `uiAccess`, such as Narrator. No message filter
//! is opened for them here, and `WM_WIDGET` must never be let through either.

#![allow(non_upper_case_globals)] // the names of Windows' constants, in patterns

use std::cell::Cell;
use std::mem::ManuallyDrop;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::core::{implement, s, w, Error, IUnknown, Result, BOOL, BSTR, HRESULT};
use windows::core::{ComObject, IUnknownImpl, InterfaceRef, PCSTR, PCWSTR};
use windows::Win32::Foundation::{
    E_OUTOFMEMORY, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, SAFEARRAY};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, PostMessageW};

use crate::ui::widgets::{Role, Ui, Widget};
use crate::ui::window::{scale_of, WM_WIDGET};

// Most tests put a stand-in list in place of a window.
#[cfg(not(test))]
use crate::ui::window::with_ui;
#[cfg(test)]
use tests::with_ui;

/// Passed to Windows as a plain pointer.
type Simple<'a> = InterfaceRef<'a, IRawElementProviderSimple>;

/// The functions of `UIAutomationCore.dll` in use.
struct Api {
    answer: unsafe extern "system" fn(HWND, WPARAM, LPARAM, Option<Simple>) -> LRESULT,
    host: unsafe extern "system" fn(HWND, *mut Option<IRawElementProviderSimple>) -> HRESULT,
    listening: unsafe extern "system" fn() -> BOOL,
    event: unsafe extern "system" fn(Simple, UIA_EVENT_ID) -> HRESULT,
    structure: unsafe extern "system" fn(Simple, StructureChangeType, *mut i32, i32) -> HRESULT,
    /// Says a text. Not there before Windows 10 1709.
    notify: Option<Notify>,
    disconnect_all: unsafe extern "system" fn() -> HRESULT,
}

/// The last two are a BSTR each.
type Notify = unsafe extern "system" fn(
    Simple,
    NotificationKind,
    NotificationProcessing,
    *const u16,
    *const u16,
) -> HRESULT;

/// Empty until a client has asked. It then stays, as the library does.
static API: OnceLock<Option<Api>> = OnceLock::new();

/// The library, if a client has asked before. Never loads it.
fn loaded() -> Option<&'static Api> {
    API.get()?.as_ref()
}

fn load() -> Option<Api> {
    /// SAFETY: `T` must be the type of the function `name`.
    unsafe fn find<T>(module: HMODULE, name: PCSTR) -> Option<T> {
        let f = GetProcAddress(module, name)?;
        const { assert!(size_of::<T>() == size_of::<usize>()) };
        Some(std::mem::transmute_copy(&f))
    }
    // SAFETY: the types above are those of the functions, from the crate's own declarations. Only
    // the system folder is searched.
    unsafe {
        let name = w!("uiautomationcore.dll");
        let m = LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        Some(Api {
            answer: find(m, s!("UiaReturnRawElementProvider"))?,
            host: find(m, s!("UiaHostProviderFromHwnd"))?,
            listening: find(m, s!("UiaClientsAreListening"))?,
            event: find(m, s!("UiaRaiseAutomationEvent"))?,
            structure: find(m, s!("UiaRaiseStructureChangedEvent"))?,
            notify: find(m, s!("UiaRaiseNotificationEvent")),
            disconnect_all: find(m, s!("UiaDisconnectAllProviders"))?,
        })
    }
}

thread_local! {
    /// Whether COM calls to objects of this thread come in through its message loop.
    static APARTMENT: bool =
        // SAFETY: plain call. It fails when the thread is in the other mode already.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    /// What clients were last told about the open window. `None` until one asks for it.
    ///
    /// Without a destructor, so that it can be used up to the end of the thread.
    static SEEN: ManuallyDrop<Cell<Option<Seen>>> = const { ManuallyDrop::new(Cell::new(None)) };
}

/// Answers `WM_GETOBJECT`. `None` means the caller passes the message to `DefWindowProcW`.
pub fn handle_getobject(hwnd: HWND, wparam: WPARAM, lparam: LPARAM, ui: &Ui) -> Option<LRESULT> {
    // Only the lower half of `lparam` counts.
    if lparam.0 as i32 != UiaRootObjectId || !APARTMENT.with(|a| *a) {
        return None;
    }
    let api = API.get_or_init(load).as_ref()?;
    SEEN.with(|seen| seen.set(seen.take().or_else(|| Some(Seen::of(hwnd, ui)))));
    let root = provider(hwnd, 0, 0);
    // SAFETY: `root` outlives the call, which takes its own reference.
    let answer = unsafe { (api.answer)(hwnd, wparam, lparam, Some(root.as_interface())) };
    (answer.0 != 0).then_some(answer)
}

/// Answers `WM_GETOBJECT` of a window that only holds pixels of its parent: a screen reader is told
/// that it is nothing to stop at. `None` as for `handle_getobject`.
pub fn hide(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if lparam.0 as i32 != UiaRootObjectId || !APARTMENT.with(|a| *a) {
        return None;
    }
    let api = API.get_or_init(load).as_ref()?;
    let nothing = ComObject::new(Nothing(hwnd.0 as isize));
    // SAFETY: `nothing` outlives the call, which takes its own reference.
    let answer = unsafe { (api.answer)(hwnd, wparam, lparam, Some(nothing.as_interface())) };
    (answer.0 != 0).then_some(answer)
}

#[implement(IRawElementProviderSimple, Agile = false)]
struct Nothing(isize);

impl IRawElementProviderSimple_Impl for Nothing_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    fn GetPatternProvider(&self, _: UIA_PATTERN_ID) -> Result<IUnknown> {
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        Ok(match id {
            UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => false.into(),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        let api = loaded().ok_or_else(gone)?;
        let mut host = None;
        // SAFETY: `host` outlives the call, which puts a new reference there.
        unsafe { (api.host)(HWND(self.0 as _), &mut host) }.ok()?;
        host.ok_or_else(gone)
    }
}

/// Releases every provider of the window. Called from `WM_NCDESTROY`, when the widget list is
/// gone already, so that no call that still comes in makes a new one.
///
/// Windows refuses this when another program closes the window with `SendMessage`. Then what a
/// client holds stays until it lets go: a few numbers each, that answer "not available".
pub fn disconnect(hwnd: HWND) {
    SEEN.with(|seen| seen.take());
    let Some(api) = loaded() else { return };
    // SAFETY: plain calls. All providers of this process belong to its one main window, and the
    // elements that clients still hold are found by no other function.
    unsafe {
        (api.answer)(hwnd, WPARAM(0), LPARAM(0), None);
        let _ = (api.disconnect_all)();
    }
}

/// Tells clients what the frame just drawn has changed. Does nothing when there are none.
///
/// Called after each paint: the focus and the list only change together with one. Changed values
/// are not reported, as they come every second; they are read when the focus gets there.
///
/// Windows waits for the client while it is told, so one that hangs is left alone for a while.
pub fn frame_drawn(hwnd: HWND) {
    const SLOW: Duration = Duration::from_millis(250);
    const REST: Duration = Duration::from_secs(10);
    thread_local! {
        static LEFT: Cell<Option<Instant>> = const { Cell::new(None) };
    }
    if LEFT.get().is_some_and(|at| at.elapsed() < REST) {
        return;
    }
    let begun = Instant::now();
    tell(hwnd);
    LEFT.set((begun.elapsed() > SLOW).then(Instant::now));
}

fn tell(hwnd: HWND) {
    let Some(api) = loaded() else { return };
    // SAFETY: plain call.
    if !unsafe { (api.listening)() }.as_bool() {
        return;
    }
    let Some(new) = with_ui(hwnd, |ui| Seen::of(hwnd, ui)) else {
        return;
    };
    let Some(old) = SEEN.with(|seen| seen.take()) else {
        return;
    };
    let news = old.news(&new);
    SEEN.with(|seen| seen.set(Some(new)));
    for (id, what) in news {
        let Some(from) = with_ui(hwnd, |ui| provider(hwnd, id, owner(ui))) else {
            return;
        };
        let from = from.as_interface();
        // SAFETY: plain calls.
        let _ = unsafe {
            match what {
                News::Structure => {
                    let kind = StructureChangeType_ChildrenInvalidated;
                    (api.structure)(from, kind, std::ptr::null_mut(), 0)
                }
                News::Selected => (api.event)(from, UIA_SelectionItem_ElementSelectedEventId),
                News::Focus => (api.event)(from, UIA_AutomationFocusChangedEventId),
                News::Dialog | News::Strip | News::Value => {
                    let Some(notify) = api.notify else { continue };
                    let text = with_ui(hwnd, |ui| match what {
                        News::Dialog => ui.dialog.clone(),
                        News::Value => slider_value(ui),
                        _ => ui.strip.clone(),
                    });
                    let text = text.unwrap_or_default();
                    // Both are only read, and outlive the call.
                    let (text, id) = (BSTR::from(text.as_str()), BSTR::from("dialog"));
                    let kind = NotificationKind_Other;
                    let how = match what {
                        News::Value => NotificationProcessing_MostRecent,
                        _ => NotificationProcessing_ImportantAll,
                    };
                    (notify)(from, kind, how, text.as_ptr(), id.as_ptr())
                }
            }
        };
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum News {
    Structure,
    Selected,
    Focus,
    /// One has opened, and its text is read out.
    Dialog,
    /// The same for the strip over the page.
    Strip,
    /// The slider with the focus stands elsewhere.
    Value,
}

/// The parts of a frame whose change is worth an event.
#[derive(Default)]
struct Seen {
    /// The widget with the keyboard, 0 for the window itself. `None` while the window has not
    /// got the keyboard.
    focus: Option<u32>,
    /// Everything but the rows of the list, which come and go as they are sorted by value.
    fixed: Vec<u32>,
    rows: usize,
    /// Tabs and rows, and whether each is selected.
    marks: Vec<(u32, bool)>,
    dialog: String,
    strip: String,
    /// Of the slider with the focus.
    value: String,
}

impl Seen {
    fn of(hwnd: HWND, ui: &Ui) -> Seen {
        let (rows, fixed): (Vec<&Widget>, Vec<_>) =
            ui.active().iter().partition(|w| w.role == Role::ListItem);
        let marks = ui.active().iter().filter(|w| selectable(w));
        Seen {
            focus: has_keyboard(hwnd).then(|| ui.focused().map_or(0, |w| w.id)),
            fixed: fixed.iter().map(|w| w.id).collect(),
            rows: rows.len(),
            marks: marks.map(|w| (w.id, w.selected)).collect(),
            dialog: ui.dialog.clone(),
            strip: ui.strip.clone(),
            value: slider_value(ui),
        }
    }

    /// Events for the way from this frame to `new`, with the widget each is about.
    fn news(&self, new: &Seen) -> Vec<(u32, News)> {
        let mut news = Vec::new();
        if (&self.fixed, self.rows) != (&new.fixed, new.rows) {
            news.push((0, News::Structure));
        }
        for (id, on) in &new.marks {
            // Not for a tab that only comes back from behind a menu.
            if *on && self.marks.contains(&(*id, false)) {
                news.push((*id, News::Selected));
            }
        }
        if !new.dialog.is_empty() && self.dialog != new.dialog {
            news.push((0, News::Dialog));
        }
        if !new.strip.is_empty() && self.strip != new.strip {
            news.push((0, News::Strip));
        }
        match new.focus {
            Some(id) if self.focus != new.focus => news.push((id, News::Focus)),
            Some(id) if self.value != new.value => news.push((id, News::Value)),
            _ => {}
        }
        news
    }
}

/// True when `hwnd`, a window of this thread, gets the keys.
fn has_keyboard(hwnd: HWND) -> bool {
    // SAFETY: plain call.
    unsafe { GetFocus() == hwnd }
}

fn slider_value(ui: &Ui) -> String {
    let slider = ui.focused().filter(|w| w.role == Role::Slider);
    slider.map_or(String::new(), |w| w.value.clone())
}

fn selectable(w: &Widget) -> bool {
    matches!(w.role, Role::Tab | Role::Radio | Role::ListItem)
}

fn role_to_control_type(role: Role) -> UIA_CONTROLTYPE_ID {
    match role {
        Role::Button => UIA_ButtonControlTypeId,
        Role::Tab => UIA_TabItemControlTypeId,
        Role::Radio => UIA_RadioButtonControlTypeId,
        Role::ListItem => UIA_ListItemControlTypeId,
        Role::Slider => UIA_SliderControlTypeId,
        Role::Edit => UIA_EditControlTypeId,
        Role::MenuItem => UIA_MenuItemControlTypeId,
        Role::Text => UIA_TextControlTypeId,
        Role::Image => UIA_ImageControlTypeId,
        Role::Switch => UIA_CheckBoxControlTypeId,
    }
}

/// The tree is flat: the window (0) and `ids` below it, in order.
fn navigate(ids: &[u32], current: u32, direction: NavigateDirection) -> Option<u32> {
    if current == 0 {
        return match direction {
            NavigateDirection_FirstChild => ids.first().copied(),
            NavigateDirection_LastChild => ids.last().copied(),
            _ => None, // Windows knows what is around the window
        };
    }
    let at = ids.iter().position(|id| *id == current)?;
    match direction {
        NavigateDirection_Parent => Some(0),
        NavigateDirection_NextSibling => ids.get(at + 1).copied(),
        NavigateDirection_PreviousSibling => ids.get(at.checked_sub(1)?).copied(),
        _ => None,
    }
}

/// An empty value means that there is nothing to say about `id`.
fn property(ui: &Ui, w: &Widget, id: UIA_PROPERTY_ID, keyboard: bool) -> VARIANT {
    match id {
        UIA_ControlTypePropertyId => role_to_control_type(w.role).0.into(),
        // A value is part of the name, which every screen reader reads out. That of a text box
        // has its own pattern.
        UIA_NamePropertyId if w.value.is_empty() || has_pattern(w, UIA_ValuePatternId) => {
            VARIANT::from(w.name.as_str())
        }
        UIA_NamePropertyId => VARIANT::from(format!("{}, {}", w.name, w.value).as_str()),
        UIA_IsEnabledPropertyId => w.enabled.into(),
        UIA_IsKeyboardFocusablePropertyId => w.focusable().into(),
        UIA_IsOffscreenPropertyId => (w.rect.h <= 0.0 || w.rect.w <= 0.0).into(),
        UIA_HasKeyboardFocusPropertyId => (keyboard && ui.focus == Some(w.id)).into(),
        _ => VARIANT::default(),
    }
}

fn has_pattern(w: &Widget, pattern: UIA_PATTERN_ID) -> bool {
    match pattern {
        UIA_InvokePatternId => {
            w.action != 0 && !matches!(w.role, Role::Tab | Role::Radio | Role::Switch)
        }
        UIA_SelectionItemPatternId => selectable(w),
        UIA_ExpandCollapsePatternId => w.expanded.is_some(),
        UIA_ValuePatternId => matches!(w.role, Role::Edit | Role::Slider),
        // Only the checked row of a menu is known to be one that can be checked.
        UIA_TogglePatternId => w.role == Role::Switch || w.role == Role::MenuItem && w.selected,
        _ => false,
    }
}

fn error(code: u32) -> Error {
    Error::from_hresult(HRESULT(code as i32))
}

fn gone() -> Error {
    error(UIA_E_ELEMENTNOTAVAILABLE)
}

/// ID of what opened the menu in front, or 0.
fn owner(ui: &Ui) -> u32 {
    ui.menu.as_ref().map_or(0, |m| m.owner)
}

fn provider(hwnd: HWND, id: u32, menu: u32) -> ComObject<Provider> {
    ComObject::new(Provider {
        window: hwnd.0 as isize,
        id,
        menu,
        #[cfg(test)]
        _live: tests::Live::new(),
    })
}

/// The window (ID 0) or one widget. Holds no state of the window, so it may outlive it.
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    IInvokeProvider,
    ISelectionItemProvider,
    IExpandCollapseProvider,
    IValueProvider,
    IToggleProvider,
    Agile = false
)]
struct Provider {
    window: isize,
    id: u32,
    /// `owner` when this was made: all menus number their rows the same way.
    menu: u32,
    #[cfg(test)]
    _live: tests::Live,
}

impl Provider {
    fn hwnd(&self) -> HWND {
        HWND(self.window as _)
    }

    fn look<R>(&self, f: impl FnOnce(&Ui) -> R) -> Result<R> {
        with_ui(self.hwnd(), f).ok_or_else(gone)
    }

    fn widget<R>(&self, f: impl FnOnce(&Ui, &Widget) -> R) -> Result<R> {
        self.look(|ui| {
            let w = ui.get(self.id).filter(|_| owner(ui) == self.menu)?;
            Some(f(ui, w))
        })?
        .ok_or_else(gone)
    }

    /// The window, or a widget of the present frame.
    fn other(&self, ui: &Ui, id: u32) -> IRawElementProviderFragment {
        provider(self.hwnd(), id, if id == 0 { 0 } else { owner(ui) }).into_interface()
    }

    fn post(&self, focus: bool) -> Result<()> {
        let (id, what) = (WPARAM(self.id as usize), LPARAM(isize::from(focus)));
        // SAFETY: plain call.
        unsafe { PostMessageW(Some(self.hwnd()), WM_WIDGET, id, what) }
    }

    /// The same as Enter on the widget: with the focus on it, an opened menu gets the focus too.
    /// Posted, so that nothing the widget does happens inside the client's call.
    fn run(&self) -> Result<()> {
        if !self.widget(|_, w| w.enabled)? {
            return Err(error(UIA_E_ELEMENTNOTENABLED));
        }
        self.post(true)?;
        self.post(false)
    }
}

// An empty error is success with a null result: "there is none".

impl IRawElementProviderSimple_Impl for Provider_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        // The title bar is ours too, so Windows must not add the buttons of a standard one.
        Ok(ProviderOptions_ServerSideProvider
            | ProviderOptions_UseComThreading
            | ProviderOptions_RefuseNonClientSupport)
    }

    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        if self.id == 0 {
            self.look(|_| ())?;
        } else if self.widget(|_, w| has_pattern(w, pattern))? {
            return Ok(self.to_object().into_interface());
        }
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        if self.id == 0 {
            // Windows fills in the name and the rest from the window itself.
            return self.look(|_| VARIANT::default());
        }
        let keyboard = has_keyboard(self.hwnd());
        self.widget(|ui, w| property(ui, w, id, keyboard))
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        if self.id != 0 {
            return Err(Error::empty());
        }
        let api = loaded().ok_or_else(gone)?;
        let mut host = None;
        // SAFETY: `host` outlives the call, which puts a new reference there.
        unsafe { (api.host)(self.hwnd(), &mut host) }.ok()?;
        host.ok_or_else(gone)
    }
}

impl IRawElementProviderFragment_Impl for Provider_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        if self.id != 0 {
            self.widget(|_, _| ())?;
        }
        self.look(|ui| {
            let ids: Vec<u32> = ui.active().iter().map(|w| w.id).collect();
            navigate(&ids, self.id, direction).map(|id| self.other(ui, id))
        })?
        .ok_or_else(Error::empty)
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        if self.id == 0 {
            return Err(Error::empty()); // made from the window handle by Windows
        }
        let parts = [UiaAppendRuntimeId, self.id, self.menu];
        // SAFETY: a new array of 4-byte numbers, handed to the caller. Its indexes are all valid.
        unsafe {
            let array = SafeArrayCreateVector(VT_I4, 0, parts.len() as u32);
            if array.is_null() {
                return Err(E_OUTOFMEMORY.into());
            }
            for (i, part) in (0i32..).zip(&parts) {
                let _ = SafeArrayPutElement(array, &i, (&raw const *part).cast());
            }
            Ok(array)
        }
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        if self.id == 0 {
            self.look(|_| ())?;
            let mut r = RECT::default();
            // SAFETY: `r` outlives the call.
            unsafe { GetWindowRect(self.hwnd(), &mut r)? };
            return Ok(UiaRect {
                left: r.left.into(),
                top: r.top.into(),
                width: (r.right - r.left).into(),
                height: (r.bottom - r.top).into(),
            });
        }
        let r = self.widget(|_, w| w.rect)?;
        let scale = scale_of(self.hwnd()).ok_or_else(gone)?;
        let mut corner = POINT::default();
        // SAFETY: `corner` outlives the call.
        let _ = unsafe { ClientToScreen(self.hwnd(), &mut corner) };
        Ok(UiaRect {
            left: f64::from(corner.x) + f64::from(r.x * scale),
            top: f64::from(corner.y) + f64::from(r.y * scale),
            width: (r.w * scale).into(),
            height: (r.h * scale).into(),
        })
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Err(Error::empty())
    }

    /// Windows has given the window the keyboard by now.
    fn SetFocus(&self) -> Result<()> {
        if self.id == 0 {
            return self.look(|_| ());
        }
        self.widget(|_, _| ())?;
        self.post(true)
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        self.look(|_| provider(self.hwnd(), 0, 0).into_interface())
    }
}

impl IRawElementProviderFragmentRoot_Impl for Provider_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let scale = scale_of(self.hwnd()).ok_or_else(gone)?;
        let mut p = POINT {
            x: x as i32,
            y: y as i32,
        };
        // SAFETY: `p` outlives the call.
        let _ = unsafe { ScreenToClient(self.hwnd(), &mut p) };
        self.look(|ui| {
            let hit = ui.hit(p.x as f32 / scale, p.y as f32 / scale);
            self.other(ui, hit.unwrap_or(0))
        })
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        self.look(|ui| ui.focused().map(|w| self.other(ui, w.id)))?
            .ok_or_else(Error::empty)
    }
}

impl IInvokeProvider_Impl for Provider_Impl {
    fn Invoke(&self) -> Result<()> {
        self.run()
    }
}

impl ISelectionItemProvider_Impl for Provider_Impl {
    fn Select(&self) -> Result<()> {
        self.run()
    }

    fn AddToSelection(&self) -> Result<()> {
        self.run()
    }

    fn RemoveFromSelection(&self) -> Result<()> {
        Err(error(UIA_E_INVALIDOPERATION))
    }

    fn IsSelected(&self) -> Result<BOOL> {
        self.widget(|_, w| w.selected.into())
    }

    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        Err(Error::empty())
    }
}

impl IExpandCollapseProvider_Impl for Provider_Impl {
    fn Expand(&self) -> Result<()> {
        self.run()
    }

    /// While the menu is open the widget is behind it and not available, so there is nothing to
    /// close here.
    fn Collapse(&self) -> Result<()> {
        self.widget(|_, _| ())
    }

    fn ExpandCollapseState(&self) -> Result<ExpandCollapseState> {
        self.widget(|_, w| match w.expanded {
            Some(true) => ExpandCollapseState_Expanded,
            _ => ExpandCollapseState_Collapsed,
        })
    }
}

impl IValueProvider_Impl for Provider_Impl {
    /// Text gets in through the keyboard only: the screens have no other way for it.
    fn SetValue(&self, _: &PCWSTR) -> Result<()> {
        Err(error(UIA_E_NOTSUPPORTED))
    }

    fn Value(&self) -> Result<BSTR> {
        self.widget(|_, w| w.value.as_str().into())
    }

    fn IsReadOnly(&self) -> Result<BOOL> {
        self.widget(|_, w| (!w.enabled || w.role == Role::Slider).into())
    }
}

impl IToggleProvider_Impl for Provider_Impl {
    fn Toggle(&self) -> Result<()> {
        self.run()
    }

    fn ToggleState(&self) -> Result<ToggleState> {
        self.widget(|_, w| match w.selected {
            true => ToggleState_On,
            false => ToggleState_Off,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, Instant};

    use windows::core::{Interface, Ref};
    use windows::Win32::System::Com::{
        CoCreateInstance, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Ole::{SafeArrayDestroy, SafeArrayGetElement};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::System::Variant::VT_BSTR;
    use windows::Win32::UI::HiDpi::{
        SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, IsWindow, SendMessageW, WM_NCHITTEST,
    };

    use super::*;
    use crate::recorder::Shared;
    use crate::ui::gfx::testutil::{gui_objects, mb, memory, pump};
    use crate::ui::gfx::{Gfx, Rect};
    use crate::ui::screens::Screen;
    use crate::ui::theme::Theme;
    use crate::ui::widgets::{Event, Menu, SEARCH_ID};
    use crate::ui::window::{self, Make, Window};
    use crate::ui::WM_TICK;

    static LIVE: AtomicUsize = AtomicUsize::new(0);

    /// Counts the providers that something still refers to.
    pub(super) struct Live;

    impl Live {
        pub(super) fn new() -> Live {
            LIVE.fetch_add(1, SeqCst);
            Live
        }
    }

    impl Drop for Live {
        fn drop(&mut self) {
            LIVE.fetch_sub(1, SeqCst);
        }
    }

    thread_local! {
        static STAND_IN: RefCell<Option<Ui>> = const { RefCell::new(None) };
    }

    /// The stand-in list of this thread, for the null window, or that of a real window.
    pub(super) fn with_ui<R>(hwnd: HWND, f: impl FnOnce(&Ui) -> R) -> Option<R> {
        if hwnd.is_invalid() {
            return STAND_IN.with(|ui| ui.try_borrow().ok()?.as_ref().map(f));
        }
        window::with_ui(hwnd, f)
    }

    const CPU: u32 = 10;
    const MEMORY: u32 = 11;
    const GRAPH: u32 = 20;
    const PRESS: u32 = 21;
    const OFF: u32 = 22;
    const SORT: u32 = 23;
    const ROW: u32 = 100;

    fn at(i: u32) -> Rect {
        Rect {
            x: 20.0,
            y: 60.0 + 40.0 * i as f32,
            w: 200.0,
            h: 30.0,
        }
    }

    /// One widget of every kind. `n` stands for values that change all the time.
    fn widgets(ui: &mut Ui, tab: u32, pressed: u32, n: u32) {
        for (i, (id, name)) in [(CPU, "CPU"), (MEMORY, "Memory")].into_iter().enumerate() {
            ui.add(Widget {
                action: id,
                selected: tab == id,
                value: format!("{n}%"),
                ..Widget::new(id, Role::Tab, at(i as u32), name)
            });
        }
        ui.add(Widget::new(GRAPH, Role::Image, at(2), format!("CPU {n}%")));
        ui.add(Widget {
            action: PRESS,
            ..Widget::new(PRESS, Role::Button, at(3), format!("Pressed {pressed}"))
        });
        ui.add(Widget {
            action: OFF,
            enabled: false,
            ..Widget::new(OFF, Role::Button, at(4), "Off")
        });
        ui.add(Widget {
            action: SORT,
            expanded: Some(false),
            ..Widget::new(SORT, Role::Button, at(5), "Sort")
        });
        ui.add(Widget {
            value: "micro".into(),
            ..Widget::new(SEARCH_ID, Role::Edit, at(6), "Search")
        });
        for i in 0..3 {
            // Sorted by value: another order on every tick.
            let id = ROW + (i + n) % 3;
            ui.add(Widget {
                value: format!("{n}%"),
                ..Widget::new(id, Role::ListItem, at(7 + i), format!("App {id}"))
            });
        }
    }

    fn stand_in(change: impl FnOnce(&mut Ui)) {
        STAND_IN.with(|ui| change(ui.borrow_mut().get_or_insert_default()));
    }

    fn simple(id: u32, menu: u32) -> IRawElementProviderSimple {
        provider(HWND::default(), id, menu).into_interface()
    }

    fn code<T>(r: Result<T>) -> u32 {
        r.err().map_or(0, |e| e.code().0 as u32)
    }

    fn text(p: &IRawElementProviderSimple, id: UIA_PROPERTY_ID) -> String {
        // SAFETY: a call to our own object.
        let v = unsafe { p.GetPropertyValue(id) }.unwrap();
        assert_eq!(v.vt(), VT_BSTR);
        // SAFETY: that is the type of the value, as just checked.
        let name = unsafe { &v.Anonymous.Anonymous.Anonymous.bstrVal };
        let name = name.display().to_string();
        name
    }

    fn flag(p: &IRawElementProviderSimple, id: UIA_PROPERTY_ID) -> bool {
        // SAFETY: a call to our own object.
        bool::try_from(&unsafe { p.GetPropertyValue(id) }.unwrap()).unwrap()
    }

    #[test]
    fn role_to_control_type_covers_every_role() {
        for (role, number) in [
            (Role::Button, 50000),
            (Role::Edit, 50004),
            (Role::Image, 50006),
            (Role::ListItem, 50007),
            (Role::MenuItem, 50011),
            (Role::Tab, 50019),
            (Role::Text, 50020),
            (Role::Switch, 50002),
            (Role::Radio, 50013),
            (Role::Slider, 50015),
        ] {
            assert_eq!(role_to_control_type(role).0, number, "{role:?}");
        }
    }

    #[test]
    fn navigate_goes_through_a_flat_tree() {
        use NavigateDirection_FirstChild as First;
        use NavigateDirection_LastChild as Last;
        use NavigateDirection_NextSibling as Next;
        use NavigateDirection_Parent as Parent;
        use NavigateDirection_PreviousSibling as Previous;
        let ids = [5, 7, 9];
        for (from, way, to) in [
            (0, First, Some(5)),
            (0, Last, Some(9)),
            (0, Next, None),
            (0, Parent, None),
            (5, Next, Some(7)),
            (9, Next, None),
            (9, Previous, Some(7)),
            (5, Previous, None),
            (7, Parent, Some(0)),
            (7, First, None),
            (8, Next, None),
            (8, Parent, None),
        ] {
            assert_eq!(navigate(&ids, from, way), to, "{from} {way:?}");
        }
        assert_eq!(navigate(&[], 0, First), None);
        assert_eq!(navigate(&[], 0, Last), None);
    }

    #[test]
    fn providers_answer_from_the_list() {
        stand_in(|ui| {
            widgets(ui, CPU, 0, 11);
            ui.focus = Some(MEMORY);
        });
        let cpu = simple(CPU, 0);
        assert_eq!(text(&cpu, UIA_NamePropertyId), "CPU, 11%");
        assert_eq!(text(&simple(GRAPH, 0), UIA_NamePropertyId), "CPU 11%");
        assert_eq!(text(&simple(SEARCH_ID, 0), UIA_NamePropertyId), "Search");
        assert!(flag(&cpu, UIA_IsEnabledPropertyId));
        assert!(!flag(&simple(OFF, 0), UIA_IsEnabledPropertyId));
        assert!(!flag(&simple(OFF, 0), UIA_IsKeyboardFocusablePropertyId));
        // SAFETY: calls to our own objects, and one array that is freed here.
        unsafe {
            assert!(cpu
                .GetPropertyValue(UIA_HelpTextPropertyId)
                .unwrap()
                .is_empty());
            let has = |id: u32, pattern| simple(id, 0).GetPatternProvider(pattern).is_ok();
            for (id, expected) in [
                (CPU, [false, true, false, false, false]),
                (PRESS, [true, false, false, false, false]),
                (SORT, [true, false, true, false, false]),
                (SEARCH_ID, [false, false, false, true, false]),
                (ROW, [false, true, false, false, false]),
                (GRAPH, [false; 5]),
                (0, [false; 5]),
            ] {
                let patterns = [
                    UIA_InvokePatternId,
                    UIA_SelectionItemPatternId,
                    UIA_ExpandCollapsePatternId,
                    UIA_ValuePatternId,
                    UIA_TogglePatternId,
                ];
                assert_eq!(patterns.map(|p| has(id, p)), expected, "{id}");
            }
            let edit: IValueProvider = simple(SEARCH_ID, 0).cast().unwrap();
            assert_eq!(edit.Value().unwrap(), "micro");
            assert!(!edit.IsReadOnly().unwrap().as_bool());
            assert_eq!(code(edit.SetValue(w!("x"))), UIA_E_NOTSUPPORTED);
            let tab: ISelectionItemProvider = cpu.cast().unwrap();
            assert!(tab.IsSelected().unwrap().as_bool());
            let off: IInvokeProvider = simple(OFF, 0).cast().unwrap();
            assert_eq!(code(off.Invoke()), UIA_E_ELEMENTNOTENABLED);

            let root: IRawElementProviderFragmentRoot = simple(0, 0).cast().unwrap();
            let id = |p: &IRawElementProviderFragment| {
                let array = p.GetRuntimeId().unwrap();
                let mut parts = [0i32; 3];
                for (i, part) in (0i32..).zip(&mut parts) {
                    SafeArrayGetElement(array, &i, (&raw mut *part).cast()).unwrap();
                }
                SafeArrayDestroy(array).unwrap();
                parts
            };
            assert_eq!(id(&root.GetFocus().unwrap()), [3, MEMORY as i32, 0]);
            let top: IRawElementProviderFragment = root.cast().unwrap();
            let first = top.Navigate(NavigateDirection_FirstChild).unwrap();
            assert_eq!(id(&first), [3, CPU as i32, 0]);
            // The window has no parent here: success, and nothing.
            assert_eq!(code(top.Navigate(NavigateDirection_Parent)), 0);
            assert!(top.Navigate(NavigateDirection_Parent).is_err());
        }
    }

    #[test]
    fn what_is_gone_says_so() {
        stand_in(|ui| widgets(ui, CPU, 0, 11));
        let held = [CPU, SORT, SEARCH_ID, ROW].map(|id| simple(id, 0));
        let root = simple(0, 0);
        let all_gone = |held: &[IRawElementProviderSimple]| {
            for p in held {
                // SAFETY: calls to our own objects.
                unsafe {
                    let part: IRawElementProviderFragment = p.cast().unwrap();
                    let next = NavigateDirection_NextSibling;
                    for code in [
                        code(p.GetPropertyValue(UIA_NamePropertyId)),
                        code(p.GetPatternProvider(UIA_InvokePatternId)),
                        code(part.Navigate(next)),
                        code(part.BoundingRectangle()),
                        code(part.SetFocus()),
                        code(p.cast::<IInvokeProvider>().unwrap().Invoke()),
                        code(p.cast::<ISelectionItemProvider>().unwrap().Select()),
                        code(p.cast::<ISelectionItemProvider>().unwrap().IsSelected()),
                        code(p.cast::<IExpandCollapseProvider>().unwrap().Expand()),
                        code(p.cast::<IExpandCollapseProvider>().unwrap().Collapse()),
                        code(p.cast::<IValueProvider>().unwrap().Value()),
                        code(p.cast::<IToggleProvider>().unwrap().ToggleState()),
                    ] {
                        assert_eq!(code, UIA_E_ELEMENTNOTAVAILABLE);
                    }
                }
            }
        };
        // A menu in front: only its rows are there.
        let rows = |ui: &mut Ui, owner: u32| {
            ui.open_menu(Menu {
                owner,
                ..Default::default()
            });
            ui.begin_modal(at(0));
            ui.add(Widget {
                action: 60,
                selected: true,
                ..Widget::new(500, Role::MenuItem, at(0), "Dark")
            });
        };
        stand_in(|ui| rows(ui, SORT));
        all_gone(&held);
        let row = simple(500, SORT);
        assert_eq!(text(&row, UIA_NamePropertyId), "Dark");
        // SAFETY: calls to our own objects.
        unsafe {
            assert!(row.GetPatternProvider(UIA_TogglePatternId).is_ok());
            let state = row.cast::<IToggleProvider>().unwrap().ToggleState();
            assert_eq!(state.unwrap(), ToggleState_On);
        }
        // The same row number in another menu is another row.
        stand_in(|ui| rows(ui, PRESS));
        all_gone(&[row]);
        // The widgets come back with the frame after the menu.
        stand_in(|ui| {
            ui.close_menu();
            ui.begin();
            widgets(ui, CPU, 0, 12);
        });
        assert_eq!(text(&held[0], UIA_NamePropertyId), "CPU, 12%");
        stand_in(Ui::begin);
        all_gone(&held);
        // In use by the window itself.
        STAND_IN.with(|ui| {
            let _busy = ui.borrow_mut();
            all_gone(&held);
        });
        // Closed.
        STAND_IN.take();
        all_gone(&held);
        // SAFETY: calls to our own objects.
        unsafe {
            let name = root.GetPropertyValue(UIA_NamePropertyId);
            assert_eq!(code(name), UIA_E_ELEMENTNOTAVAILABLE);
            let root: IRawElementProviderFragmentRoot = root.cast().unwrap();
            assert_eq!(code(root.GetFocus()), UIA_E_ELEMENTNOTAVAILABLE);
            let point = root.ElementProviderFromPoint(1.0, 1.0);
            assert_eq!(code(point), UIA_E_ELEMENTNOTAVAILABLE);
        }
    }

    #[test]
    fn only_news_is_told() {
        let frame = |tab, n, focus, set: fn(&mut Ui)| {
            let mut ui = Ui::default();
            widgets(&mut ui, tab, 0, n);
            set(&mut ui);
            Seen {
                focus,
                ..Seen::of(HWND::default(), &ui)
            }
        };
        let same = |_: &mut Ui| {};
        let menu = |ui: &mut Ui| {
            ui.begin_modal(at(0));
            ui.add(Widget::new(500, Role::MenuItem, at(0), "Dark"));
        };
        let old = frame(CPU, 11, Some(CPU), same);
        // New values, and the rows in another order.
        assert_eq!(old.news(&frame(CPU, 12, Some(CPU), same)), []);
        let tab = frame(MEMORY, 11, Some(MEMORY), same);
        let expected = [(MEMORY, News::Selected), (MEMORY, News::Focus)];
        assert_eq!(old.news(&tab), expected);
        let open = frame(CPU, 11, Some(500), menu);
        let expected = [(0, News::Structure), (500, News::Focus)];
        assert_eq!(old.news(&open), expected);
        let expected = [(0, News::Structure), (CPU, News::Focus)];
        assert_eq!(open.news(&old), expected, "the tab was selected before");
        // The keyboard goes to another window and comes back.
        let away = frame(CPU, 11, None, same);
        assert_eq!(old.news(&away), []);
        assert_eq!(away.news(&old), [(CPU, News::Focus)]);
        let search = frame(CPU, 11, Some(CPU), |ui| {
            ui.widgets.pop();
        });
        assert_eq!(old.news(&search), [(0, News::Structure)]);
    }

    // --- With a real window and a real client in a child process. Run it by hand. ---

    #[derive(Default)]
    struct Stand {
        tab: u32,
        pressed: u32,
        ticks: u32,
    }

    impl Screen for Stand {
        fn draw(&mut self, _: &mut Gfx, ui: &mut Ui, _: Rect, _: &Theme) {
            widgets(ui, self.tab, self.pressed, self.ticks);
        }

        fn on_event(&mut self, ev: &Event) -> bool {
            match *ev {
                Event::Action(PRESS) => self.pressed += 1,
                Event::Action(id @ (CPU | MEMORY)) => self.tab = id,
                Event::Tick => self.ticks += 1,
                _ => return false,
            }
            true
        }
    }

    fn aware() {
        // SAFETY: plain call for this thread.
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    }

    fn library_loaded() -> bool {
        // SAFETY: a static string.
        unsafe { GetModuleHandleW(w!("uiautomationcore.dll")) }.is_ok()
    }

    fn open() -> HWND {
        let screen = Stand {
            tab: CPU,
            ..Default::default()
        };
        // Drawn at 150%, to see that the places follow.
        let hwnd = window::open_with(
            Shared::new(None),
            Make::only(Box::new(screen)),
            Some(144),
            false,
        );
        pump();
        hwnd.expect("window")
    }

    fn send(hwnd: HWND, msg: u32, wp: usize) {
        // SAFETY: plain call to a window of this thread.
        unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), None) };
    }

    /// A client can move the keyboard to the window, and then it gets what the user types. So
    /// these tests run on a desktop of their own only, never on the one the user sees.
    fn refuse_the_users_desktop() {
        // The crate's functions sit behind a feature that is not enabled.
        #[link(name = "user32")]
        extern "system" {
            fn GetThreadDesktop(thread: u32) -> isize;
            fn GetUserObjectInformationW(
                object: isize,
                index: i32,
                info: *mut u16,
                bytes: u32,
                needed: *mut u32,
            ) -> i32;
        }
        const UOI_NAME: i32 = 2;
        let (mut name, mut needed) = ([0u16; 64], 0);
        // SAFETY: the buffer has the size given, and both locals outlive the calls.
        let ok = unsafe {
            let desktop = GetThreadDesktop(GetCurrentThreadId());
            GetUserObjectInformationW(desktop, UOI_NAME, name.as_mut_ptr(), 128, &mut needed)
        };
        let name = String::from_utf16_lossy(&name);
        let name = name.trim_end_matches('\0');
        assert!(
            ok != 0 && !name.eq_ignore_ascii_case("Default"),
            "run this on a separate desktop, not on {name:?}"
        );
    }

    const CLIENT: &str = "TASKCONTROL_UIA_WINDOW";

    /// Runs `client` in a child process against `hwnd`, and does here what it asks for.
    fn serve(hwnd: HWND) {
        let exe = std::env::var_os("TASKCONTROL_UIA_EXE")
            .map_or_else(|| std::env::current_exe().unwrap(), Into::into);
        let mut child = Command::new(exe)
            .args([
                "ui::uia::tests::client",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(CLIENT, (hwnd.0 as isize).to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut answer = child.stdin.take().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (tx, rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in lines.map_while(std::io::Result::ok) {
                let _ = tx.send(line);
            }
        });
        let begun = Instant::now();
        loop {
            pump();
            let line = match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(line) => line,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(_) if begun.elapsed() < Duration::from_secs(90) => continue,
                Err(_) => {
                    let _ = child.kill();
                    panic!("the client hangs");
                }
            };
            match line.strip_prefix('@') {
                Some("focus") => {
                    // SAFETY: plain call. It moves the keyboard inside this thread only.
                    let _ = unsafe { SetFocus(Some(hwnd)) };
                }
                Some("ticks") => {
                    for _ in 0..20 {
                        send(hwnd, WM_TICK, 0);
                        pump();
                    }
                }
                Some("busy") => {
                    writeln!(answer, "ok").unwrap();
                    std::thread::sleep(Duration::from_millis(1500));
                    continue;
                }
                Some("close") => {
                    println!("providers held before closing: {}", LIVE.load(SeqCst));
                    let begun = Instant::now();
                    Window::close(hwnd);
                    println!("closed in {:?}", begun.elapsed());
                    while LIVE.load(SeqCst) > 0 && begun.elapsed() < Duration::from_secs(3) {
                        pump();
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let left = LIVE.load(SeqCst);
                    println!("{left} left after {:?}", begun.elapsed());
                    assert_eq!(left, 0, "the client still holds its elements");
                }
                _ => {
                    println!("  client: {line}");
                    continue;
                }
            }
            writeln!(answer, "ok").unwrap();
        }
        reader.join().unwrap();
        assert!(child.wait().unwrap().success(), "the client failed");
    }

    #[test]
    #[ignore = "needs a desktop of its own"]
    fn a_real_client_uses_the_window() {
        refuse_the_users_desktop();
        aware();
        // SAFETY: plain call.
        let front = unsafe { GetForegroundWindow() };
        let report = |what: &str| {
            let (m, (gdi, user)) = (memory(), gui_objects());
            println!(
                "{what}: {:.2} MB private, {:.2} MB private working set, {gdi} GDI, {user} USER",
                mb(m.private),
                mb(m.private_ws)
            );
        };
        for round in 1..=10 {
            let hwnd = open();
            for id in [PRESS, MEMORY, SORT] {
                send(hwnd, WM_WIDGET, id as usize);
                send(hwnd, WM_NCHITTEST, 0);
                send(hwnd, WM_TICK, 0);
                pump();
            }
            // Points and places on the screen fit together.
            let row = provider(hwnd, ROW, 0).into_interface::<IRawElementProviderFragment>();
            let root = provider(hwnd, 0, 0).into_interface::<IRawElementProviderFragmentRoot>();
            // SAFETY: calls to our own objects.
            unsafe {
                let r = row.BoundingRectangle().unwrap();
                assert_eq!((r.width, r.height), (300.0, 45.0));
                let (x, y) = (r.left + 10.0, r.top + 10.0);
                let hit = root.ElementProviderFromPoint(x, y).unwrap();
                let hit = hit.cast::<IRawElementProviderSimple>().unwrap();
                assert!(text(&hit, UIA_NamePropertyId).starts_with("App 100"));
            }
            drop((row, root));
            Window::close(hwnd);
            pump();
            if round % 5 == 0 {
                report(&format!("closed {round:2}, never a client"));
            }
        }
        assert!(!library_loaded(), "UIAutomationCore.dll without a client");
        for round in 1..=5 {
            let hwnd = open();
            serve(hwnd);
            // SAFETY: plain call.
            assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
            pump();
            report(&format!("closed {round:2}, with a client"));
        }
        assert!(library_loaded());
        // SAFETY: plain call.
        let now = unsafe { GetForegroundWindow() };
        assert_eq!(now, front, "the focus was taken");
    }

    #[implement(
        IUIAutomationFocusChangedEventHandler,
        IUIAutomationStructureChangedEventHandler,
        IUIAutomationEventHandler,
        IUIAutomationPropertyChangedEventHandler
    )]
    struct Told(Arc<std::sync::Mutex<Vec<String>>>, i32);

    impl Told {
        fn add(&self, what: &str, e: Ref<IUIAutomationElement>) {
            // The focus is reported for every program there is.
            // SAFETY: calls to a live object.
            let ours = |e: &&IUIAutomationElement| unsafe { e.CurrentProcessId() } == Ok(self.1);
            let Some(e) = e.as_ref().filter(ours) else {
                return;
            };
            // SAFETY: as above.
            let name = unsafe { e.CurrentName() }.ok();
            let name = name.map(|n| n.display().to_string()).unwrap_or_default();
            self.0.lock().unwrap().push(format!("{what} {name}"));
        }
    }

    impl IUIAutomationFocusChangedEventHandler_Impl for Told_Impl {
        fn HandleFocusChangedEvent(&self, e: Ref<IUIAutomationElement>) -> Result<()> {
            self.add("focus", e);
            Ok(())
        }
    }

    impl IUIAutomationStructureChangedEventHandler_Impl for Told_Impl {
        fn HandleStructureChangedEvent(
            &self,
            e: Ref<IUIAutomationElement>,
            _: StructureChangeType,
            _: *const SAFEARRAY,
        ) -> Result<()> {
            self.add("structure", e);
            Ok(())
        }
    }

    impl IUIAutomationEventHandler_Impl for Told_Impl {
        fn HandleAutomationEvent(
            &self,
            e: Ref<IUIAutomationElement>,
            _: UIA_EVENT_ID,
        ) -> Result<()> {
            self.add("selected", e);
            Ok(())
        }
    }

    impl IUIAutomationPropertyChangedEventHandler_Impl for Told_Impl {
        fn HandlePropertyChangedEvent(
            &self,
            e: Ref<IUIAutomationElement>,
            _: UIA_PROPERTY_ID,
            _: &VARIANT,
        ) -> Result<()> {
            self.add("property", e);
            Ok(())
        }
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let begun = Instant::now();
        while !done() {
            assert!(begun.elapsed() < Duration::from_secs(10), "waiting: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The other half of `a_real_client_uses_the_window`, which starts it. Alone it does nothing.
    #[test]
    #[ignore = "started by another test"]
    fn client() {
        let Ok(hwnd) = std::env::var(CLIENT) else {
            return;
        };
        let hwnd = HWND(hwnd.parse::<isize>().unwrap() as _);
        aware();
        let ask = |what: &str| {
            println!("@{what}");
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
        };
        println!();
        // SAFETY: calls to live COM objects of the system, from a thread of the free kind.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).unwrap();
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap();
            let root = uia.ElementFromHandle(hwnd).unwrap();
            let every = uia.CreateTrueCondition().unwrap();
            let children = || {
                let all = root.FindAll(TreeScope_Children, &every).unwrap();
                (0..all.Length().unwrap())
                    .map(|i| all.GetElement(i).unwrap())
                    .collect::<Vec<IUIAutomationElement>>()
            };
            let name = |e: &IUIAutomationElement| e.CurrentName().unwrap().display().to_string();
            let find = |start: &str| {
                let mut all = children().into_iter();
                all.find(|e| {
                    e.CurrentName()
                        .is_ok_and(|n| n.display().to_string().starts_with(start))
                })
            };
            let get = |start: &str| find(start).unwrap_or_else(|| panic!("no {start}"));

            let kind = root.CurrentControlType().unwrap();
            println!("{} ({})", name(&root), kind.0);
            assert_eq!(
                (name(&root).as_str(), kind),
                ("Task Control", UIA_WindowControlTypeId)
            );
            let all = children();
            for e in &all {
                let r = e.CurrentBoundingRectangle().unwrap();
                println!(
                    "  {} ({}) {r:?}",
                    name(e),
                    e.CurrentControlType().unwrap().0
                );
            }
            assert_eq!(
                all.len(),
                8 + 3 + 1 + 4,
                "each widget once, and nothing else"
            );
            let kinds = |kind| {
                let same = |e: &&IUIAutomationElement| e.CurrentControlType() == Ok(kind);
                all.iter().filter(same).count()
            };
            assert_eq!(kinds(UIA_TabItemControlTypeId), 3);
            assert_eq!(kinds(UIA_ListItemControlTypeId), 3);
            assert_eq!(name(&get("CPU,")), "CPU, 0%");
            let walker = uia.RawViewWalker().unwrap();
            let next = walker.GetNextSiblingElement(&get("CPU,")).unwrap();
            assert_eq!(name(&next), "Memory, 0%");
            let up = walker.GetParentElement(&next).unwrap();
            assert!(uia.CompareElements(&up, &root).unwrap().as_bool());
            let edit = get("Search");
            let value: IUIAutomationValuePattern =
                edit.GetCurrentPatternAs(UIA_ValuePatternId).unwrap();
            assert_eq!(value.CurrentValue().unwrap(), "micro");
            assert!(!get("Off").CurrentIsEnabled().unwrap().as_bool());

            let told = Arc::<std::sync::Mutex<Vec<String>>>::default();
            let handler = ComObject::new(Told(told.clone(), root.CurrentProcessId().unwrap()));
            let take = |what: &str| {
                std::thread::sleep(Duration::from_millis(500));
                let news = std::mem::take(&mut *told.lock().unwrap());
                println!("events for {what}: {news:?}");
                news
            };
            uia.AddFocusChangedEventHandler(
                None,
                &handler.to_interface::<IUIAutomationFocusChangedEventHandler>(),
            )
            .unwrap();
            uia.AddStructureChangedEventHandler(
                &root,
                TreeScope_Subtree,
                None,
                &handler.to_interface::<IUIAutomationStructureChangedEventHandler>(),
            )
            .unwrap();
            uia.AddAutomationEventHandler(
                UIA_SelectionItem_ElementSelectedEventId,
                &root,
                TreeScope_Subtree,
                None,
                &handler.to_interface::<IUIAutomationEventHandler>(),
            )
            .unwrap();
            uia.AddPropertyChangedEventHandlerNativeArray(
                &root,
                TreeScope_Subtree,
                None,
                &handler.to_interface::<IUIAutomationPropertyChangedEventHandler>(),
                &[UIA_NamePropertyId, UIA_ValueValuePropertyId],
            )
            .unwrap();
            let press: IUIAutomationInvokePattern = get("Pressed")
                .GetCurrentPatternAs(UIA_InvokePatternId)
                .unwrap();
            press.Invoke().unwrap();
            until("the button", || find("Pressed 1").is_some());
            ask("focus");
            take("the keyboard");
            ask("ticks");
            assert_eq!(name(&get("CPU,")), "CPU, 20%");
            assert_eq!(take("20 ticks"), Vec::<String>::new());
            let tab: IUIAutomationSelectionItemPattern = get("Memory")
                .GetCurrentPatternAs(UIA_SelectionItemPatternId)
                .unwrap();
            assert!(!tab.CurrentIsSelected().unwrap().as_bool());
            tab.Select().unwrap();
            until("the tab", || tab.CurrentIsSelected().unwrap().as_bool());
            let news = take("a tab");
            assert!(news.contains(&"selected Memory, 20%".to_string()));
            assert!(news.contains(&"focus Memory, 20%".to_string()));
            assert!(get("Memory").CurrentHasKeyboardFocus().unwrap().as_bool());

            ask("busy");
            let begun = Instant::now();
            println!(
                "{} while busy, after {:?}",
                name(&get("Memory")),
                begun.elapsed()
            );

            let cog: IUIAutomationExpandCollapsePattern = get("Settings")
                .GetCurrentPatternAs(UIA_ExpandCollapsePatternId)
                .unwrap();
            let state = cog.CurrentExpandCollapseState().unwrap();
            assert_eq!(state, ExpandCollapseState_Collapsed);
            cog.Expand().unwrap();
            until("the menu", || find("About").is_some());
            let rows = children();
            for e in &rows {
                let toggle =
                    e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId);
                let on = toggle.is_ok_and(|t| t.CurrentToggleState() == Ok(ToggleState_On));
                let mark = if on { ", checked" } else { "" };
                println!(
                    "  {}{mark} ({})",
                    name(e),
                    e.CurrentControlType().unwrap().0
                );
            }
            assert!(find("Pressed").is_none() && find("Close").is_none());
            println!("a tab behind the menu: {:?}", next.CurrentName());
            assert!(next.CurrentName().is_err());
            let news = take("the menu");
            assert!(news.iter().any(|n| n.starts_with("structure")));
            assert!(news.iter().any(|n| n.starts_with("focus ")));
            let about: IUIAutomationInvokePattern = get("About")
                .GetCurrentPatternAs(UIA_InvokePatternId)
                .unwrap();
            about.Invoke().unwrap();
            until("the card", || find("Version").is_some());
            let close: IUIAutomationInvokePattern = get("Close")
                .GetCurrentPatternAs(UIA_InvokePatternId)
                .unwrap();
            close.Invoke().unwrap();
            until("the tabs", || find("CPU").is_some());

            let held = children();
            ask("close");
            let begun = Instant::now();
            for e in held.iter().chain(&rows).chain(&all) {
                assert!(e.CurrentName().is_err());
            }
            assert!(press.Invoke().is_err() && tab.Select().is_err());
            println!("{:?} in {:?}", held[0].CurrentName(), begun.elapsed());
            assert!(begun.elapsed() < Duration::from_secs(5));
            let _ = uia.RemoveAllEventHandlers();
        }
    }
}
