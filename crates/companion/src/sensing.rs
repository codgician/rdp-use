//! Platform-independent window descriptor filtering, UIA snapshot shaping,
//! password suppression, and desktop/IME state helpers shared between the Windows
//! sensing backend and cross-platform contract tests.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const MAX_WINDOW_LIST_COUNT: usize = 64;
pub const MAX_WINDOW_LIST_WAIT_MS: u32 = 10_000;
pub const MAX_UIA_NODES: usize = 160;
pub const MAX_UIA_DEPTH: usize = 12;
pub const MAX_UIA_VALUE_CHARS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawWindowEntry {
    pub window_ref: String,
    pub hwnd: String,
    pub title: String,
    pub pid: u32,
    pub process_name: String,
    pub visible: bool,
    pub foreground: bool,
    pub bounds: Option<WindowBounds>,
}

/// Filters and bounds a window list snapshot per `desktop-windows-uia-and-clipboard`.
pub fn filter_window_entries(
    entries: Vec<RawWindowEntry>,
    title_contains: Option<&str>,
    process_name: Option<&str>,
    limit: usize,
) -> (Vec<RawWindowEntry>, bool) {
    let title_needle = title_contains
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let proc_needle = process_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_process_name);

    let cap = limit.clamp(1, MAX_WINDOW_LIST_COUNT);
    let mut matched = Vec::new();
    let mut truncated = false;

    for entry in entries {
        if let Some(needle) = &title_needle
            && !entry.title.to_lowercase().contains(needle)
        {
            continue;
        }
        if let Some(needle) = &proc_needle {
            let candidate = normalize_process_name(&entry.process_name);
            if candidate != *needle && !candidate.contains(needle) {
                continue;
            }
        }
        if matched.len() >= cap {
            truncated = true;
            break;
        }
        matched.push(entry);
    }

    (matched, truncated)
}

fn normalize_process_name(name: &str) -> String {
    let base = name
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(name)
        .trim()
        .to_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base).to_owned()
}

/// Classifies the Windows input desktop name reported by `OpenInputDesktop` /
/// `GetUserObjectInformationW(UOI_NAME)`.
pub fn classify_desktop_state(desktop_name: Option<&str>, access_denied: bool) -> &'static str {
    if access_denied {
        return "secure_desktop";
    }
    match desktop_name.map(str::trim) {
        Some(name) if name.eq_ignore_ascii_case("Default") => "interactive",
        Some(name) if name.eq_ignore_ascii_case("Winlogon") => "secure_desktop",
        Some(name) if name.eq_ignore_ascii_case("Screen-saver") => "screensaver",
        Some(name) if !name.is_empty() => "other",
        _ => "unavailable",
    }
}

/// Decodes a Windows `HKL` (keyboard layout handle) into its language identifier
/// (`0x0409`, `0x0804`, etc.) and compact BCP-47 tag for common layouts.
pub fn describe_keyboard_layout(hkl: usize) -> Value {
    let lang_id = (hkl & 0xFFFF) as u16;
    let layout_id = ((hkl >> 16) & 0xFFFF) as u16;
    let tag = match lang_id {
        0x0409 => Some("en-US"),
        0x0809 => Some("en-GB"),
        0x0804 => Some("zh-CN"),
        0x0404 => Some("zh-TW"),
        0x0411 => Some("ja-JP"),
        0x0412 => Some("ko-KR"),
        0x0407 => Some("de-DE"),
        0x040C => Some("fr-FR"),
        0x0C0A | 0x040A => Some("es-ES"),
        _ => None,
    };
    json!({
        "hkl": format!("0x{hkl:08x}"),
        "languageId": format!("0x{lang_id:04x}"),
        "layoutId": format!("0x{layout_id:04x}"),
        "languageTag": tag,
    })
}

