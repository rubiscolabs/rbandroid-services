//! The data model: ids, values, the assist structure as the autofill service sees it, and the service's answers.
//!
//! Wire formats live in `rbsvc-autofill`; here are plain Rust types. Everything that holds user data in the clear
//! ([`Secret`]) zeroizes on drop and never prints.

use std::fmt;

/// Android's `View.NO_ID`.
pub const NO_ID: i32 = -1;
/// `AutofillManager.NO_SESSION`.
pub const NO_SESSION: i32 = i32::MAX;

/// A text that is (or may be) a credential: zeroized when dropped, `Debug` never shows it.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Secret {
        Secret(s.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        // SAFETY: the bytes are valid for writes (we own the String); volatile writes keep the optimizer from removing the wipe.
        unsafe {
            for b in self.0.as_bytes_mut() {
                std::ptr::write_volatile(b, 0);
            }
        }
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Secret(<{} bytes>)", self.0.len())
    }
}

/// `AutofillId.mVirtual*`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Virtual {
    Int(i32),
    Long(i64),
}

/// `android.view.autofill.AutofillId` (`FLAG_IS_VIRTUAL_INT` 1, `FLAG_IS_VIRTUAL_LONG` 2, `FLAG_HAS_SESSION` 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AutofillId {
    pub view_id: i32,
    pub virtual_id: Option<Virtual>,
    pub session_id: Option<i32>,
}

/// An id without its session: what the views of one session are keyed by (the client stamps ids with the session
/// at different moments).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IdKey(pub i32, pub Option<Virtual>);

impl AutofillId {
    pub fn view(view_id: i32) -> AutofillId {
        AutofillId { view_id, virtual_id: None, session_id: None }
    }
    pub fn virtual_int(view_id: i32, child: i32) -> AutofillId {
        AutofillId { view_id, virtual_id: Some(Virtual::Int(child)), session_id: None }
    }
    pub fn key(&self) -> IdKey {
        IdKey(self.view_id, self.virtual_id)
    }
}

/// `android.view.autofill.AutofillValue` (`View.AUTOFILL_TYPE_*`: text 1, toggle 2, list 3, date 4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Text(Secret),
    Toggle(bool),
    List(i32),
    Date(i64),
}

impl Value {
    pub fn text(s: impl Into<String>) -> Value {
        Value::Text(Secret::new(s))
    }
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s.expose()),
            _ => None,
        }
    }
    /// `AutofillValue.isEmpty()`: only an empty text counts as empty.
    pub fn is_empty(&self) -> bool {
        matches!(self, Value::Text(s) if s.is_empty())
    }
}

/// An id of something the adapter keeps for us (a `Bundle`, an `IntentSender` binder, ...): the core never looks inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Handle(pub u64);

/// `android.graphics.Rect`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

// ---------------------------------------------------------------------------------------------------------------
// the assist structure
// ---------------------------------------------------------------------------------------------------------------

/// `ViewNode.FLAGS_*` the core looks at (the rest are carried untouched in `ViewNode::flags`).
pub mod node_flags {
    pub const VISIBILITY_MASK: i32 = 0x0000_000c;
    pub const VISIBLE: i32 = 0;
    pub const INVISIBLE: i32 = 4;
    pub const GONE: i32 = 8;
    pub const ENABLED: i32 = 0x0000_0001;
    pub const FOCUSABLE: i32 = 0x10;
    pub const FOCUSED: i32 = 0x20;
}

/// `View.AUTOFILL_TYPE_*`.
pub const AUTOFILL_TYPE_NONE: i32 = 0;
pub const AUTOFILL_TYPE_TEXT: i32 = 1;

/// `ViewNode.mText` (a `ViewNodeText`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeText {
    pub text: Option<Secret>,
    pub size: f32,
    pub style: i32,
    pub color: i32,
    /// Present when the node's text is not "simple" (`FLAGS_HAS_COMPLEX_TEXT`): background, selection, line offsets, hint.
    pub complex: Option<ComplexText>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ComplexText {
    pub background_color: i32,
    pub selection_start: i32,
    pub selection_end: i32,
    pub line_char_offsets: Option<Vec<i32>>,
    pub line_baselines: Option<Vec<i32>>,
    pub hint: Option<String>,
}

/// `ViewNode.mHtmlInfo` (`ViewStructureImpl.HtmlInfoNodeImpl`): tag and attribute pairs.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HtmlInfo {
    pub tag: String,
    pub attributes: Vec<(String, String)>,
}

