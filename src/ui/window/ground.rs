//! The glass under the window: the desktop, blurred and with more color, drawn by Windows itself.
//!
//! The compositor puts one picture under everything we draw: what is behind the window, blurred
//! (`HostBackdropBrush`), made stronger in color, and held below or above a gray (see
//! `theme::recipe`). It needs no graphics device of ours, and draws no frame of ours when what is
//! behind the window changes.
//!
//! That picture lies over the window's own pixels but under its child windows. So what we draw goes
//! into one layered child window as large as the window, which lets the mouse through and never has
//! the focus: see `Gfx::layered`.
//!
//! The recipe and the effect node are ported from the glass of Smooth, MIT: Copyright (c) 2026
//! Smooth contributors, see assets/motion/LICENSE.txt.

use std::cell::RefCell;

use windows::core::{h, implement, w, Interface, Result, BOOL, GUID, HSTRING, PCWSTR};
use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectSource_Impl, IGraphicsEffect_Impl,
};
use windows::System::DispatcherQueueController;
use windows::Win32::Foundation::{E_INVALIDARG, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_BEZIER_SEGMENT;
use windows::Win32::Graphics::Direct2D::{CLSID_D2D1Blend, CLSID_D2D1Saturation};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_HOSTBACKDROPBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl, GRAPHICS_EFFECT_PROPERTY_MAPPING,
};
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionBrush, CompositionEffectSourceParameter, Compositor, SpriteVisual,
};

use crate::ui::{theme, uia};

/// Exists only while the window is open and glass. Dropping it leaves nothing in the window.
pub struct Ground {
    /// The layered window to draw into.
    pub layer: HWND,
    sheet: SpriteVisual,
    target: DesktopWindowTarget,
    compositor: Compositor,
}

thread_local! {
    /// The compositor needs a queue on its thread. One thread can have one, and to end it takes a
    /// while, so it stays; it is a small hidden window without a timer.
    static QUEUE: RefCell<Option<DispatcherQueueController>> = const { RefCell::new(None) };
}

impl Ground {
    /// Fails where Windows cannot do it, before Windows 11. Then the window has to be solid.
    ///
    /// The calls send messages to the window.
    pub fn new(hwnd: HWND, dark: bool) -> Result<Ground> {
        let on = BOOL(1);
        // SAFETY: plain calls with pointers to locals that outlive them.
        let (compositor, target) = unsafe {
            let value = (&raw const on).cast();
            DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, value, 4)?;
            QUEUE.with_borrow_mut(|queue| -> Result<()> {
                if queue.is_none() {
                    *queue = Some(CreateDispatcherQueueController(DispatcherQueueOptions {
                        dwSize: size_of::<DispatcherQueueOptions>() as u32,
                        threadType: DQTYPE_THREAD_CURRENT,
                        apartmentType: DQTAT_COM_NONE,
                    })?);
                }
                Ok(())
            })?;
            let compositor = Compositor::new()?;
            let desktop = compositor.cast::<ICompositorDesktopInterop>()?;
            let target = desktop.CreateDesktopWindowTarget(hwnd, false)?;
            (compositor, target)
        };
        let sheet = compositor.CreateSpriteVisual()?;
        // As large as the window, whatever its size.
        let mut whole = D2D1_BEZIER_SEGMENT::default().point1;
        (whole.x, whole.y) = (1.0, 1.0);
        sheet.SetRelativeSizeAdjustment(whole)?;
        target.SetRoot(&sheet)?;
        // From here on `Drop` takes away what is there.
        let mut ground = Ground {
            layer: HWND::default(),
            sheet,
            target,
            compositor,
        };
        ground.set_dark(dark)?;
        ground.layer = layer(hwnd)?;
        Ok(ground)
    }

    /// Takes over the recipe of the theme.
    pub fn set_dark(&self, dark: bool) -> Result<()> {
        let behind = self.compositor.CreateHostBackdropBrush()?;
        self.sheet.SetBrush(&self.brush(&behind.cast()?, dark)?)
    }

    /// Puts a color, red first, in place of the desktop.
    #[cfg(test)]
    pub fn set_behind(&self, [r, g, b]: [u8; 3], dark: bool) {
        let color = windows::UI::Color {
            A: 255,
            R: r,
            G: g,
            B: b,
        };
        let color = self.compositor.CreateColorBrushWithColor(color).unwrap();
        let brush = self.brush(&color.cast().unwrap(), dark).unwrap();
        self.sheet.SetBrush(&brush).unwrap();
    }

    /// `behind` as glass lets it through.
    fn brush(&self, behind: &CompositionBrush, dark: bool) -> Result<CompositionBrush> {
        const DARKEN: u32 = 2;
        const LIGHTEN: u32 = 3;
        let (more, limit) = theme::recipe(dark);
        let from = CompositionEffectSourceParameter::Create(h!("behind"))?;
        let gray = CompositionEffectSourceParameter::Create(h!("limit"))?;
        let strong = Node::Saturation(more, from);
        let mode = if dark { DARKEN } else { LIGHTEN };
        let held: IGraphicsEffect = Effect(Node::Blend(mode, Box::new(strong), gray)).into();
        let brush = self.compositor.CreateEffectFactory(&held)?.CreateBrush()?;
        let gray = windows::UI::Color {
            A: 255,
            R: limit,
            G: limit,
            B: limit,
        };
        let gray = self.compositor.CreateColorBrushWithColor(gray)?;
        brush.SetSourceParameter(h!("behind"), behind)?;
        brush.SetSourceParameter(h!("limit"), &gray)?;
        brush.cast()
    }
}

