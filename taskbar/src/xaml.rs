//! The parts of Windows' XAML diagnostics (`xamlOM.h`) used here. They let us
//! find elements of a running XAML interface and change their properties.

#![allow(non_snake_case)]

use std::ffi::c_void;

use windows_core::{BSTR, HRESULT, IUnknown, IUnknown_Vtbl, PCWSTR, interface};

pub type Handle = u64;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ParentChildRelation {
    pub parent: Handle,
    pub child: Handle,
    pub index: u32,
}

/// Its strings belong to the caller.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VisualElement {
    pub handle: Handle,
    file: *const u16,
    line: u32,
    column: u32,
    chars: u32,
    hash: *const u16,
    pub kind: *const u16,
    pub name: *const u16,
    pub children: u32,
}

#[repr(C)]
pub struct PropertyChainValue {
    pub index: u32,
    pub kind: *const u16,
    pub declaring: *const u16,
    pub value_kind: *const u16,
    pub item_kind: *const u16,
    pub value: *const u16,
    pub overridden: i32,
    pub metadata: i64,
    pub name: *const u16,
    pub source: u32,
}

pub const ADD: i32 = 0;

#[interface("AA7A8931-80E4-4FEC-8F3B-553F87B4966E")]
pub unsafe trait IVisualTreeServiceCallback: IUnknown {
    fn OnVisualTreeChange(&self, relation: ParentChildRelation, element: VisualElement, change: i32) -> HRESULT;
}

#[interface("BAD9EB88-AE77-4397-B948-5FA2DB0A19EA")]
pub unsafe trait IVisualTreeServiceCallback2: IVisualTreeServiceCallback {
    fn OnElementStateChanged(&self, element: Handle, state: i32, context: PCWSTR) -> HRESULT;
}

// Methods that are not used keep their place in the table.
#[interface("A593B11A-D17F-48BB-8F66-83910731C8A5")]
pub unsafe trait IVisualTreeService: IUnknown {
    pub fn AdviseVisualTreeChange(&self, callback: *mut c_void) -> HRESULT;
    pub fn UnadviseVisualTreeChange(&self, callback: *mut c_void) -> HRESULT;
    fn GetEnums(&self, count: *mut u32, enums: *mut *mut c_void) -> HRESULT;
    pub fn CreateInstance(&self, kind: std::mem::ManuallyDrop<BSTR>, value: std::mem::ManuallyDrop<BSTR>, out: *mut Handle) -> HRESULT;
    pub fn GetPropertyValuesChain(&self, h: Handle, sources: *mut u32, source: *mut *mut c_void, values: *mut u32, value: *mut *mut PropertyChainValue) -> HRESULT;
    pub fn SetProperty(&self, element: Handle, value: Handle, property: u32) -> HRESULT;
    pub fn ClearProperty(&self, element: Handle, property: u32) -> HRESULT;
    fn GetCollectionCount(&self, h: Handle, n: *mut u32) -> HRESULT;
    fn GetCollectionElements(&self, h: Handle, start: u32, n: *mut u32, out: *mut *mut c_void) -> HRESULT;
    fn AddChild(&self, parent: Handle, child: Handle, index: u32) -> HRESULT;
    fn RemoveChild(&self, parent: Handle, index: u32) -> HRESULT;
    fn ClearChildren(&self, parent: Handle) -> HRESULT;
}

#[interface("18C9E2B6-3F43-4116-9F2B-FF935D7770D2")]
pub unsafe trait IXamlDiagnostics: IUnknown {
    fn GetDispatcher(&self, out: *mut *mut c_void) -> HRESULT;
    fn GetUiLayer(&self, out: *mut *mut c_void) -> HRESULT;
    pub fn GetApplication(&self, out: *mut *mut c_void) -> HRESULT;
    pub fn GetIInspectableFromHandle(&self, h: Handle, out: *mut *mut c_void) -> HRESULT;
    fn GetHandleFromIInspectable(&self, object: *mut c_void, out: *mut Handle) -> HRESULT;
    fn HitTest(&self, r: windows::Win32::Foundation::RECT, n: *mut u32, out: *mut *mut Handle) -> HRESULT;
    pub fn RegisterInstance(&self, object: *mut c_void, out: *mut Handle) -> HRESULT;
}

#[interface("130F5136-EC43-4F61-89C7-9801A36D2E95")]
pub unsafe trait IVisualTreeService2: IVisualTreeService {
    pub fn GetPropertyIndex(&self, element: Handle, name: PCWSTR, out: *mut u32) -> HRESULT;
    pub fn GetProperty(&self, element: Handle, property: u32, out: *mut Handle) -> HRESULT;
}
