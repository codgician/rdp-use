//! Native Windows read-only UI Automation (UIA) COM snapshot collector.
//!
//! Uses direct COM vtable bindings against `ole32.dll` + `oleaut32.dll` so
//! `rdp-use-companion.exe` keeps zero extra crate bloat and links only Windows system DLLs.
//! Strictly read-only: never invokes `SetFocus`, `Invoke`, `SetValue`, or any mutating pattern.

use std::{
    ffi::{c_int, c_void},
    ptr,
    time::{Duration, Instant},
};

use crate::sensing::{MAX_UIA_DEPTH, MAX_UIA_NODES, RawUiaElement, WindowBounds};

type Hresult = i32;
type Bool = c_int;
type Dword = u32;
type Ulong = u32;
type Bstr = *mut u16;
type Hwnd = *mut c_void;

const COINIT_MULTITHREADED: Dword = 0x0;
const CLSCTX_INPROC_SERVER: Dword = 0x1;
const RPC_E_CHANGED_MODE: Hresult = -2147417850; // 0x80010106
const UIA_VALUE_PATTERN_ID: i32 = 10002;
const MAX_UIA_WALK_VISITS: usize = 640;
const MAX_UIA_SNAPSHOT_BUDGET: Duration = Duration::from_millis(900);

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

// CLSID_CUIAutomation {ff48dba4-60ef-4201-aa87-54103eef594e}
const CLSID_CUI_AUTOMATION: Guid = Guid {
    data1: 0xff48_dba4,
    data2: 0x60ef,
    data3: 0x4201,
    data4: [0xaa, 0x87, 0x54, 0x10, 0x3e, 0xef, 0x59, 0x4e],
};

// IID_IUIAutomation {30cbe57d-d9d0-452a-ab13-7ac5ac4825ee}
const IID_IUI_AUTOMATION: Guid = Guid {
    data1: 0x30cb_e57d,
    data2: 0xd9d0,
    data3: 0x452a,
    data4: [0xab, 0x13, 0x7a, 0xc5, 0xac, 0x48, 0x25, 0xee],
};

// IID_IUIAutomationValuePattern {a94cd8b1-0844-4cd6-9d2d-640537ab39e9}
const IID_IUI_AUTOMATION_VALUE_PATTERN: Guid = Guid {
    data1: 0xa94c_d8b1,
    data2: 0x0844,
    data3: 0x4cd6,
    data4: [0x9d, 0x2d, 0x64, 0x05, 0x37, 0xab, 0x39, 0xe9],
};

#[repr(C)]
#[derive(Clone, Copy)]
struct WinRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(pv_reserved: *mut c_void, dw_coinit: Dword) -> Hresult;
    fn CoUninitialize();
    fn CoCreateInstance(
        rclsid: *const Guid,
        punk_outer: *mut c_void,
        dw_cls_context: Dword,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> Hresult;
}

#[link(name = "oleaut32")]
unsafe extern "system" {
    fn SysStringLen(bstr: Bstr) -> u32;
    fn SysFreeString(bstr: Bstr);
}

// --- COM Interface Vtable layouts (verified against MinGW uiautomationclient.h) ---

#[repr(C)]
struct IUnknownVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hresult,
    add_ref: unsafe extern "system" fn(*mut c_void) -> Ulong,
    release: unsafe extern "system" fn(*mut c_void) -> Ulong,
}

#[repr(C)]
struct IUIAutomation {
    vtbl: *const IUIAutomationVtbl,
}

#[repr(C)]
struct IUIAutomationVtbl {
    base: IUnknownVtbl,
    compare_elements: *const c_void,    // 3
    compare_runtime_ids: *const c_void, // 4
    get_root_element: *const c_void,    // 5
    element_from_handle: unsafe extern "system" fn(
        *mut IUIAutomation,
        Hwnd,
        *mut *mut IUIAutomationElement,
    ) -> Hresult, // 6
    element_from_point: *const c_void,  // 7
    get_focused_element:
        unsafe extern "system" fn(*mut IUIAutomation, *mut *mut IUIAutomationElement) -> Hresult, // 8
    get_root_element_build_cache: *const c_void,    // 9
    element_from_handle_build_cache: *const c_void, // 10
    element_from_point_build_cache: *const c_void,  // 11
    get_focused_element_build_cache: *const c_void, // 12
    create_tree_walker: *const c_void,              // 13
    get_control_view_walker:
        unsafe extern "system" fn(*mut IUIAutomation, *mut *mut IUIAutomationTreeWalker) -> Hresult, // 14
}

