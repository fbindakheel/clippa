//! Minimal UI Automation tree for the custom-drawn controls, so screen readers and keyboard tools
//! can name, read and activate them.
#![allow(non_upper_case_globals)]
use crate::host::{self, WM_INVOKE};
use crate::ui::{Node, Role};
use crate::win;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

pub fn get_object(h: HWND, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
    if l.0 as i32 != UiaRootObjectId {
        return None;
    }
    let p: IRawElementProviderSimple = Root { h: Wnd(h) }.into();
    // SAFETY: answering WM_GETOBJECT on the window's thread with a valid provider.
    Some(unsafe { UiaReturnRawElementProvider(h, w, l, &p) })
}

/// Window handles are plain identifiers, valid to pass between threads.
#[derive(Clone, Copy)]
struct Wnd(HWND);
// SAFETY: only used with functions that accept handles from any thread.
unsafe impl Send for Wnd {}
// SAFETY: as above; the value is immutable.
unsafe impl Sync for Wnd {}

fn gone<T>() -> Result<T> {
    Err(Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32)))
}
fn to_screen(h: HWND, n: &Node) -> UiaRect {
    let s = win::scale_of(h) as f64;
    let mut p = POINT::default();
    // SAFETY: tolerates a dead window.
    unsafe { _ = ClientToScreen(h, &mut p) };
    UiaRect {
        left: p.x as f64 + n.rect.x as f64 * s,
        top: p.y as f64 + n.rect.y as f64 * s,
        width: n.rect.w as f64 * s,
        height: n.rect.h as f64 * s,
    }
}

#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot)]
struct Root {
    h: Wnd,
}
#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IInvokeProvider, IToggleProvider, IValueProvider)]
struct Item {
    h: Wnd,
    id: u64,
}
impl Item {
    fn node(&self) -> Option<Node> {
        host::nodes().into_iter().find(|n| n.id == self.id)
    }
    fn sibling(&self, d: isize) -> Result<IRawElementProviderFragment> {
        let v = host::nodes();
        let i = v.iter().position(|n| n.id == self.id).map(|i| i as isize + d);
        match i.and_then(|i| usize::try_from(i).ok()).and_then(|i| v.get(i)) {
            Some(n) => Ok(Item { h: self.h, id: n.id }.into()),
            None => Err(Error::empty()),
        }
    }
    fn invoke(&self) -> Result<()> {
        // SAFETY: asynchronous, so the client is never blocked by what the control does.
        unsafe { PostMessageW(Some(self.h.0), WM_INVOKE, WPARAM(self.id as usize), LPARAM(0)) }
    }
}

impl IRawElementProviderSimple_Impl for Root_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }
    fn GetPatternProvider(&self, _: UIA_PATTERN_ID) -> Result<IUnknown> {
        Err(Error::empty())
    }
    fn GetPropertyValue(&self, _: UIA_PROPERTY_ID) -> Result<VARIANT> {
        Ok(VARIANT::default())
    }
    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        // SAFETY: h is our window.
        unsafe { UiaHostProviderFromHwnd(self.h.0) }
    }
}
impl IRawElementProviderFragment_Impl for Root_Impl {
    fn Navigate(&self, d: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let v = host::nodes();
        let n = match d {
            NavigateDirection_FirstChild => v.first(),
            NavigateDirection_LastChild => v.last(),
            _ => None,
        };
        n.map(|n| Item { h: self.h, id: n.id }.into()).ok_or_else(Error::empty)
    }
    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn BoundingRectangle(&self) -> Result<UiaRect> {
        Ok(UiaRect::default())
    }
    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }
    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(Root { h: self.h }.into())
    }
}
impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        host::nodes()
            .iter()
            .rev()
            .find(|n| {
                let r = to_screen(self.h.0, n);
                x >= r.left && y >= r.top && x < r.left + r.width && y < r.top + r.height
            })
            .map(|n| Item { h: self.h, id: n.id }.into())
            .ok_or_else(Error::empty)
    }
    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        host::nodes().iter().find(|n| n.focused).map(|n| Item { h: self.h, id: n.id }.into()).ok_or_else(Error::empty)
    }
}

