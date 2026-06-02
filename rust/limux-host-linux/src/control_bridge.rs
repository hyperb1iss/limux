//! Bridge the limux control socket onto the GTK host state.

use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use gtk::glib;
use gtk4 as gtk;
use limux_control::auth::{self, SocketControlMode};
use limux_control::request_io::{self, read_request_frame};
use limux_control::socket_path::{bind_listener, resolve_socket_path, SocketMode};
use limux_protocol::{parse_v1_command_envelope, V2Request, V2Response};
use serde_json::{json, Map, Value};

const METHODS: &[&str] = &[
    "system.ping",
    "system.identify",
    "system.capabilities",
    "workspace.current",
    "workspace.list",
    "workspace.create",
    "workspace.select",
    "workspace.rename",
    "workspace.close",
    "pane.list",
    "pane.surfaces",
    "pane.create",
    "surface.list",
    "surface.health",
    "surface.read_text",
    "surface.send_text",
    "surface.send_key",
    "terminal.list",
    "terminal.open",
    "terminal.read",
    "terminal.snapshot",
    "terminal.send_text",
    "terminal.send_key",
    "terminal.send_mouse",
    "terminal.send_scroll",
    "terminal.resize",
    "terminal.focus",
    "terminal.close",
    "terminal.screenshot",
    "notification.create",
];

const PARSE_ERROR_CODE: i64 = -32700;
const INVALID_PARAMS_CODE: i64 = -32602;
const UNKNOWN_METHOD_CODE: i64 = -32601;
const INTERNAL_ERROR_CODE: i64 = -32603;
const NOT_FOUND_CODE: i64 = -32004;
const CONFLICT_CODE: i64 = -32009;