#[repr(C)]
struct IUIAutomationTreeWalker {
    vtbl: *const IUIAutomationTreeWalkerVtbl,
}

#[repr(C)]
struct IUIAutomationTreeWalkerVtbl {
    base: IUnknownVtbl,
    get_parent_element: *const c_void, // 3
    get_first_child_element: unsafe extern "system" fn(
        *mut IUIAutomationTreeWalker,
        *mut IUIAutomationElement,
        *mut *mut IUIAutomationElement,
    ) -> Hresult, // 4
    get_last_child_element: *const c_void, // 5
    get_next_sibling_element: unsafe extern "system" fn(
        *mut IUIAutomationTreeWalker,
        *mut IUIAutomationElement,
        *mut *mut IUIAutomationElement,
    ) -> Hresult, // 6
}

#[repr(C)]
struct IUIAutomationElement {
    vtbl: *const IUIAutomationElementVtbl,
}

#[repr(C)]
struct IUIAutomationElementVtbl {
    base: IUnknownVtbl,
    set_focus: *const c_void,                     // 3
    get_runtime_id: *const c_void,                // 4
    find_first: *const c_void,                    // 5
    find_all: *const c_void,                      // 6
    find_first_build_cache: *const c_void,        // 7
    find_all_build_cache: *const c_void,          // 8
    build_updated_cache: *const c_void,           // 9
    get_current_property_value: *const c_void,    // 10
    get_current_property_value_ex: *const c_void, // 11
    get_cached_property_value: *const c_void,     // 12
    get_cached_property_value_ex: *const c_void,  // 13
    get_current_pattern_as: unsafe extern "system" fn(
        *mut IUIAutomationElement,
        i32,
        *const Guid,
        *mut *mut c_void,
    ) -> Hresult, // 14
    get_cached_pattern_as: *const c_void,         // 15
    get_current_pattern: *const c_void,           // 16
    get_cached_pattern: *const c_void,            // 17
    get_cached_parent: *const c_void,             // 18
    get_cached_children: *const c_void,           // 19
    get_current_process_id: *const c_void,        // 20
    get_current_control_type:
        unsafe extern "system" fn(*mut IUIAutomationElement, *mut i32) -> Hresult, // 21
    get_current_localized_control_type: *const c_void, // 22
    get_current_name: unsafe extern "system" fn(*mut IUIAutomationElement, *mut Bstr) -> Hresult, // 23
    get_current_accelerator_key: *const c_void, // 24
    get_current_access_key: *const c_void,      // 25
    get_current_has_keyboard_focus:
        unsafe extern "system" fn(*mut IUIAutomationElement, *mut Bool) -> Hresult, // 26
    get_current_is_keyboard_focusable:
        unsafe extern "system" fn(*mut IUIAutomationElement, *mut Bool) -> Hresult, // 27
    get_current_is_enabled:
        unsafe extern "system" fn(*mut IUIAutomationElement, *mut Bool) -> Hresult, // 28
    get_current_automation_id:
        unsafe extern "system" fn(*mut IUIAutomationElement, *mut Bstr) -> Hresult, // 29
    get_current_class_name:
        unsafe extern "system" fn(*mut IUIAutomationElement, *mut Bstr) -> Hresult, // 30
    get_current_help_text: *const c_void,       // 31
    get_current_culture: *const c_void,         // 32
    get_current_is_control_element: *const c_void, // 33
    get_current_is_content_element: *const c_void, // 34
    get_current_is_password:
        unsafe extern "system" fn(*mut IUIAutomationElement, *mut Bool) -> Hresult, // 35
    get_current_native_window_handle: *const c_void, // 36
    get_current_item_type: *const c_void,       // 37
    get_current_is_offscreen:
        unsafe extern "system" fn(*mut IUIAutomationElement, *mut Bool) -> Hresult, // 38
    get_current_orientation: *const c_void,     // 39
    get_current_framework_id: *const c_void,    // 40
    get_current_is_required_for_form: *const c_void, // 41
    get_current_item_status: *const c_void,     // 42
    get_current_bounding_rectangle:
        unsafe extern "system" fn(*mut IUIAutomationElement, *mut WinRect) -> Hresult, // 43
}