impl IRawElementProviderSimple_Impl for Item_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }
    fn GetPatternProvider(&self, p: UIA_PATTERN_ID) -> Result<IUnknown> {
        let Some(n) = self.node() else { return gone() };
        let ok = match p {
            UIA_InvokePatternId => matches!(n.role, Role::Button | Role::Radio),
            UIA_TogglePatternId => n.role == Role::Toggle,
            UIA_ValuePatternId => matches!(n.role, Role::Edit | Role::Slider),
            _ => false,
        };
        if ok { Ok(self.to_interface()) } else { Err(Error::empty()) }
    }
    fn GetPropertyValue(&self, p: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let Some(n) = self.node() else { return gone() };
        Ok(match p {
            UIA_NamePropertyId => VARIANT::from(n.name.as_str()),
            UIA_ControlTypePropertyId => VARIANT::from(
                match n.role {
                    Role::Button => UIA_ButtonControlTypeId,
                    Role::Toggle => UIA_CheckBoxControlTypeId,
                    Role::Radio => UIA_RadioButtonControlTypeId,
                    Role::Slider => UIA_SliderControlTypeId,
                    Role::Edit => UIA_EditControlTypeId,
                    Role::Text => UIA_TextControlTypeId,
                }
                .0,
            ),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(n.role != Role::Text),
            UIA_HasKeyboardFocusPropertyId => VARIANT::from(n.focused),
            UIA_IsEnabledPropertyId | UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => {
                VARIANT::from(true)
            }
            UIA_AutomationIdPropertyId => VARIANT::from(format!("{:x}", n.id).as_str()),
            _ => VARIANT::default(),
        })
    }
    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        Err(Error::empty())
    }
}
impl IRawElementProviderFragment_Impl for Item_Impl {
    fn Navigate(&self, d: NavigateDirection) -> Result<IRawElementProviderFragment> {
        match d {
            NavigateDirection_Parent => Ok(Root { h: self.h }.into()),
            NavigateDirection_NextSibling => self.sibling(1),
            NavigateDirection_PreviousSibling => self.sibling(-1),
            _ => Err(Error::empty()),
        }
    }
    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        // SAFETY: a fresh three-element VT_I4 array, handed to the caller.
        unsafe {
            let a = SafeArrayCreateVector(VT_I4, 0, 3);
            for (i, v) in [UiaAppendRuntimeId as i32, self.id as i32, (self.id >> 32) as i32].iter().enumerate() {
                SafeArrayPutElement(a, &(i as i32), v as *const i32 as _)?;
            }
            Ok(a)
        }
    }
    fn BoundingRectangle(&self) -> Result<UiaRect> {
        self.node().map(|n| to_screen(self.h.0, &n)).map_or_else(gone, Ok)
    }
    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }
    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(Root { h: self.h }.into())
    }
}
impl IInvokeProvider_Impl for Item_Impl {
    fn Invoke(&self) -> Result<()> {
        self.invoke()
    }
}
impl IToggleProvider_Impl for Item_Impl {
    fn Toggle(&self) -> Result<()> {
        self.invoke()
    }
    fn ToggleState(&self) -> Result<ToggleState> {
        Ok(if self.node().is_some_and(|n| n.on) { ToggleState_On } else { ToggleState_Off })
    }
}
impl IValueProvider_Impl for Item_Impl {
    fn SetValue(&self, _: &PCWSTR) -> Result<()> {
        Err(Error::from_hresult(HRESULT(UIA_E_NOTSUPPORTED as i32)))
    }
    fn Value(&self) -> Result<BSTR> {
        Ok(BSTR::from(self.node().map(|n| n.value).unwrap_or_default()))
    }
    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok(true.into())
    }
}