impl Drop for Ground {
    fn drop(&mut self) {
        // SAFETY: the child window was made by `layer`; without one the call does nothing.
        let _ = unsafe { DestroyWindow(self.layer) };
        let _ = self.target.Close();
        let _ = self.compositor.Close();
    }
}

/// A step of the effect. The compositor only needs to be told which Direct2D effect it is, what its
/// numbers are and what it is applied to.
#[derive(Clone)]
enum Node {
    Saturation(f32, CompositionEffectSourceParameter),
    /// Its mode, and what is put together.
    Blend(u32, Box<Node>, CompositionEffectSourceParameter),
}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct Effect(Node);

impl IGraphicsEffect_Impl for Effect_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(HSTRING::new())
    }

    fn SetName(&self, _: &HSTRING) -> Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectSource_Impl for Effect_Impl {}

impl IGraphicsEffectD2D1Interop_Impl for Effect_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(match self.0 {
            Node::Saturation(..) => CLSID_D2D1Saturation,
            Node::Blend(..) => CLSID_D2D1Blend,
        })
    }

    fn GetNamedPropertyMapping(
        &self,
        _: &PCWSTR,
        _: *mut u32,
        _: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        Err(E_INVALIDARG.into())
    }

    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(1)
    }

    fn GetProperty(&self, _: u32) -> Result<IPropertyValue> {
        match self.0 {
            Node::Saturation(more, _) => PropertyValue::CreateSingle(more)?.cast(),
            Node::Blend(mode, ..) => PropertyValue::CreateUInt32(mode)?.cast(),
        }
    }

    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        match (&self.0, index) {
            (Node::Saturation(_, of), 0) => of.cast(),
            (Node::Blend(_, of, _), 0) => Ok(Effect(of.as_ref().clone()).into()),
            (Node::Blend(_, _, with), 1) => with.cast(),
            _ => Err(E_INVALIDARG.into()),
        }
    }

    fn GetSourceCount(&self) -> Result<u32> {
        Ok(match self.0 {
            Node::Saturation(..) => 1,
            Node::Blend(..) => 2,
        })
    }
}

/// Makes the window that `Gfx::layered` draws into. It has no size until the first frame.
///
/// A layered child window needs a program whose manifest names Windows 10: see `build.rs`.
fn layer(parent: HWND) -> Result<HWND> {
    // SAFETY: plain calls with static strings; registering twice only fails.
    unsafe {
        let module = GetModuleHandleW(None)?;
        let class = w!("TaskControl.Layer");
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(layer_proc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        });
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOPARENTNOTIFY,
            class,
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            Some(module.into()),
            None,
        )
    }
}

/// The window below it, its parent, gets the mouse. Its pixels come with `UpdateLayeredWindow`.
unsafe extern "system" fn layer_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_GETOBJECT => {
            let default = || DefWindowProcW(hwnd, msg, wp, lp);
            uia::hide(hwnd, wp, lp).unwrap_or_else(default)
        }
        // SAFETY: forwards the arguments the system gave.
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