#[repr(C)]
struct IUIAutomationValuePattern {
    vtbl: *const IUIAutomationValuePatternVtbl,
}

#[repr(C)]
struct IUIAutomationValuePatternVtbl {
    base: IUnknownVtbl,
    set_value: *const c_void, // 3 (never called — strictly read-only)
    get_current_value:
        unsafe extern "system" fn(*mut IUIAutomationValuePattern, *mut Bstr) -> Hresult, // 4
}

struct ComPtr<T>(*mut T);

impl<T> ComPtr<T> {
    fn from_raw(ptr: *mut T) -> Option<Self> {
        if ptr.is_null() { None } else { Some(Self(ptr)) }
    }

    fn as_ptr(&self) -> *mut T {
        self.0
    }
}

impl<T> Drop for ComPtr<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: every COM interface starts with a pointer to a vtable starting with IUnknownVtbl.
            unsafe {
                let vtbl = *(self.0 as *const *const IUnknownVtbl);
                ((*vtbl).release)(self.0.cast());
            }
        }
    }
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self, Hresult> {
        // SAFETY: standard COM thread initialization.
        let hr = unsafe { CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED) };
        if hr >= 0 {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(hr)
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: paired with successful CoInitializeEx on the same thread.
            unsafe { CoUninitialize() };
        }
    }
}

fn take_bstr(bstr: Bstr) -> String {
    if bstr.is_null() {
        return String::new();
    }
    // SAFETY: valid BSTR allocated by COM; freed before returning.
    let result = unsafe {
        let len = SysStringLen(bstr) as usize;
        let slice = std::slice::from_raw_parts(bstr, len);
        String::from_utf16_lossy(slice)
    };
    unsafe { SysFreeString(bstr) };
    result
}

pub struct UiaCaptureResult {
    pub elements: Vec<RawUiaElement>,
    pub focused: Option<RawUiaElement>,
    pub truncated: bool,
    pub access_error: Option<String>,
}