impl HtmlInfo {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attributes.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// `AssistStructure.ViewNode`.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewNode {
    pub class_name: Option<String>,
    /// The `mFlags` as sent (the `FLAGS_HAS_*` control bits are recomputed on write).
    pub flags: i32,
    pub id: i32,
    pub id_entry: Option<String>,
    pub id_type: Option<String>,
    pub id_package: Option<String>,
    pub sanitized: bool,
    pub is_credential: bool,
    pub important_for_autofill: i32,
    pub autofill_id: Option<AutofillId>,
    pub autofill_type: i32,
    pub autofill_hints: Option<Vec<Option<String>>>,
    pub autofill_value: Option<Value>,
    pub autofill_options: Option<Vec<Option<String>>>,
    pub html_info: Option<HtmlInfo>,
    pub min_ems: i32,
    pub max_ems: i32,
    pub max_length: i32,
    pub text_id_entry: Option<String>,
    pub hint_id_entry: Option<String>,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scroll_x: i32,
    pub scroll_y: i32,
    pub matrix: Option<[f32; 9]>,
    pub elevation: f32,
    pub alpha: f32,
    pub content_description: Option<String>,
    pub text: Option<NodeText>,
    pub input_type: i32,
    pub web_scheme: Option<String>,
    pub web_domain: Option<String>,
    /// `LocaleList.getLanguageTags()` (the `writeToParcel` of a `LocaleList` is that one string).
    pub locale_tags: Option<String>,
    pub receive_content_mime_types: Option<Vec<Option<String>>>,
    /// `Bundle` as the app wrote it (opaque: a handle into the adapter's table).
    pub extras: Option<Handle>,
    pub children: Vec<ViewNode>,
}

impl Default for ViewNode {
    fn default() -> Self {
        ViewNode {
            class_name: None,
            flags: 0,
            id: NO_ID,
            id_entry: None,
            id_type: None,
            id_package: None,
            sanitized: false,
            is_credential: false,
            important_for_autofill: 0,
            autofill_id: None,
            autofill_type: AUTOFILL_TYPE_NONE,
            autofill_hints: None,
            autofill_value: None,
            autofill_options: None,
            html_info: None,
            min_ems: -1,
            max_ems: -1,
            max_length: -1,
            text_id_entry: None,
            hint_id_entry: None,
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            scroll_x: 0,
            scroll_y: 0,
            matrix: None,
            elevation: 0.0,
            alpha: 1.0,
            content_description: None,
            text: None,
            input_type: 0,
            web_scheme: None,
            web_domain: None,
            locale_tags: None,
            receive_content_mime_types: None,
            extras: None,
            children: Vec::new(),
        }
    }
}

impl ViewNode {
    pub fn is_focused(&self) -> bool {
        self.flags & node_flags::FOCUSED != 0
    }
    pub fn hints(&self) -> impl Iterator<Item = &str> {
        self.autofill_hints.iter().flatten().flatten().map(|s| s.as_str())
    }
    pub fn visible(&self) -> bool {
        self.flags & node_flags::VISIBILITY_MASK == node_flags::VISIBLE
    }
}

/// `AssistStructure.WindowNode`.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowNode {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub title: Option<String>,
    pub display_id: i32,
    pub root: ViewNode,
}

/// `AssistStructure` (the fields the transfer protocol carries).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Structure {
    pub task_id: i32,
    pub activity: Option<(String, String)>,
    pub is_home: bool,
    pub flags: i32,
    pub autofill_flags: i32,
    pub acquisition_start_ms: i64,
    pub acquisition_end_ms: i64,
    pub windows: Vec<WindowNode>,
}

impl Structure {
    /// Every node, depth first.
    pub fn nodes(&self) -> Vec<&ViewNode> {
        fn walk<'a>(n: &'a ViewNode, out: &mut Vec<&'a ViewNode>) {
            out.push(n);
            for c in &n.children {
                walk(c, out);
            }
        }
        let mut v = Vec::new();
        for w in &self.windows {
            walk(&w.root, &mut v);
        }
        v
    }

    pub fn find(&self, id: &AutofillId) -> Option<&ViewNode> {
        let k = id.key();
        self.nodes().into_iter().find(|n| n.autofill_id.map(|i| i.key()) == Some(k))
    }

    /// `ViewNode` clones with the values the user typed hidden, as the service must see them (`sanitizeForParceling(true)`:
    /// only a node the app marked not sensitive keeps its value and text; see `AssistStructure.ViewNode.writeSelfToParcel`).
    pub fn sanitized_for_service(&self) -> Structure {
        fn walk(n: &mut ViewNode) {
            if n.autofill_id.is_some() && !n.sanitized {
                n.autofill_value = None;
                if let Some(t) = &mut n.text {
                    t.text = Some(Secret::new(""));
                }
            }
            for c in &mut n.children {
                walk(c);
            }
        }
        let mut s = self.clone();
        for w in &mut s.windows {
            walk(&mut w.root);
        }
        s
    }
}