/// Decodes Win32 IME open/conversion flags into explicit fields so callers can tell
/// whether an East Asian IME is actively converting input before typing ASCII/shortcuts.
pub fn describe_ime_state(open: Option<bool>, conversion_mode: Option<u32>) -> Value {
    const IME_CMODE_NATIVE: u32 = 0x0001;
    const IME_CMODE_KATAKANA: u32 = 0x0002;
    const IME_CMODE_FULLSHAPE: u32 = 0x0008;
    let native = conversion_mode.map(|m| (m & IME_CMODE_NATIVE) != 0);
    let full_shape = conversion_mode.map(|m| (m & IME_CMODE_FULLSHAPE) != 0);
    let katakana = conversion_mode.map(|m| (m & IME_CMODE_KATAKANA) != 0);
    let mode = match (open, native) {
        (Some(false), _) => "closed",
        (Some(true), Some(true)) => "native",
        (Some(true), Some(false)) => "alphanumeric",
        (Some(true), None) => "open",
        (None, _) => "unknown",
    };
    json!({
        "open": open,
        "mode": mode,
        "native": native,
        "fullShape": full_shape,
        "katakana": katakana,
        "conversionMode": conversion_mode.map(|m| format!("0x{m:x}")),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawUiaElement {
    pub depth: usize,
    pub control_type_id: i32,
    pub name: String,
    pub automation_id: String,
    pub class_name: String,
    pub is_enabled: bool,
    pub is_offscreen: bool,
    pub is_keyboard_focusable: bool,
    pub has_keyboard_focus: bool,
    pub is_password: bool,
    pub value: Option<String>,
    pub bounds: Option<WindowBounds>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiaSnapshotOptions {
    pub query: Option<String>,
    pub interactive_only: bool,
    pub compact: bool,
    pub max_nodes: usize,
}

impl Default for UiaSnapshotOptions {
    fn default() -> Self {
        Self {
            query: None,
            interactive_only: false,
            compact: false,
            max_nodes: MAX_UIA_NODES,
        }
    }
}

/// Maps Windows `UIA_*ControlTypeId` integers to stable semantic names.
pub fn control_type_name(control_type_id: i32) -> &'static str {
    match control_type_id {
        50000 => "Button",
        50001 => "Calendar",
        50002 => "CheckBox",
        50003 => "ComboBox",
        50004 => "Edit",
        50005 => "Hyperlink",
        50006 => "Image",
        50007 => "ListItem",
        50008 => "List",
        50009 => "Menu",
        50010 => "MenuBar",
        50011 => "MenuItem",
        50012 => "ProgressBar",
        50013 => "RadioButton",
        50014 => "ScrollBar",
        50015 => "Slider",
        50016 => "Spinner",
        50017 => "StatusBar",
        50018 => "Tab",
        50019 => "TabItem",
        50020 => "Text",
        50021 => "ToolBar",
        50022 => "ToolTip",
        50023 => "Tree",
        50024 => "TreeItem",
        50025 => "Custom",
        50026 => "Group",
        50027 => "Thumb",
        50028 => "DataGrid",
        50029 => "DataItem",
        50030 => "Document",
        50031 => "SplitButton",
        50032 => "Window",
        50033 => "Pane",
        50034 => "Header",
        50035 => "HeaderItem",
        50036 => "Table",
        50037 => "TitleBar",
        50038 => "Separator",
        50039 => "SemanticZoom",
        50040 => "AppBar",
        _ => "Unknown",
    }
}

pub fn is_interactive_control_type(control_type_id: i32) -> bool {
    matches!(
        control_type_id,
        50000 // Button
        | 50002 // CheckBox
        | 50003 // ComboBox
        | 50004 // Edit
        | 50005 // Hyperlink
        | 50007 // ListItem
        | 50011 // MenuItem
        | 50013 // RadioButton
        | 50015 // Slider
        | 50016 // Spinner
        | 50019 // TabItem
        | 50024 // TreeItem
        | 50029 // DataItem
        | 50030 // Document
        | 50031 // SplitButton
    )
}

/// Applies `query`, `interactiveOnly`, `compact`, `max_nodes`, and mandatory password
/// value suppression per `desktop-windows-uia-and-clipboard`.
///
/// Returned `index` values are read-only snapshot-local numbers and cannot be used as selectors.
pub fn shape_uia_snapshot(
    raw: Vec<RawUiaElement>,
    options: &UiaSnapshotOptions,
    walk_truncated: bool,
) -> (Vec<Value>, bool) {
    let needle = options
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let max_nodes = options.max_nodes.clamp(1, MAX_UIA_NODES);

    let mut nodes = Vec::new();
    let mut truncated = walk_truncated;

    for el in raw {
        let control_type = control_type_name(el.control_type_id);
        let interactive = el.is_keyboard_focusable
            || el.has_keyboard_focus
            || is_interactive_control_type(el.control_type_id);

        if options.interactive_only && !interactive {
            continue;
        }

        // Password values MUST be suppressed unconditionally — even before query matching
        // so query probes cannot leak password characters by match/non-match oracle.
        let safe_value = if el.is_password {
            None
        } else {
            el.value
                .as_deref()
                .map(|v| truncate_chars(v, MAX_UIA_VALUE_CHARS))
        };

        if let Some(q) = &needle {
            let matches_text = el.name.to_lowercase().contains(q)
                || el.automation_id.to_lowercase().contains(q)
                || el.class_name.to_lowercase().contains(q)
                || control_type.to_lowercase().contains(q)
                || safe_value
                    .as_deref()
                    .is_some_and(|v| v.to_lowercase().contains(q));
            if !matches_text {
                continue;
            }
        }

        if nodes.len() >= max_nodes {
            truncated = true;
            break;
        }

        let index = nodes.len();
        let node = if options.compact {
            let mut obj = serde_json::Map::new();
            obj.insert("index".to_owned(), json!(index));
            obj.insert("depth".to_owned(), json!(el.depth));
            obj.insert("controlType".to_owned(), json!(control_type));
            if !el.name.is_empty() {
                obj.insert(
                    "name".to_owned(),
                    json!(truncate_chars(&el.name, MAX_UIA_VALUE_CHARS)),
                );
            }
            if !el.automation_id.is_empty() {
                obj.insert("automationId".to_owned(), json!(el.automation_id));
            }
            if el.has_keyboard_focus {
                obj.insert("focused".to_owned(), json!(true));
            }
            if !el.is_enabled {
                obj.insert("enabled".to_owned(), json!(false));
            }
            if el.is_password {
                obj.insert("isPassword".to_owned(), json!(true));
                obj.insert("valueSuppressed".to_owned(), json!(true));
            } else if let Some(val) = safe_value.filter(|v| !v.is_empty()) {
                obj.insert("value".to_owned(), json!(val));
            }
            if let Some(bounds) = el.bounds {
                obj.insert("bounds".to_owned(), json!(bounds));
            }
            Value::Object(obj)
        } else {
            json!({
                "index": index,
                "depth": el.depth,
                "controlType": control_type,
                "name": truncate_chars(&el.name, MAX_UIA_VALUE_CHARS),
                "automationId": el.automation_id,
                "className": el.class_name,
                "enabled": el.is_enabled,
                "offscreen": el.is_offscreen,
                "focusable": el.is_keyboard_focusable,
                "focused": el.has_keyboard_focus,
                "isPassword": el.is_password,
                "valueSuppressed": el.is_password,
                "value": safe_value,
                "bounds": el.bounds,
            })
        };
        nodes.push(node);
    }

    (nodes, truncated)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}