/// Walks the ControlView UI Automation tree rooted at `target_hwnd` (with hard depth,
/// node-count, and wall-clock bounds) and captures the currently focused UIA element.
pub(crate) fn capture_window_uia(target_hwnd: Hwnd) -> UiaCaptureResult {
    let _com = match ComGuard::init() {
        Ok(g) => g,
        Err(hr) => {
            return UiaCaptureResult {
                elements: Vec::new(),
                focused: None,
                truncated: false,
                access_error: Some(format!("CoInitializeEx failed (0x{:08x})", hr as u32)),
            };
        }
    };

    let mut raw_uia: *mut c_void = ptr::null_mut();
    // SAFETY: CoCreateInstance for standard CLSID_CUIAutomation / IID_IUIAutomation.
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_CUI_AUTOMATION,
            ptr::null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_IUI_AUTOMATION,
            &mut raw_uia,
        )
    };
    let Some(uia) = (hr >= 0)
        .then(|| ComPtr::from_raw(raw_uia.cast::<IUIAutomation>()))
        .flatten()
    else {
        return UiaCaptureResult {
            elements: Vec::new(),
            focused: None,
            truncated: false,
            access_error: Some(format!(
                "CoCreateInstance(CUIAutomation) failed (0x{:08x})",
                hr as u32
            )),
        };
    };

    let focused = read_focused_element(&uia);

    if target_hwnd.is_null() {
        return UiaCaptureResult {
            elements: Vec::new(),
            focused,
            truncated: false,
            access_error: Some("no target window handle available for UIA snapshot".to_owned()),
        };
    }

    let mut raw_root: *mut IUIAutomationElement = ptr::null_mut();
    // SAFETY: valid IUIAutomation COM pointer and target HWND.
    let root_hr = unsafe {
        ((*(*uia.as_ptr()).vtbl).element_from_handle)(uia.as_ptr(), target_hwnd, &mut raw_root)
    };
    let Some(root) = (root_hr >= 0).then(|| ComPtr::from_raw(raw_root)).flatten() else {
        return UiaCaptureResult {
            elements: Vec::new(),
            focused,
            truncated: false,
            access_error: Some(format!(
                "ElementFromHandle failed (0x{:08x}); window may be elevated, closed, or on a secure desktop",
                root_hr as u32
            )),
        };
    };

    let mut raw_walker: *mut IUIAutomationTreeWalker = ptr::null_mut();
    // SAFETY: valid IUIAutomation COM pointer.
    let walker_hr =
        unsafe { ((*(*uia.as_ptr()).vtbl).get_control_view_walker)(uia.as_ptr(), &mut raw_walker) };
    let Some(walker) = (walker_hr >= 0)
        .then(|| ComPtr::from_raw(raw_walker))
        .flatten()
    else {
        return UiaCaptureResult {
            elements: vec![read_element(&root, 0)],
            focused,
            truncated: true,
            access_error: Some(format!(
                "get_ControlViewWalker failed (0x{:08x})",
                walker_hr as u32
            )),
        };
    };

    let deadline = Instant::now() + MAX_UIA_SNAPSHOT_BUDGET;
    let mut elements = Vec::new();
    let mut visited = 0usize;
    let mut truncated = false;
    let mut stack: Vec<(ComPtr<IUIAutomationElement>, usize)> = vec![(root, 0)];

    while let Some((el, depth)) = stack.pop() {
        if Instant::now() >= deadline
            || visited >= MAX_UIA_WALK_VISITS
            || elements.len() >= MAX_UIA_NODES * 2
        {
            truncated = true;
            break;
        }
        visited += 1;
        elements.push(read_element(&el, depth));

        if depth >= MAX_UIA_DEPTH {
            // Probe whether this node actually has children so truncation is accurate.
            if first_child(&walker, &el).is_some() {
                truncated = true;
            }
            continue;
        }

        // Collect children in order, then push in reverse for pre-order DFS traversal.
        let mut children = Vec::new();
        let mut cur = first_child(&walker, &el);
        while let Some(child) = cur {
            if children.len() >= 128 || Instant::now() >= deadline {
                truncated = true;
                break;
            }
            let next = next_sibling(&walker, &child);
            children.push(child);
            cur = next;
        }
        for child in children.into_iter().rev() {
            stack.push((child, depth + 1));
        }
    }

    UiaCaptureResult {
        elements,
        focused,
        truncated,
        access_error: None,
    }
}

fn read_focused_element(uia: &ComPtr<IUIAutomation>) -> Option<RawUiaElement> {
    let mut raw: *mut IUIAutomationElement = ptr::null_mut();
    // SAFETY: valid IUIAutomation pointer.
    let hr = unsafe { ((*(*uia.as_ptr()).vtbl).get_focused_element)(uia.as_ptr(), &mut raw) };
    if hr < 0 {
        return None;
    }
    let el = ComPtr::from_raw(raw)?;
    Some(read_element(&el, 0))
}

fn first_child(
    walker: &ComPtr<IUIAutomationTreeWalker>,
    parent: &ComPtr<IUIAutomationElement>,
) -> Option<ComPtr<IUIAutomationElement>> {
    let mut raw: *mut IUIAutomationElement = ptr::null_mut();
    // SAFETY: valid walker and parent element COM pointers.
    let hr = unsafe {
        ((*(*walker.as_ptr()).vtbl).get_first_child_element)(
            walker.as_ptr(),
            parent.as_ptr(),
            &mut raw,
        )
    };
    if hr < 0 { None } else { ComPtr::from_raw(raw) }
}