// ---------------------------------------------------------------------------------------------------------------
// what the service answers
// ---------------------------------------------------------------------------------------------------------------

/// What a dataset field is for, when we know (Rubisco's own datasets; Android datasets carry values).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FieldKind {
    Username,
    Email,
    Password,
    NewPassword,
    Otp,
    Other,
}

impl FieldKind {
    pub fn is_username(self) -> bool {
        matches!(self, FieldKind::Username | FieldKind::Email)
    }
    pub fn is_password(self) -> bool {
        matches!(self, FieldKind::Password | FieldKind::NewPassword)
    }
}

/// One `(id, value, presentation)` of a `Dataset`.
#[derive(Clone, Debug, PartialEq)]
pub struct DatasetField {
    pub id: AutofillId,
    pub value: Option<Value>,
    /// The text of the field's own presentation (`RemoteViews` / inline slice), when it has one.
    pub label: Option<String>,
    pub kind: Option<FieldKind>,
}

/// `android.service.autofill.Dataset`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Dataset {
    pub id: Option<String>,
    pub fields: Vec<DatasetField>,
    /// The dataset-level presentation text (menu presentation).
    pub label: Option<String>,
    pub sub_label: Option<String>,
    /// `Dataset.getAuthentication()`: an `IntentSender` kept by the adapter.
    pub authentication: Option<Handle>,
    /// Rubisco datasets: the provider and the handle its `Fill` takes (the values arrive when the user chooses it).
    pub deferred: Option<Deferred>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deferred {
    pub provider: String,
    pub handle: String,
}

impl Dataset {
    pub fn field(&self, id: &AutofillId) -> Option<&DatasetField> {
        let k = id.key();
        self.fields.iter().find(|f| f.id.key() == k)
    }
    pub fn display_label(&self, id: Option<&AutofillId>) -> Option<&str> {
        id.and_then(|i| self.field(i)).and_then(|f| f.label.as_deref()).or(self.label.as_deref())
    }
}

/// `SaveInfo.SAVE_DATA_TYPE_*`.
pub mod save_type {
    pub const GENERIC: i32 = 0;
    pub const PASSWORD: i32 = 1;
    pub const ADDRESS: i32 = 2;
    pub const CREDIT_CARD: i32 = 4;
    pub const USERNAME: i32 = 8;
    pub const EMAIL_ADDRESS: i32 = 16;
    pub const DEBIT_CARD: i32 = 32;
    pub const PAYMENT_CARD: i32 = 64;
    pub const GENERIC_CARD: i32 = 128;
}

/// `SaveInfo.FLAG_*`.
pub mod save_flags {
    pub const SAVE_ON_ALL_VIEWS_INVISIBLE: i32 = 1;
    pub const DONT_SAVE_ON_FINISH: i32 = 2;
    pub const DELAY_SAVE: i32 = 4;
}

/// `android.service.autofill.SaveInfo` (validators, sanitizers and the custom description are not used).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct SaveInfo {
    pub save_type: i32,
    pub required_ids: Vec<AutofillId>,
    pub optional_ids: Vec<AutofillId>,
    pub description: Option<String>,
    pub flags: i32,
    pub trigger_id: Option<AutofillId>,
    /// `negativeActionListener`, an `IntentSender` kept by the adapter.
    pub negative_action: Option<Handle>,
}

/// `FillResponse.setAuthentication(ids, intentSender, presentation...)`.
#[derive(Clone, Debug, PartialEq)]
pub struct ResponseAuth {
    pub ids: Vec<AutofillId>,
    pub sender: Handle,
    pub label: Option<String>,
}

/// `android.service.autofill.FillResponse`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Response {
    pub request_id: i32,
    pub datasets: Vec<Dataset>,
    pub save_info: Option<SaveInfo>,
    pub client_state: Option<Handle>,
    pub authentication: Option<ResponseAuth>,
    pub ignored_ids: Vec<AutofillId>,
    pub disable_duration_ms: i64,
    pub flags: i32,
}

impl Response {
    pub fn is_empty(&self) -> bool {
        self.datasets.is_empty() && self.save_info.is_none() && self.authentication.is_none() && self.disable_duration_ms <= 0
    }
}

/// `AutofillManager.makeAuthenticationId`.
pub const AUTH_DATASET_UNDEFINED: i32 = 0xFFFF;
pub fn make_authentication_id(request_id: i32, dataset: i32) -> i32 {
    (request_id << 16) | (dataset & 0xFFFF)
}
pub fn request_of_authentication_id(a: i32) -> i32 {
    a >> 16
}
pub fn dataset_of_authentication_id(a: i32) -> i32 {
    a & 0xFFFF
}