type BridgeResult = Result<Value, BridgeError>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkspaceTarget {
    Active,
    Handle(String),
    Name(String),
    Index(usize),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PaneCreateDirection {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PaneCreateType {
    Terminal,
    Browser,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalScreen {
    Active,
    Scrollback,
    All,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadSurfaceTextRequest {
    pub target: WorkspaceTarget,
    pub surface_hint: Option<String>,
    pub screen: TerminalScreen,
    pub lines: Option<u64>,
    pub strip_trailing_blank_lines: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalOpenPlacement {
    Tab,
    Split(PaneCreateDirection),
    Workspace,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalOpenRequest {
    pub target: WorkspaceTarget,
    pub source_pane_id: Option<String>,
    pub source_surface_id: Option<String>,
    pub placement: TerminalOpenPlacement,
    pub cwd: Option<String>,
    pub command: Option<String>,
    pub title: Option<String>,
    pub focus: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalKeyAction {
    Press,
    Release,
    PressRelease,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SendKeyRequest {
    pub target: WorkspaceTarget,
    pub surface_hint: Option<String>,
    pub key: String,
    pub mods: Vec<String>,
    pub action: TerminalKeyAction,
    pub standard_key: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalSnapshotFormat {
    Text,
    Summary,
    Cells,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalSnapshotRequest {
    pub target: WorkspaceTarget,
    pub surface_hint: Option<String>,
    pub format: TerminalSnapshotFormat,
    pub screen: TerminalScreen,
    pub include_attrs: bool,
    pub include_cursor: bool,
    pub include_selection: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalMouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalMouseAction {
    Press,
    Release,
    Click,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TerminalMouseRequest {
    pub target: WorkspaceTarget,
    pub surface_hint: Option<String>,
    pub row: Option<u64>,
    pub col: Option<u64>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub button: TerminalMouseButton,
    pub action: TerminalMouseAction,
    pub mods: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TerminalScrollRequest {
    pub target: WorkspaceTarget,
    pub surface_hint: Option<String>,
    pub x: f64,
    pub y: f64,
    pub unit: String,
    pub mods: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalResizeRequest {
    pub target: WorkspaceTarget,
    pub surface_hint: Option<String>,
    pub rows: u64,
    pub cols: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalFocusRequest {
    pub target: WorkspaceTarget,
    pub surface_hint: Option<String>,
    pub raise_window: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalCloseRequest {
    pub target: WorkspaceTarget,
    pub surface_hint: Option<String>,
    pub force: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalScreenshotRequest {
    pub target: WorkspaceTarget,
    pub surface_hint: Option<String>,
    pub path: String,
    pub region: String,
    pub include_chrome: bool,
}

/// Parser-level contract for the live-GTK `pane.create` route.
///
/// Request fields accepted by the bridge:
/// - `workspace_id`/`id`, `name`, or `index` target the workspace. Raw
///   handles and `workspace:<id>` refs are accepted and preserved for the GTK
///   layer to resolve.
/// - `surface_id` and `pane_id` identify the source pane. Raw handles and
///   `surface:<id>`/`pane:<id>` refs are accepted. Later GTK work resolves
///   precedence as explicit surface, explicit pane, then safe workspace-local
///   fallback.
/// - `direction` is one of `left|right|up|down`, defaulting to `right`.
/// - `type` is one of `terminal|browser`, defaulting to `terminal`.
/// - `command` is a terminal-only host extension: the host injects it into the
///   newly-created surface after creation. The standalone core dispatcher may
///   accept the field for compatibility but does not launch a process.
///
/// This delivery only implements live-GTK terminal panes. Browser pane support
/// remains a follow-up, so `type=browser` and `url` fail at parse time before
/// any GTK work is scheduled. Responses must keep the existing core/CLI field
/// names: `pane_id`, `pane_ref`, `surface_id`, and `surface_ref`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreatePaneRequest {
    pub target: WorkspaceTarget,
    pub source_pane_id: Option<String>,
    pub source_surface_id: Option<String>,
    pub direction: PaneCreateDirection,
    pub pane_type: PaneCreateType,
    pub command: Option<String>,
}

#[derive(Debug)]
pub enum ControlCommand {
    Identify {
        caller: Option<Value>,
        reply: mpsc::Sender<BridgeResult>,
    },
    CurrentWorkspace {
        reply: mpsc::Sender<BridgeResult>,
    },
    ListWorkspaces {
        reply: mpsc::Sender<BridgeResult>,
    },
    ListPanes {
        target: WorkspaceTarget,
        reply: mpsc::Sender<BridgeResult>,
    },
    ListPaneSurfaces {
        target: WorkspaceTarget,
        pane_id: Option<String>,
        reply: mpsc::Sender<BridgeResult>,
    },
    CreatePane {
        request: CreatePaneRequest,
        reply: mpsc::Sender<BridgeResult>,
    },
    ListSurfaces {
        target: WorkspaceTarget,
        reply: mpsc::Sender<BridgeResult>,
    },
    SurfaceHealth {
        target: WorkspaceTarget,
        surface_hint: Option<String>,
        reply: mpsc::Sender<BridgeResult>,
    },
    ReadSurfaceText {
        request: ReadSurfaceTextRequest,
        reply: mpsc::Sender<BridgeResult>,
    },
    OpenTerminal {
        request: TerminalOpenRequest,
        reply: mpsc::Sender<BridgeResult>,
    },
    SnapshotTerminal {
        request: TerminalSnapshotRequest,
        reply: mpsc::Sender<BridgeResult>,
    },
    SendMouse {
        request: TerminalMouseRequest,
        reply: mpsc::Sender<BridgeResult>,
    },
    SendScroll {
        request: TerminalScrollRequest,
        reply: mpsc::Sender<BridgeResult>,
    },
    ResizeTerminal {
        request: TerminalResizeRequest,
        reply: mpsc::Sender<BridgeResult>,
    },
    FocusTerminal {
        request: TerminalFocusRequest,
        reply: mpsc::Sender<BridgeResult>,
    },
    CloseTerminal {
        request: TerminalCloseRequest,
        reply: mpsc::Sender<BridgeResult>,
    },
    ScreenshotTerminal {
        request: TerminalScreenshotRequest,
        reply: mpsc::Sender<BridgeResult>,
    },
    CreateWorkspace {
        name: Option<String>,
        cwd: Option<String>,
        command: Option<String>,
        reply: mpsc::Sender<BridgeResult>,
    },
    SelectWorkspace {
        target: WorkspaceTarget,
        reply: mpsc::Sender<BridgeResult>,
    },
    RenameWorkspace {
        target: WorkspaceTarget,
        title: String,
        reply: mpsc::Sender<BridgeResult>,
    },
    CloseWorkspace {
        target: WorkspaceTarget,
        reply: mpsc::Sender<BridgeResult>,
    },
    SendText {
        target: WorkspaceTarget,
        surface_hint: Option<String>,
        text: String,
        reply: mpsc::Sender<BridgeResult>,
    },
    SendKey {
        request: SendKeyRequest,
        reply: mpsc::Sender<BridgeResult>,
    },
    /// Post a desktop-style notification into the sidebar + toast overlay.
    /// `target` chooses the workspace to flag as unread; if not provided,
    /// the currently-active workspace is used.
    CreateNotification {
        target: WorkspaceTarget,
        title: String,
        subtitle: String,
        body: String,
        reply: mpsc::Sender<BridgeResult>,
    },
}

impl ControlCommand {
    pub fn respond(self, result: BridgeResult) {
        match self {
            Self::Identify { reply, .. }
            | Self::CurrentWorkspace { reply }
            | Self::ListWorkspaces { reply }
            | Self::ListPanes { reply, .. }
            | Self::ListPaneSurfaces { reply, .. }
            | Self::CreatePane { reply, .. }
            | Self::ListSurfaces { reply, .. }
            | Self::SurfaceHealth { reply, .. }
            | Self::ReadSurfaceText { reply, .. }
            | Self::OpenTerminal { reply, .. }
            | Self::SnapshotTerminal { reply, .. }
            | Self::SendMouse { reply, .. }
            | Self::SendScroll { reply, .. }
            | Self::ResizeTerminal { reply, .. }
            | Self::FocusTerminal { reply, .. }
            | Self::CloseTerminal { reply, .. }
            | Self::ScreenshotTerminal { reply, .. }
            | Self::CreateWorkspace { reply, .. }
            | Self::SelectWorkspace { reply, .. }
            | Self::RenameWorkspace { reply, .. }
            | Self::CloseWorkspace { reply, .. }
            | Self::SendText { reply, .. }
            | Self::SendKey { reply, .. }
            | Self::CreateNotification { reply, .. } => {
                let _ = reply.send(result);
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BridgeError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl BridgeError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS_CODE, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(NOT_FOUND_CODE, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(CONFLICT_CODE, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(INTERNAL_ERROR_CODE, message)
    }
}

fn parse_request(input: &str) -> Result<V2Request, BridgeError> {
    if let Ok(request) = serde_json::from_str::<V2Request>(input) {
        return Ok(request);
    }

    match parse_v1_command_envelope(input) {
        Ok(v1) => Ok(v1.into_v2_request(None)),
        Err(error) => Err(BridgeError::new(
            PARSE_ERROR_CODE,
            format!("invalid request payload: {error}"),
        )
        .with_data(json!({ "raw": input }))),
    }
}

fn params_object(params: &Value) -> Result<&Map<String, Value>, BridgeError> {
    params
        .as_object()
        .ok_or_else(|| BridgeError::invalid_params("params must be a JSON object"))
}

fn optional_string(params: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        params
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    })
}

fn optional_handle(
    params: &Map<String, Value>,
    keys: &[&str],
) -> Result<Option<String>, BridgeError> {
    for key in keys {
        let Some(value) = params.get(*key) else {
            continue;
        };
        match value {
            Value::Null => {}
            Value::String(raw) => {
                let handle = raw.trim();
                if !handle.is_empty() {
                    return Ok(Some(handle.to_string()));
                }
            }
            Value::Number(number) => {
                let id = number.as_u64().ok_or_else(|| {
                    BridgeError::invalid_params(format!(
                        "{key} must be a non-negative integer or ref handle"
                    ))
                })?;
                return Ok(Some(id.to_string()));
            }
            _ => {
                return Err(BridgeError::invalid_params(format!(
                    "{key} must be a non-negative integer or ref handle"
                )));
            }
        }
    }
    Ok(None)
}

fn optional_ref_handle(
    params: &Map<String, Value>,
    keys: &[&str],
    prefix: &str,
) -> Result<Option<String>, BridgeError> {
    optional_handle(params, keys).map(|handle| {
        handle.map(|handle| {
            handle
                .strip_prefix(prefix)
                .unwrap_or(handle.as_str())
                .to_string()
        })
    })
}

fn optional_index(params: &Map<String, Value>, key: &str) -> Result<Option<usize>, BridgeError> {
    let Some(value) = params.get(key) else {
        return Ok(None);
    };

    if let Some(index) = value.as_u64() {
        return Ok(Some(index as usize));
    }

    Err(BridgeError::invalid_params(format!(
        "{key} must be a non-negative integer"
    )))
}

fn optional_bool(params: &Map<String, Value>, key: &str) -> Result<Option<bool>, BridgeError> {
    let Some(value) = params.get(key) else {
        return Ok(None);
    };

    value
        .as_bool()
        .map(Some)
        .ok_or_else(|| BridgeError::invalid_params(format!("{key} must be a boolean")))
}

fn optional_positive_u64(
    params: &Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, BridgeError> {
    let Some(value) = params.get(key) else {
        return Ok(None);
    };

    let Some(number) = value.as_u64() else {
        return Err(BridgeError::invalid_params(format!(
            "{key} must be a positive integer"
        )));
    };
    if number == 0 {
        return Err(BridgeError::invalid_params(format!(
            "{key} must be greater than 0"
        )));
    }
    Ok(Some(number))
}

fn optional_u64(params: &Map<String, Value>, key: &str) -> Result<Option<u64>, BridgeError> {
    let Some(value) = params.get(key) else {
        return Ok(None);
    };

    value
        .as_u64()
        .map(Some)
        .ok_or_else(|| BridgeError::invalid_params(format!("{key} must be a non-negative integer")))
}

fn optional_f64(params: &Map<String, Value>, key: &str) -> Result<Option<f64>, BridgeError> {
    let Some(value) = params.get(key) else {
        return Ok(None);
    };

    value
        .as_f64()
        .map(Some)
        .ok_or_else(|| BridgeError::invalid_params(format!("{key} must be a number")))
}

fn optional_string_list(
    params: &Map<String, Value>,
    key: &str,
) -> Result<Vec<String>, BridgeError> {
    let Some(value) = params.get(key) else {
        return Ok(Vec::new());
    };

    match value {
        Value::Null => Ok(Vec::new()),
        Value::String(raw) => Ok(raw
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .collect()),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str().map(str::to_string).ok_or_else(|| {
                    BridgeError::invalid_params(format!("{key} entries must be strings"))
                })
            })
            .collect(),
        _ => Err(BridgeError::invalid_params(format!(
            "{key} must be a string or string array"
        ))),
    }
}

fn looks_like_workspace_handle(raw: &str) -> bool {
    let raw = raw.trim();
    if raw.starts_with("workspace:") {
        return true;
    }
    let value = raw;
    uuid::Uuid::parse_str(value).is_ok() || value.chars().all(|ch| ch.is_ascii_digit())
}

fn parse_optional_workspace_target(
    params: &Map<String, Value>,
    allow_name: bool,
) -> Result<WorkspaceTarget, BridgeError> {
    if let Some(handle) = optional_handle(params, &["workspace_id", "id"])? {
        if allow_name && !looks_like_workspace_handle(&handle) {
            return Ok(WorkspaceTarget::Name(handle));
        }
        return Ok(WorkspaceTarget::Handle(handle));
    }
    if allow_name {
        if let Some(name) = optional_string(params, &["name"]) {
            return Ok(WorkspaceTarget::Name(name));
        }
    }
    if let Some(index) = optional_index(params, "index")? {
        return Ok(WorkspaceTarget::Index(index));
    }
    Ok(WorkspaceTarget::Active)
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_terminal_screen(params: &Map<String, Value>) -> Result<TerminalScreen, BridgeError> {
    match optional_string(params, &["screen"])
        .unwrap_or_else(|| "active".to_string())
        .as_str()
    {
        "active" | "viewport" => Ok(TerminalScreen::Active),
        "scrollback" => Ok(TerminalScreen::Scrollback),
        "all" | "screen" => Ok(TerminalScreen::All),
        _ => Err(BridgeError::invalid_params(
            "screen must be one of active|scrollback|all",
        )),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_read_surface_text_request(
    params: &Map<String, Value>,
) -> Result<ReadSurfaceTextRequest, BridgeError> {
    Ok(ReadSurfaceTextRequest {
        target: parse_optional_workspace_target(params, true)?,
        surface_hint: optional_ref_handle(params, &["surface_id", "id"], "surface:")?,
        screen: parse_terminal_screen(params)?,
        lines: optional_positive_u64(params, "lines")?,
        strip_trailing_blank_lines: optional_bool(params, "strip_trailing_blank_lines")?
            .unwrap_or(true),
    })
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_terminal_open_request(
    params: &Map<String, Value>,
) -> Result<TerminalOpenRequest, BridgeError> {
    let placement = match optional_string(params, &["placement"])
        .unwrap_or_else(|| "split-right".to_string())
        .as_str()
    {
        "tab" => TerminalOpenPlacement::Tab,
        "workspace" => TerminalOpenPlacement::Workspace,
        "split-left" => TerminalOpenPlacement::Split(PaneCreateDirection::Left),
        "split-right" => TerminalOpenPlacement::Split(PaneCreateDirection::Right),
        "split-up" => TerminalOpenPlacement::Split(PaneCreateDirection::Up),
        "split-down" => TerminalOpenPlacement::Split(PaneCreateDirection::Down),
        _ => {
            return Err(BridgeError::invalid_params(
                "terminal.open placement must be one of tab|workspace|split-left|split-right|split-up|split-down",
            ));
        }
    };

    Ok(TerminalOpenRequest {
        target: parse_optional_workspace_target(params, true)?,
        source_pane_id: optional_ref_handle(params, &["pane_id"], "pane:")?,
        source_surface_id: optional_ref_handle(params, &["surface_id"], "surface:")?,
        placement,
        cwd: optional_string(params, &["cwd"]),
        command: optional_string(params, &["command"]),
        title: optional_string(params, &["title", "name"]),
        focus: optional_bool(params, "focus")?.unwrap_or(true),
    })
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_key_action(params: &Map<String, Value>) -> Result<TerminalKeyAction, BridgeError> {
    match optional_string(params, &["action"])
        .unwrap_or_else(|| "press-release".to_string())
        .as_str()
    {
        "press" => Ok(TerminalKeyAction::Press),
        "release" => Ok(TerminalKeyAction::Release),
        "press-release" => Ok(TerminalKeyAction::PressRelease),
        _ => Err(BridgeError::invalid_params(
            "key action must be one of press|release|press-release",
        )),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_send_key_request(
    params: &Map<String, Value>,
    standard_key: bool,
) -> Result<SendKeyRequest, BridgeError> {
    let Some(key) = optional_string(params, &["key"]) else {
        return Err(BridgeError::invalid_params(if standard_key {
            "terminal.send_key requires key"
        } else {
            "surface.send_key requires key"
        }));
    };

    Ok(SendKeyRequest {
        target: parse_optional_workspace_target(params, true)?,
        surface_hint: optional_ref_handle(params, &["surface_id", "id"], "surface:")?,
        key,
        mods: optional_string_list(params, "mods")?,
        action: parse_key_action(params)?,
        standard_key,
    })
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_snapshot_format(
    params: &Map<String, Value>,
) -> Result<TerminalSnapshotFormat, BridgeError> {
    match optional_string(params, &["format"])
        .unwrap_or_else(|| "cells".to_string())
        .as_str()
    {
        "text" => Ok(TerminalSnapshotFormat::Text),
        "summary" => Ok(TerminalSnapshotFormat::Summary),
        "cells" => Ok(TerminalSnapshotFormat::Cells),
        _ => Err(BridgeError::invalid_params(
            "snapshot format must be one of text|summary|cells",
        )),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_terminal_snapshot_request(
    params: &Map<String, Value>,
) -> Result<TerminalSnapshotRequest, BridgeError> {
    Ok(TerminalSnapshotRequest {
        target: parse_optional_workspace_target(params, true)?,
        surface_hint: optional_ref_handle(params, &["surface_id", "id"], "surface:")?,
        format: parse_snapshot_format(params)?,
        screen: parse_terminal_screen(params)?,
        include_attrs: optional_bool(params, "include_attrs")?.unwrap_or(true),
        include_cursor: optional_bool(params, "include_cursor")?.unwrap_or(true),
        include_selection: optional_bool(params, "include_selection")?.unwrap_or(true),
    })
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_mouse_button(params: &Map<String, Value>) -> Result<TerminalMouseButton, BridgeError> {
    match optional_string(params, &["button"])
        .unwrap_or_else(|| "left".to_string())
        .as_str()
    {
        "left" => Ok(TerminalMouseButton::Left),
        "middle" => Ok(TerminalMouseButton::Middle),
        "right" => Ok(TerminalMouseButton::Right),
        _ => Err(BridgeError::invalid_params(
            "mouse button must be one of left|middle|right",
        )),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_mouse_action(params: &Map<String, Value>) -> Result<TerminalMouseAction, BridgeError> {
    match optional_string(params, &["action"])
        .unwrap_or_else(|| "click".to_string())
        .as_str()
    {
        "press" => Ok(TerminalMouseAction::Press),
        "release" => Ok(TerminalMouseAction::Release),
        "click" => Ok(TerminalMouseAction::Click),
        _ => Err(BridgeError::invalid_params(
            "mouse action must be one of press|release|click",
        )),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_terminal_mouse_request(
    params: &Map<String, Value>,
) -> Result<TerminalMouseRequest, BridgeError> {
    let row = optional_u64(params, "row")?;
    let col = optional_u64(params, "col")?;
    let x = optional_f64(params, "x")?;
    let y = optional_f64(params, "y")?;
    if (row.is_some() || col.is_some()) && !(row.is_some() && col.is_some()) {
        return Err(BridgeError::invalid_params(
            "row and col must be provided together",
        ));
    }
    if (x.is_some() || y.is_some()) && !(x.is_some() && y.is_some()) {
        return Err(BridgeError::invalid_params(
            "x and y must be provided together",
        ));
    }
    if row.is_none() && x.is_none() {
        return Err(BridgeError::invalid_params(
            "terminal.send_mouse requires row/col or x/y",
        ));
    }

    Ok(TerminalMouseRequest {
        target: parse_optional_workspace_target(params, true)?,
        surface_hint: optional_ref_handle(params, &["surface_id", "id"], "surface:")?,
        row,
        col,
        x,
        y,
        button: parse_mouse_button(params)?,
        action: parse_mouse_action(params)?,
        mods: optional_string_list(params, "mods")?,
    })
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_terminal_scroll_request(
    params: &Map<String, Value>,
) -> Result<TerminalScrollRequest, BridgeError> {
    let unit = optional_string(params, &["unit"]).unwrap_or_else(|| "lines".to_string());
    if unit != "lines" && unit != "pixels" {
        return Err(BridgeError::invalid_params(
            "scroll unit must be lines or pixels",
        ));
    }
    Ok(TerminalScrollRequest {
        target: parse_optional_workspace_target(params, true)?,
        surface_hint: optional_ref_handle(params, &["surface_id", "id"], "surface:")?,
        x: optional_f64(params, "x")?.unwrap_or(0.0),
        y: optional_f64(params, "y")?.unwrap_or(0.0),
        unit,
        mods: optional_string_list(params, "mods")?,
    })
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_terminal_resize_request(
    params: &Map<String, Value>,
) -> Result<TerminalResizeRequest, BridgeError> {
    Ok(TerminalResizeRequest {
        target: parse_optional_workspace_target(params, true)?,
        surface_hint: optional_ref_handle(params, &["surface_id", "id"], "surface:")?,
        rows: optional_positive_u64(params, "rows")?
            .ok_or_else(|| BridgeError::invalid_params("terminal.resize requires rows"))?,
        cols: optional_positive_u64(params, "cols")?
            .ok_or_else(|| BridgeError::invalid_params("terminal.resize requires cols"))?,
    })
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_terminal_focus_request(
    params: &Map<String, Value>,
) -> Result<TerminalFocusRequest, BridgeError> {
    Ok(TerminalFocusRequest {
        target: parse_optional_workspace_target(params, true)?,
        surface_hint: optional_ref_handle(params, &["surface_id", "id"], "surface:")?,
        raise_window: optional_bool(params, "raise_window")?.unwrap_or(true),
    })
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_terminal_close_request(
    params: &Map<String, Value>,
) -> Result<TerminalCloseRequest, BridgeError> {
    Ok(TerminalCloseRequest {
        target: parse_optional_workspace_target(params, true)?,
        surface_hint: optional_ref_handle(params, &["surface_id", "id"], "surface:")?,
        force: optional_bool(params, "force")?.unwrap_or(false),
    })
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_terminal_screenshot_request(
    params: &Map<String, Value>,
) -> Result<TerminalScreenshotRequest, BridgeError> {
    let Some(path) = optional_string(params, &["path", "out"]) else {
        return Err(BridgeError::invalid_params(
            "terminal.screenshot requires path",
        ));
    };
    if !std::path::Path::new(&path).is_absolute() {
        return Err(BridgeError::invalid_params(
            "terminal.screenshot path must be absolute",
        ));
    }
    let region = optional_string(params, &["region"]).unwrap_or_else(|| "surface".to_string());
    if region != "surface" && region != "window" {
        return Err(BridgeError::invalid_params(
            "terminal.screenshot region must be surface or window",
        ));
    }
    Ok(TerminalScreenshotRequest {
        target: parse_optional_workspace_target(params, true)?,
        surface_hint: optional_ref_handle(params, &["surface_id", "id"], "surface:")?,
        path,
        region,
        include_chrome: optional_bool(params, "include_chrome")?.unwrap_or(false),
    })
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_create_pane_request(
    params: &Map<String, Value>,
) -> Result<CreatePaneRequest, BridgeError> {
    let direction = match optional_string(params, &["direction"])
        .unwrap_or_else(|| "right".to_string())
        .as_str()
    {
        "left" => PaneCreateDirection::Left,
        "right" => PaneCreateDirection::Right,
        "up" => PaneCreateDirection::Up,
        "down" => PaneCreateDirection::Down,
        _ => {
            return Err(BridgeError::invalid_params(
                "pane.create direction must be one of left|right|up|down",
            ));
        }
    };

    let pane_type = match optional_string(params, &["type"])
        .unwrap_or_else(|| "terminal".to_string())
        .as_str()
    {
        "terminal" => PaneCreateType::Terminal,
        "browser" => PaneCreateType::Browser,
        _ => {
            return Err(BridgeError::invalid_params(
                "pane.create type must be one of terminal|browser",
            ));
        }
    };

    if matches!(pane_type, PaneCreateType::Browser) {
        return Err(BridgeError::invalid_params(
            "pane.create live GTK bridge supports type=terminal only",
        ));
    }
    if optional_string(params, &["url"]).is_some() {
        return Err(BridgeError::invalid_params(
            "pane.create url is only supported for browser panes",
        ));
    }

    Ok(CreatePaneRequest {
        target: parse_optional_workspace_target(params, true)?,
        source_pane_id: optional_ref_handle(params, &["pane_id"], "pane:")?,
        source_surface_id: optional_ref_handle(params, &["surface_id"], "surface:")?,
        direction,
        pane_type,
        command: optional_string(params, &["command"]),
    })
}

fn parse_required_workspace_target(
    params: &Map<String, Value>,
    allow_name: bool,
    method: &str,
) -> Result<WorkspaceTarget, BridgeError> {
    let target = parse_optional_workspace_target(params, allow_name)?;
    if matches!(target, WorkspaceTarget::Active) {
        Err(BridgeError::invalid_params(format!(
            "{method} requires workspace_id/id, name, or index"
        )))
    } else {
        Ok(target)
    }
}

fn handle_method(
    id: Option<Value>,
    method: &str,
    params: Value,
    dispatch: &dyn Fn(ControlCommand),
) -> V2Response {
    let params = match params_object(&params) {
        Ok(params) => params,
        Err(error) => return error_response(id, error),
    };

    let queued = match method {
        "system.ping" | "ping" => return V2Response::success(id, json!({ "pong": true })),
        "system.capabilities" => {
            return V2Response::success(id, json!({ "commands": METHODS, "methods": METHODS }));
        }
        "system.identify" => {
            let (reply, rx) = mpsc::channel();
            (
                ControlCommand::Identify {
                    caller: params.get("caller").cloned(),
                    reply,
                },
                rx,
            )
        }
        "workspace.current" => {
            let (reply, rx) = mpsc::channel();
            (ControlCommand::CurrentWorkspace { reply }, rx)
        }
        "workspace.list" | "list-workspaces" => {
            let (reply, rx) = mpsc::channel();
            (ControlCommand::ListWorkspaces { reply }, rx)
        }
        "pane.list" | "list-panes" => {
            let target = match parse_optional_workspace_target(params, true) {
                Ok(target) => target,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::ListPanes { target, reply }, rx)
        }
        "pane.surfaces" => {
            let target = match parse_optional_workspace_target(params, true) {
                Ok(target) => target,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (
                ControlCommand::ListPaneSurfaces {
                    target,
                    pane_id: optional_string(params, &["pane_id", "id"]),
                    reply,
                },
                rx,
            )
        }
        "pane.create" | "new-pane" => {
            let request = match parse_create_pane_request(params) {
                Ok(request) => request,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::CreatePane { request, reply }, rx)
        }
        "terminal.open" => {
            let request = match parse_terminal_open_request(params) {
                Ok(request) => request,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::OpenTerminal { request, reply }, rx)
        }
        "terminal.list" => {
            let target = match parse_optional_workspace_target(params, true) {
                Ok(target) => target,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (
                ControlCommand::SurfaceHealth {
                    target,
                    surface_hint: None,
                    reply,
                },
                rx,
            )
        }
        "surface.list" | "list-panels" => {
            let target = match parse_optional_workspace_target(params, true) {
                Ok(target) => target,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::ListSurfaces { target, reply }, rx)
        }
        "surface.health" | "surface-health" => {
            let target = match parse_optional_workspace_target(params, true) {
                Ok(target) => target,
                Err(error) => return error_response(id, error),
            };
            let surface_hint = match optional_ref_handle(params, &["surface_id", "id"], "surface:")
            {
                Ok(surface_hint) => surface_hint,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (
                ControlCommand::SurfaceHealth {
                    target,
                    surface_hint,
                    reply,
                },
                rx,
            )
        }
        "surface.read_text" | "read-screen" | "capture-pane" | "terminal.read" => {
            let request = match parse_read_surface_text_request(params) {
                Ok(request) => request,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::ReadSurfaceText { request, reply }, rx)
        }
        "terminal.snapshot" => {
            let request = match parse_terminal_snapshot_request(params) {
                Ok(request) => request,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::SnapshotTerminal { request, reply }, rx)
        }
        "terminal.send_mouse" => {
            let request = match parse_terminal_mouse_request(params) {
                Ok(request) => request,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::SendMouse { request, reply }, rx)
        }
        "terminal.send_scroll" => {
            let request = match parse_terminal_scroll_request(params) {
                Ok(request) => request,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::SendScroll { request, reply }, rx)
        }
        "terminal.resize" => {
            let request = match parse_terminal_resize_request(params) {
                Ok(request) => request,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::ResizeTerminal { request, reply }, rx)
        }
        "terminal.focus" => {
            let request = match parse_terminal_focus_request(params) {
                Ok(request) => request,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::FocusTerminal { request, reply }, rx)
        }
        "terminal.close" => {
            let request = match parse_terminal_close_request(params) {
                Ok(request) => request,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::CloseTerminal { request, reply }, rx)
        }
        "terminal.screenshot" => {
            let request = match parse_terminal_screenshot_request(params) {
                Ok(request) => request,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::ScreenshotTerminal { request, reply }, rx)
        }
        "workspace.create" | "new-workspace" => {
            let (reply, rx) = mpsc::channel();
            (
                ControlCommand::CreateWorkspace {
                    name: optional_string(params, &["name", "title"]),
                    cwd: optional_string(params, &["cwd"]),
                    command: optional_string(params, &["command"]),
                    reply,
                },
                rx,
            )
        }
        "workspace.select" | "workspace.activate" | "activate-workspace" => {
            let target = match parse_required_workspace_target(params, true, method) {
                Ok(target) => target,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::SelectWorkspace { target, reply }, rx)
        }
        "workspace.rename" | "rename-workspace" => {
            let Some(title) = optional_string(params, &["title", "name"]) else {
                return error_response(
                    id,
                    BridgeError::invalid_params("workspace.rename requires title/name"),
                );
            };
            let target = match parse_optional_workspace_target(params, false) {
                Ok(target) => target,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (
                ControlCommand::RenameWorkspace {
                    target,
                    title,
                    reply,
                },
                rx,
            )
        }
        "workspace.close" | "close-workspace" => {
            let target = match parse_optional_workspace_target(params, false) {
                Ok(target) => target,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::CloseWorkspace { target, reply }, rx)
        }
        "surface.send_text" | "send-text" | "send" | "terminal.send_text" => {
            let Some(text) = optional_string(params, &["text"]) else {
                return error_response(
                    id,
                    BridgeError::invalid_params("surface.send_text requires text"),
                );
            };
            // allow_name = true: lets agent-team peers address each other by
            // workspace name (e.g. `--workspace codex`) instead of UUID.
            let target = match parse_optional_workspace_target(params, true) {
                Ok(target) => target,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (
                ControlCommand::SendText {
                    target,
                    surface_hint: optional_string(params, &["surface_id"]),
                    text,
                    reply,
                },
                rx,
            )
        }
        "surface.send_key" | "send-key" | "terminal.send_key" => {
            let request = match parse_send_key_request(params, method == "terminal.send_key") {
                Ok(request) => request,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (ControlCommand::SendKey { request, reply }, rx)
        }
        "notification.create" | "notify" => {
            // Title is required; subtitle and body are optional. This mirrors
            // cmux notify's shape (title/subtitle/body) and maps onto the
            // existing sidebar unread pipeline.
            let Some(title) = optional_string(params, &["title"]) else {
                return error_response(
                    id,
                    BridgeError::invalid_params("notification.create requires title"),
                );
            };
            let subtitle = optional_string(params, &["subtitle"]).unwrap_or_default();
            let body = optional_string(params, &["body", "message"]).unwrap_or_default();
            // allow_name = true: lets agent hooks target a peer by name.
            let target = match parse_optional_workspace_target(params, true) {
                Ok(target) => target,
                Err(error) => return error_response(id, error),
            };
            let (reply, rx) = mpsc::channel();
            (
                ControlCommand::CreateNotification {
                    target,
                    title,
                    subtitle,
                    body,
                    reply,
                },
                rx,
            )
        }
        _ => {
            return error_response(
                id,
                BridgeError::new(UNKNOWN_METHOD_CODE, format!("unknown method: {method}")),
            );
        }
    };

    let (command, reply_rx) = queued;

    dispatch(command);

    match reply_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(result)) => V2Response::success(id, result),
        Ok(Err(error)) => error_response(id, error),
        Err(_) => error_response(id, BridgeError::internal("control command timed out")),
    }
}

fn error_response(id: Option<Value>, error: BridgeError) -> V2Response {
    V2Response::error(id, error.code, error.message, error.data)
}

fn dispatch_request(input: &str, dispatch: &dyn Fn(ControlCommand)) -> V2Response {
    match parse_request(input) {
        Ok(request) => handle_method(request.id, &request.method, request.params, dispatch),
        Err(error) => error_response(None, error),
    }
}

fn handle_client(
    stream: UnixStream,
    dispatch: &(dyn Fn(ControlCommand) + Send + Sync + 'static),
) -> io::Result<()> {
    stream.set_read_timeout(Some(request_io::CLIENT_IDLE_TIMEOUT))?;
    let reader_stream = stream.try_clone()?;
    reader_stream.set_read_timeout(Some(request_io::CLIENT_IDLE_TIMEOUT))?;
    let mut reader = io::BufReader::new(reader_stream);
    let mut writer = stream;
    let mut line_buf = Vec::with_capacity(4096);

    loop {
        if !read_request_frame(&mut reader, &mut line_buf)? {
            return Ok(());
        }

        let input = std::str::from_utf8(&line_buf)
            .map(|line| line.trim_end_matches(['\n', '\r']))
            .unwrap_or("");
        if input.is_empty() {
            continue;
        }

        let response = dispatch_request(input, dispatch);
        let mut payload = serde_json::to_string(&response)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        payload.push('\n');
        writer.write_all(payload.as_bytes())?;
        writer.flush()?;
    }
}

struct ConnectionSlot {
    active_connections: Arc<AtomicUsize>,
}

impl ConnectionSlot {
    fn try_acquire(active_connections: Arc<AtomicUsize>) -> Option<Self> {
        active_connections
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current < request_io::MAX_CONNECTIONS).then_some(current + 1)
            })
            .ok()?;
        Some(Self { active_connections })
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.active_connections.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Start the control socket server in a background thread and dispatch each
/// command onto the GTK main context.
pub fn start(dispatch: fn(ControlCommand)) {
    let context = glib::MainContext::default();
    let dispatch = std::sync::Arc::new(move |command: ControlCommand| {
        context.invoke(move || dispatch(command));
    });

    std::thread::Builder::new()
        .name("limux-control".into())
        .spawn(move || {
            let path = resolve_socket_path(None, SocketMode::Runtime);
            let control_mode = SocketControlMode::from_env();
            let listener = match bind_listener(
                &path,
                SocketMode::Runtime,
                control_mode.requires_owner_only_socket(),
            ) {
                Ok(listener) => listener,
                Err(error) => {
                    eprintln!(
                        "limux: control socket bind failed ({}): {error}",
                        path.display()
                    );
                    return;
                }
            };

            eprintln!("limux: control socket at {}", path.display());
            let active_connections = Arc::new(AtomicUsize::new(0));

            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => {
                        let Some(slot) = ConnectionSlot::try_acquire(active_connections.clone()) else {
                            eprintln!("limux: rejecting control client, too many active connections");
                            continue;
                        };
                        let peer = match auth::authorize_peer(&stream, control_mode) {
                            Ok(peer) => peer,
                            Err(error) => {
                                eprintln!("limux: rejected control client: {error}");
                                continue;
                            }
                        };
                        let dispatch = dispatch.clone();
                        std::thread::Builder::new()
                            .name("limux-ctrl-conn".into())
                            .spawn(move || {
                                let _slot = slot;
                                if let Err(error) = handle_client(stream, dispatch.as_ref()) {
                                    eprintln!(
                                        "limux: control connection error for pid={} uid={}: {error}",
                                        peer.pid, peer.uid
                                    );
                                }
                            })
                            .ok();
                    }
                    Err(error) => {
                        eprintln!("limux: control accept error: {error}");
                    }
                }
            }
        })
        .expect("failed to spawn control server thread");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_v2_request_directly() {
        let request = parse_request(r#"{"id":"1","method":"system.ping","params":{}}"#)
            .expect("v2 request should parse");
        assert_eq!(request.id, Some(Value::String("1".to_string())));
        assert_eq!(request.method, "system.ping");
    }

    #[test]
    fn parses_v1_request_envelope() {
        let request = parse_request(r#"{"command":"workspace.create","args":{"cwd":"/tmp"}}"#)
            .expect("v1 request should parse");
        assert_eq!(request.method, "workspace.create");
        assert_eq!(request.params["cwd"], "/tmp");
    }

    #[test]
    fn workspace_target_prefers_handle_over_index() {
        let params = json!({
            "workspace_id": "workspace:abc",
            "index": 2
        });
        let target =
            parse_optional_workspace_target(params.as_object().expect("object params"), true)
                .expect("target should parse");
        assert_eq!(target, WorkspaceTarget::Handle("workspace:abc".to_string()));
    }

    #[test]
    fn workspace_target_treats_cli_workspace_id_as_name_when_allowed() {
        let params = json!({
            "workspace_id": "claude"
        });
        let target =
            parse_optional_workspace_target(params.as_object().expect("object params"), true)
                .expect("target should parse");
        assert_eq!(target, WorkspaceTarget::Name("claude".to_string()));
    }

    #[test]
    fn workspace_target_preserves_raw_uuid_workspace_ids_when_names_are_allowed() {
        let workspace_id = "2b8b5ca4-0200-4433-9f7c-d5c9f725be50";
        let params = json!({
            "workspace_id": workspace_id
        });
        let target =
            parse_optional_workspace_target(params.as_object().expect("object params"), true)
                .expect("target should parse");
        assert_eq!(target, WorkspaceTarget::Handle(workspace_id.to_string()));
    }

    #[test]
    fn workspace_select_requires_explicit_target() {
        let params = Map::new();
        let error = parse_required_workspace_target(&params, true, "workspace.select")
            .expect_err("workspace.select should require a target");
        assert_eq!(error.code, INVALID_PARAMS_CODE);
    }

    #[test]
    fn pane_create_contract_accepts_raw_and_ref_targets() {
        let params = json!({
            "workspace_id": 7,
            "surface_id": "surface:11",
            "pane_id": "pane:12",
            "direction": "left",
            "type": "terminal",
            "command": "claude"
        });
        let request = parse_create_pane_request(params.as_object().expect("object params"))
            .expect("pane.create request should parse");

        assert_eq!(request.target, WorkspaceTarget::Handle("7".to_string()));
        assert_eq!(request.source_surface_id, Some("11".to_string()));
        assert_eq!(request.source_pane_id, Some("12".to_string()));
        assert_eq!(request.direction, PaneCreateDirection::Left);
        assert_eq!(request.pane_type, PaneCreateType::Terminal);
        assert_eq!(request.command, Some("claude".to_string()));
    }

    #[test]
    fn pane_create_contract_rejects_invalid_direction_and_type() {
        let bad_direction = json!({ "direction": "diagonal" });
        let error = parse_create_pane_request(bad_direction.as_object().expect("object params"))
            .expect_err("invalid direction should fail");
        assert_eq!(error.code, INVALID_PARAMS_CODE);

        let bad_type = json!({ "type": "webview" });
        let error = parse_create_pane_request(bad_type.as_object().expect("object params"))
            .expect_err("invalid type should fail");
        assert_eq!(error.code, INVALID_PARAMS_CODE);
    }

    #[test]
    fn pane_create_contract_rejects_deferred_browser_fields() {
        let browser = json!({ "type": "browser" });
        let error = parse_create_pane_request(browser.as_object().expect("object params"))
            .expect_err("browser panes are deferred");
        assert_eq!(error.code, INVALID_PARAMS_CODE);

        let url = json!({ "url": "https://example.com" });
        let error = parse_create_pane_request(url.as_object().expect("object params"))
            .expect_err("url is browser-only");
        assert_eq!(error.code, INVALID_PARAMS_CODE);
    }

    #[test]
    fn pane_create_route_queues_create_pane_command() {
        let response = dispatch_request(
            r#"{"id":1,"method":"pane.create","params":{"name":"claude","surface_id":"surface:4:tab","direction":"down","command":"codex"}}"#,
            &|command| match command {
                ControlCommand::CreatePane { request, reply } => {
                    assert_eq!(request.target, WorkspaceTarget::Name("claude".to_string()));
                    assert_eq!(request.source_surface_id, Some("4:tab".to_string()));
                    assert_eq!(request.direction, PaneCreateDirection::Down);
                    assert_eq!(request.command, Some("codex".to_string()));
                    let _ = reply.send(Ok(json!({
                        "pane_id": "9",
                        "pane_ref": "pane:9",
                        "surface_id": "9:tab",
                        "surface_ref": "surface:9:tab"
                    })));
                }
                other => panic!("unexpected command: {other:?}"),
            },
        );

        assert_eq!(response.error, None);
        let result = response.result.expect("pane.create should return a result");
        assert_eq!(result["pane_ref"], "pane:9");
        assert_eq!(result["surface_ref"], "surface:9:tab");
    }

    #[test]
    fn pane_create_route_rejects_invalid_params_before_dispatch() {
        let response = dispatch_request(
            r#"{"id":1,"method":"new-pane","params":{"direction":"diagonal"}}"#,
            &|command| panic!("invalid pane.create should not dispatch: {command:?}"),
        );

        assert_eq!(response.result, None);
        assert_eq!(
            response.error.as_ref().map(|error| error.code),
            Some(INVALID_PARAMS_CODE)
        );
    }

    #[test]
    fn surface_health_route_accepts_surface_refs() {
        let response = dispatch_request(
            r#"{"id":1,"method":"surface.health","params":{"workspace_id":"codex","surface_id":"surface:4:tab"}}"#,
            &|command| match command {
                ControlCommand::SurfaceHealth {
                    target,
                    surface_hint,
                    reply,
                } => {
                    assert_eq!(target, WorkspaceTarget::Name("codex".to_string()));
                    assert_eq!(surface_hint, Some("4:tab".to_string()));
                    let _ = reply.send(Ok(json!({ "surfaces": [] })));
                }
                other => panic!("unexpected command: {other:?}"),
            },
        );

        assert_eq!(response.error, None);
        assert!(response.result.is_some());
    }

    #[test]
    fn read_text_route_accepts_capture_alias_and_surface_refs() {
        let response = dispatch_request(
            r#"{"id":1,"method":"capture-pane","params":{"surface_id":"surface:9:tab"}}"#,
            &|command| match command {
                ControlCommand::ReadSurfaceText { request, reply } => {
                    assert_eq!(request.target, WorkspaceTarget::Active);
                    assert_eq!(request.surface_hint, Some("9:tab".to_string()));
                    assert_eq!(request.screen, TerminalScreen::Active);
                    let _ = reply.send(Ok(json!({ "text": "ready" })));
                }
                other => panic!("unexpected command: {other:?}"),
            },
        );

        assert_eq!(response.error, None);
        assert_eq!(response.result.expect("result")["text"], "ready");
    }

    #[test]
    fn terminal_read_parses_screen_and_lines() {
        let response = dispatch_request(
            r#"{"id":1,"method":"terminal.read","params":{"workspace_id":"workspace:abc","surface_id":"surface:9:tab","screen":"all","lines":80}}"#,
            &|command| match command {
                ControlCommand::ReadSurfaceText { request, reply } => {
                    assert_eq!(
                        request.target,
                        WorkspaceTarget::Handle("workspace:abc".to_string())
                    );
                    assert_eq!(request.surface_hint, Some("9:tab".to_string()));
                    assert_eq!(request.screen, TerminalScreen::All);
                    assert_eq!(request.lines, Some(80));
                    let _ = reply.send(Ok(json!({ "text": "ready" })));
                }
                other => panic!("unexpected command: {other:?}"),
            },
        );

        assert_eq!(response.error, None);
    }

    #[test]
    fn terminal_open_parses_tab_placement() {
        let response = dispatch_request(
            r#"{"id":1,"method":"terminal.open","params":{"placement":"tab","pane_id":"pane:7","cwd":"/tmp","command":"claude","title":"agent"}}"#,
            &|command| match command {
                ControlCommand::OpenTerminal { request, reply } => {
                    assert_eq!(request.placement, TerminalOpenPlacement::Tab);
                    assert_eq!(request.source_pane_id, Some("7".to_string()));
                    assert_eq!(request.cwd, Some("/tmp".to_string()));
                    assert_eq!(request.command, Some("claude".to_string()));
                    assert_eq!(request.title, Some("agent".to_string()));
                    let _ = reply.send(Ok(json!({ "ok": true })));
                }
                other => panic!("unexpected command: {other:?}"),
            },
        );

        assert_eq!(response.error, None);
    }

    #[test]
    fn terminal_send_key_parses_mods_and_action() {
        let response = dispatch_request(
            r#"{"id":1,"method":"terminal.send_key","params":{"key":"KeyC","mods":["ctrl"],"action":"press-release"}}"#,
            &|command| match command {
                ControlCommand::SendKey { request, reply } => {
                    assert!(request.standard_key);
                    assert_eq!(request.key, "KeyC");
                    assert_eq!(request.mods, vec!["ctrl".to_string()]);
                    assert_eq!(request.action, TerminalKeyAction::PressRelease);
                    let _ = reply.send(Ok(json!({ "ok": true })));
                }
                other => panic!("unexpected command: {other:?}"),
            },
        );

        assert_eq!(response.error, None);
    }

    #[test]
    fn terminal_mouse_accepts_zero_based_cells() {
        let response = dispatch_request(
            r#"{"id":1,"method":"terminal.send_mouse","params":{"surface_id":"surface:9:tab","row":0,"col":0}}"#,
            &|command| match command {
                ControlCommand::SendMouse { request, reply } => {
                    assert_eq!(request.surface_hint, Some("9:tab".to_string()));
                    assert_eq!(request.row, Some(0));
                    assert_eq!(request.col, Some(0));
                    assert_eq!(request.action, TerminalMouseAction::Click);
                    let _ = reply.send(Ok(json!({ "ok": true })));
                }
                other => panic!("unexpected command: {other:?}"),
            },
        );

        assert_eq!(response.error, None);
    }

    #[test]
    fn terminal_screenshot_requires_absolute_path() {
        let response = dispatch_request(
            r#"{"id":1,"method":"terminal.screenshot","params":{"surface_id":"surface:9:tab","path":"relative.png"}}"#,
            &|command| panic!("invalid screenshot should not dispatch: {command:?}"),
        );

        assert_eq!(response.result, None);
        assert_eq!(
            response.error.as_ref().map(|error| error.code),
            Some(INVALID_PARAMS_CODE)
        );
    }
}