fn next_sibling(
    walker: &ComPtr<IUIAutomationTreeWalker>,
    node: &ComPtr<IUIAutomationElement>,
) -> Option<ComPtr<IUIAutomationElement>> {
    let mut raw: *mut IUIAutomationElement = ptr::null_mut();
    // SAFETY: valid walker and node element COM pointers.
    let hr = unsafe {
        ((*(*walker.as_ptr()).vtbl).get_next_sibling_element)(
            walker.as_ptr(),
            node.as_ptr(),
            &mut raw,
        )
    };
    if hr < 0 { None } else { ComPtr::from_raw(raw) }
}

fn read_element(el: &ComPtr<IUIAutomationElement>, depth: usize) -> RawUiaElement {
    let ptr = el.as_ptr();
    // SAFETY: `ptr` is a live IUIAutomationElement COM pointer; each getter writes to a local slot.
    unsafe {
        let vtbl = &*(*ptr).vtbl;

        let mut control_type_id: i32 = 0;
        let _ = (vtbl.get_current_control_type)(ptr, &mut control_type_id);

        let mut name_bstr: Bstr = ptr::null_mut();
        let name = if (vtbl.get_current_name)(ptr, &mut name_bstr) >= 0 {
            take_bstr(name_bstr)
        } else {
            String::new()
        };

        let mut auto_bstr: Bstr = ptr::null_mut();
        let automation_id = if (vtbl.get_current_automation_id)(ptr, &mut auto_bstr) >= 0 {
            take_bstr(auto_bstr)
        } else {
            String::new()
        };

        let mut class_bstr: Bstr = ptr::null_mut();
        let class_name = if (vtbl.get_current_class_name)(ptr, &mut class_bstr) >= 0 {
            take_bstr(class_bstr)
        } else {
            String::new()
        };

        let mut enabled: Bool = 1;
        let _ = (vtbl.get_current_is_enabled)(ptr, &mut enabled);

        let mut offscreen: Bool = 0;
        let _ = (vtbl.get_current_is_offscreen)(ptr, &mut offscreen);

        let mut focusable: Bool = 0;
        let _ = (vtbl.get_current_is_keyboard_focusable)(ptr, &mut focusable);

        let mut focused: Bool = 0;
        let _ = (vtbl.get_current_has_keyboard_focus)(ptr, &mut focused);

        let mut is_password: Bool = 0;
        let _ = (vtbl.get_current_is_password)(ptr, &mut is_password);

        let mut rect = WinRect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let bounds = if (vtbl.get_current_bounding_rectangle)(ptr, &mut rect) >= 0
            && (rect.right > rect.left || rect.bottom > rect.top)
        {
            Some(WindowBounds {
                x: rect.left,
                y: rect.top,
                width: (rect.right - rect.left).max(0),
                height: (rect.bottom - rect.top).max(0),
            })
        } else {
            None
        };

        // Never query ValuePattern on password controls.
        let value = if is_password != 0 {
            None
        } else {
            read_value_pattern(ptr)
        };

        RawUiaElement {
            depth,
            control_type_id,
            name,
            automation_id,
            class_name,
            is_enabled: enabled != 0,
            is_offscreen: offscreen != 0,
            is_keyboard_focusable: focusable != 0,
            has_keyboard_focus: focused != 0,
            is_password: is_password != 0,
            value,
            bounds,
        }
    }
}

unsafe fn read_value_pattern(el: *mut IUIAutomationElement) -> Option<String> {
    let mut raw_pat: *mut c_void = ptr::null_mut();
    // SAFETY: caller holds a live IUIAutomationElement pointer.
    let hr = unsafe {
        ((*(*el).vtbl).get_current_pattern_as)(
            el,
            UIA_VALUE_PATTERN_ID,
            &IID_IUI_AUTOMATION_VALUE_PATTERN,
            &mut raw_pat,
        )
    };
    if hr < 0 {
        return None;
    }
    let pat = ComPtr::from_raw(raw_pat.cast::<IUIAutomationValuePattern>())?;
    let mut val_bstr: Bstr = ptr::null_mut();
    // SAFETY: live IUIAutomationValuePattern pointer.
    let vhr = unsafe { ((*(*pat.as_ptr()).vtbl).get_current_value)(pat.as_ptr(), &mut val_bstr) };
    if vhr < 0 {
        None
    } else {
        Some(take_bstr(val_bstr))
    }
}
