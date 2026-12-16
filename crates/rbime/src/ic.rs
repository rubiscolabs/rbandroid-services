//! `IRemoteInputConnection` as data: one [`IcCall`] variant per method the IME side may call on the
//! app's editor, and [`IcReply`] for the methods that answer through an `AndroidFuture` /
//! `ResultReceiver`.
//!
//! Source: `com/android/internal/inputmethod/IRemoteInputConnection.aidl` (Android 16 QPR2).

use crate::types::*;

/// `android.view.KeyEvent` (the fields the keyboard fills in).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeyEvent {
    /// `ACTION_DOWN` = 0, `ACTION_UP` = 1, `ACTION_MULTIPLE` = 2.
    pub action: i32,
    pub key_code: i32,
    pub repeat: i32,
    pub meta_state: i32,
    pub device_id: i32,
    pub scan_code: i32,
    pub flags: i32,
    pub source: i32,
    pub down_time: i64,
    pub event_time: i64,
    pub characters: Option<String>,
}

impl KeyEvent {
    pub const ACTION_DOWN: i32 = 0;
    pub const ACTION_UP: i32 = 1;
    /// `KeyEvent.FLAG_SOFT_KEYBOARD`.
    pub const FLAG_SOFT_KEYBOARD: i32 = 0x2;
    /// `KeyEvent.FLAG_KEEP_TOUCH_MODE`.
    pub const FLAG_KEEP_TOUCH_MODE: i32 = 0x4;
    pub const KEYCODE_DEL: i32 = 67;
    pub const KEYCODE_ENTER: i32 = 66;

    /// Key press as an IME sends it (`FLAG_SOFT_KEYBOARD | FLAG_KEEP_TOUCH_MODE`).
    pub fn soft(action: i32, key_code: i32, time: i64) -> KeyEvent {
        KeyEvent {
            action,
            key_code,
            flags: Self::FLAG_SOFT_KEYBOARD | Self::FLAG_KEEP_TOUCH_MODE,
            down_time: time,
            event_time: time,
            ..Default::default()
        }
    }
}

/// `android.view.inputmethod.CompletionInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionInfo {
    pub id: i64,
    pub position: i32,
    pub text: Option<String>,
    pub label: Option<String>,
}

/// `android.view.inputmethod.CorrectionInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrectionInfo {
    pub offset: i32,
    pub old_text: String,
    pub new_text: String,
}

/// `android.view.inputmethod.ExtractedTextRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExtractedTextRequest {
    pub token: i32,
    pub flags: i32,
    pub hint_max_lines: i32,
    pub hint_max_chars: i32,
}

/// `android.view.inputmethod.ExtractedText`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExtractedText {
    pub text: String,
    pub start_offset: i32,
    pub partial_start_offset: i32,
    pub partial_end_offset: i32,
    pub selection_start: i32,
    pub selection_end: i32,
    pub flags: i32,
}

/// `android.view.inputmethod.SurroundingText`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SurroundingText {
    pub text: String,
    pub selection_start: i32,
    pub selection_end: i32,
    pub offset: i32,
}

/// `android.view.inputmethod.TextAttribute`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextAttribute {
    pub text_conversion_suggestions: Vec<String>,
}

/// `android.view.inputmethod.CursorAnchorInfo` (reduced to what a text keyboard uses).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CursorAnchorInfo {
    pub selection_start: i32,
    pub selection_end: i32,
    pub composing_text_start: i32,
    pub composing_text: Option<String>,
    pub insertion_marker_horizontal: f32,
    pub insertion_marker_top: f32,
    pub insertion_marker_baseline: f32,
    pub insertion_marker_bottom: f32,
    pub insertion_marker_flags: i32,
    /// `getMatrix()` as 9 floats.
    pub matrix: [f32; 9],
}

/// `android.graphics.RectF`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RectF {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// `android.view.inputmethod.InputContentInfo` (reduced).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputContentInfo {
    pub content_uri: String,
    pub description_mime_types: Vec<String>,
    pub link_uri: Option<String>,
}

/// Opaque `android.os.Bundle` (string pairs are enough for `performPrivateCommand`; the adapter keeps
/// richer extras on its side if it needs them).
pub type Bundle = Vec<(String, String)>;

/// One `IRemoteInputConnection` method call with its arguments (minus the
/// `InputConnectionCommandHeader`, which the core fills from the current input's session id, and
/// minus the future / result receiver, which the core replaces by a [`RequestId`]).
#[derive(Debug, Clone, PartialEq)]
pub enum IcCall {
    GetTextBeforeCursor { length: i32, flags: i32 },
    GetTextAfterCursor { length: i32, flags: i32 },
    GetCursorCapsMode { req_modes: i32 },
    GetExtractedText { request: ExtractedTextRequest, flags: i32 },
    DeleteSurroundingText { before_length: i32, after_length: i32 },
    DeleteSurroundingTextInCodePoints { before_length: i32, after_length: i32 },
    SetComposingText { text: String, new_cursor_position: i32, attribute: Option<TextAttribute> },
    FinishComposingText,
    CommitText { text: String, new_cursor_position: i32, attribute: Option<TextAttribute> },
    CommitCompletion { completion: CompletionInfo },
    CommitCorrection { correction: CorrectionInfo },
    SetSelection { start: i32, end: i32 },
    PerformEditorAction { action_code: i32 },
    PerformContextMenuAction { id: i32 },
    BeginBatchEdit,
    EndBatchEdit,
    SendKeyEvent { event: KeyEvent },
    ClearMetaKeyStates { states: i32 },
    PerformSpellCheck,
    PerformPrivateCommand { action: String, data: Bundle },
    SetComposingRegion { start: i32, end: i32, attribute: Option<TextAttribute> },
    GetSelectedText { flags: i32 },
    /// `requestCursorUpdates` (`filter == None`) and `requestCursorUpdatesWithFilter`.
    RequestCursorUpdates { cursor_update_mode: i32, cursor_update_filter: Option<i32>, ime_display_id: DisplayId },
    RequestTextBoundsInfo { bounds: RectF },
    CommitContent { info: InputContentInfo, flags: i32, opts: Bundle },
    GetSurroundingText { before_length: i32, after_length: i32, flags: i32 },
    SetImeConsumesInput { ime_consumes_input: bool },
    ReplaceText { start: i32, end: i32, text: String, new_cursor_position: i32, attribute: Option<TextAttribute> },
}

impl IcCall {
    /// The `IRemoteInputConnection` method this call maps to (`...WithTextAttribute` /
    /// `...WithFilter` variants are chosen by the adapter from the `Option` fields).
    pub fn method_name(&self) -> &'static str {
        use IcCall::*;
        match self {
            GetTextBeforeCursor { .. } => "getTextBeforeCursor",
            GetTextAfterCursor { .. } => "getTextAfterCursor",
            GetCursorCapsMode { .. } => "getCursorCapsMode",
            GetExtractedText { .. } => "getExtractedText",
            DeleteSurroundingText { .. } => "deleteSurroundingText",
            DeleteSurroundingTextInCodePoints { .. } => "deleteSurroundingTextInCodePoints",
            SetComposingText { attribute: None, .. } => "setComposingText",
            SetComposingText { .. } => "setComposingTextWithTextAttribute",
            FinishComposingText => "finishComposingText",
            CommitText { attribute: None, .. } => "commitText",
            CommitText { .. } => "commitTextWithTextAttribute",
            CommitCompletion { .. } => "commitCompletion",
            CommitCorrection { .. } => "commitCorrection",
            SetSelection { .. } => "setSelection",
            PerformEditorAction { .. } => "performEditorAction",
            PerformContextMenuAction { .. } => "performContextMenuAction",
            BeginBatchEdit => "beginBatchEdit",
            EndBatchEdit => "endBatchEdit",
            SendKeyEvent { .. } => "sendKeyEvent",
            ClearMetaKeyStates { .. } => "clearMetaKeyStates",
            PerformSpellCheck => "performSpellCheck",
            PerformPrivateCommand { .. } => "performPrivateCommand",
            SetComposingRegion { attribute: None, .. } => "setComposingRegion",
            SetComposingRegion { .. } => "setComposingRegionWithTextAttribute",
            GetSelectedText { .. } => "getSelectedText",
            RequestCursorUpdates { cursor_update_filter: None, .. } => "requestCursorUpdates",
            RequestCursorUpdates { .. } => "requestCursorUpdatesWithFilter",
            RequestTextBoundsInfo { .. } => "requestTextBoundsInfo",
            CommitContent { .. } => "commitContent",
            GetSurroundingText { .. } => "getSurroundingText",
            SetImeConsumesInput { .. } => "setImeConsumesInput",
            ReplaceText { .. } => "replaceText",
        }
    }

    /// `true` when the method answers (through an `AndroidFuture` or `ResultReceiver`), so the core
    /// allocates a [`RequestId`] and expects `input_connection_reply`.
    pub fn expects_reply(&self) -> bool {
        use IcCall::*;
        matches!(
            self,
            GetTextBeforeCursor { .. }
                | GetTextAfterCursor { .. }
                | GetCursorCapsMode { .. }
                | GetExtractedText { .. }
                | GetSelectedText { .. }
                | RequestCursorUpdates { .. }
                | RequestTextBoundsInfo { .. }
                | CommitContent { .. }
                | GetSurroundingText { .. }
        )
    }
}

/// Successful answer of a request/response `IcCall` (the type inside the `AndroidFuture`).
#[derive(Debug, Clone, PartialEq)]
pub enum IcReply {
    /// `CharSequence` (getTextBeforeCursor / getTextAfterCursor / getSelectedText); `None` = null.
    Text(Option<String>),
    /// `Integer` (getCursorCapsMode).
    Int(i32),
    /// `Boolean` (requestCursorUpdates, commitContent).
    Bool(bool),
    ExtractedText(Option<ExtractedText>),
    SurroundingText(Option<SurroundingText>),
    /// `TextBoundsInfoResult` result code (the bounds themselves stay in the adapter's bundle).
    TextBoundsInfoResult(i32),
}

/// Why a request did not get an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IcFailure {
    /// The input ended (finishInput, new input, unbind, client died) before the app answered; the
    /// IME side's `CancellationGroup` would have been cancelled.
    Cancelled,
    /// No answer within `IC_REQUEST_TIMEOUT_MS` (`RemoteInputConnection.MAX_WAIT_TIME_MILLIS`).
    TimedOut,
    /// The adapter reported `future.completeExceptionally` / a `RemoteException`.
    Remote(String),
}

/// Final outcome handed to the shell keyboard for one request.
pub type IcResult = Result<IcReply, IcFailure>;
