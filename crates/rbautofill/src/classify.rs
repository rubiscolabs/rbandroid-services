//! Which fields of a screen are credentials, and for whom: the neutral "field classification" of the Rubisco provider
//! (autofill hints, `inputType`, the HTML attributes of a web view, the id names) and the query built from it.

use crate::model::*;

/// `View.AUTOFILL_HINT_*` and the `autocomplete` tokens of HTML.
pub fn kind_of_hint(h: &str) -> Option<FieldKind> {
    match h.to_ascii_lowercase().as_str() {
        "username" | "autofill_hint_username" | "loginid" | "nickname" => Some(FieldKind::Username),
        "emailaddress" | "email" | "webemailaddress" => Some(FieldKind::Email),
        "password" | "current-password" | "current_password" => Some(FieldKind::Password),
        "newpassword" | "new-password" | "new_password" => Some(FieldKind::NewPassword),
        "smsotpcode" | "one-time-code" | "onetimecode" | "otp" | "2fa" => Some(FieldKind::Otp),
        _ => None,
    }
}

/// `InputType`: class text (1) with variation password 0x80 / visible password 0x90 / web password 0xe0, number password 0x10 of class number (2).
fn kind_of_input_type(t: i32) -> Option<FieldKind> {
    let class = t & 0xf;
    let var = t & 0xff0;
    match class {
        1 => match var {
            0x80 | 0x90 | 0xe0 => Some(FieldKind::Password),
            0x20 | 0xd0 => Some(FieldKind::Email),
            _ => None,
        },
        2 if var == 0x10 => Some(FieldKind::Password),
        _ => None,
    }
}

fn kind_of_names(n: &ViewNode) -> Option<FieldKind> {
    for s in [n.id_entry.as_deref(), n.hint_id_entry.as_deref(), n.text_id_entry.as_deref()].into_iter().flatten() {
        let l = s.to_ascii_lowercase();
        if l.contains("password") || l.contains("passwd") || l.ends_with("_pwd") || l == "pwd" {
            return Some(FieldKind::Password);
        }
        if l.contains("username") || l.contains("user_name") || l.contains("login") || l == "user" {
            return Some(FieldKind::Username);
        }
        if l.contains("email") {
            return Some(FieldKind::Email);
        }
    }
    None
}

/// The kind of one node, strongest evidence first: explicit hints, the HTML `autocomplete` / `type`, `inputType`, names.
pub fn classify(n: &ViewNode) -> Option<FieldKind> {
    n.autofill_id?;
    for h in n.hints() {
        if let Some(k) = kind_of_hint(h) {
            return Some(k);
        }
    }
    if let Some(html) = &n.html_info {
        if let Some(ac) = html.attr("autocomplete") {
            for tok in ac.split_whitespace() {
                if let Some(k) = kind_of_hint(tok) {
                    return Some(k);
                }
            }
        }
        match html.attr("type").map(|t| t.to_ascii_lowercase()).as_deref() {
            Some("password") => return Some(FieldKind::Password),
            Some("email") => return Some(FieldKind::Email),
            _ => {}
        }
        if let Some(name) = html.attr("name").or_else(|| html.attr("id")) {
            let l = name.to_ascii_lowercase();
            if l.contains("user") || l.contains("login") {
                return Some(FieldKind::Username);
            }
            if l.contains("pass") {
                return Some(FieldKind::Password);
            }
            if l.contains("email") {
                return Some(FieldKind::Email);
            }
        }
    }
    if let Some(k) = kind_of_input_type(n.input_type) {
        return Some(k);
    }
    // names are weak evidence: only for editable text (a `TextView` titled "Password" is a label)
    if n.class_name.as_deref().is_some_and(|c| c.ends_with("EditText") || c.ends_with("TextInputEditText")) {
        return kind_of_names(n);
    }
    None
}

/// One classified field of the screen.
#[derive(Clone, Debug, PartialEq)]
pub struct ClassifiedField {
    pub id: AutofillId,
    pub kind: FieldKind,
    pub focused: bool,
    pub node_hint: Option<String>,
}

/// What the Rubisco providers are asked: who is asking (the app, and the web domain a web view reports) and which
/// credential fields there are.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct CredQuery {
    pub package: String,
    pub web_domain: Option<String>,
    pub web_scheme: Option<String>,
    pub fields: Vec<ClassifiedField>,
    pub focused: Option<AutofillId>,
    pub locale: Option<String>,
}

impl CredQuery {
    pub fn has(&self, f: impl Fn(FieldKind) -> bool) -> bool {
        self.fields.iter().any(|x| f(x.kind))
    }
    pub fn is_credential_form(&self) -> bool {
        !self.fields.is_empty()
    }
    pub fn wants_new_password(&self) -> bool {
        self.fields.iter().any(|f| f.kind == FieldKind::NewPassword)
    }
    /// What the providers match on: the web domain, else `android:<package>`.
    pub fn matching_key(&self) -> String {
        match &self.web_domain {
            Some(d) => d.clone(),
            None => format!("android:{}", self.package),
        }
    }
    pub fn field_ids(&self, f: impl Fn(FieldKind) -> bool) -> Vec<AutofillId> {
        self.fields.iter().filter(|x| f(x.kind)).map(|x| x.id).collect()
    }
}

/// Builds the query for `package` from a structure: all classified fields of the visible nodes; the web domain is the
/// first one reported by a node that holds a credential field or an ancestor of it.
pub fn build_query(package: &str, s: &Structure, focused: Option<AutofillId>) -> CredQuery {
    let mut q = CredQuery { package: package.to_string(), focused, ..Default::default() };
    fn walk(n: &ViewNode, q: &mut CredQuery, inherited: &(Option<String>, Option<String>), locale: &mut Option<String>) {
        if !n.visible() {
            return;
        }
        let here = (n.web_domain.clone().or_else(|| inherited.0.clone()), n.web_scheme.clone().or_else(|| inherited.1.clone()));
        if let Some(kind) = classify(n) {
            if q.web_domain.is_none() {
                q.web_domain = here.0.clone();
                q.web_scheme = here.1.clone();
            }
            if locale.is_none() {
                *locale = n.locale_tags.clone();
            }
            let id = n.autofill_id.unwrap();
            q.fields.push(ClassifiedField { id, kind, focused: n.is_focused() || q.focused.map(|f| f.key()) == Some(id.key()), node_hint: n.hints().next().map(str::to_string) });
        }
        for c in &n.children {
            walk(c, q, &here, locale);
        }
    }
    let mut locale = None;
    for w in &s.windows {
        walk(&w.root, &mut q, &(None, None), &mut locale);
    }
    q.locale = locale;
    q
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(id: i32, hint: Option<&str>, input_type: i32) -> ViewNode {
        ViewNode {
            class_name: Some("android.widget.EditText".into()),
            autofill_id: Some(AutofillId::view(id)),
            autofill_hints: hint.map(|h| vec![Some(h.to_string())]),
            input_type,
            ..Default::default()
        }
    }

    #[test]
    fn hints_win_over_input_type() {
        assert_eq!(classify(&edit(1, Some("username"), 0x81)), Some(FieldKind::Username));
        assert_eq!(classify(&edit(2, Some("password"), 1)), Some(FieldKind::Password));
        assert_eq!(classify(&edit(3, Some("newPassword"), 1)), Some(FieldKind::NewPassword));
        assert_eq!(classify(&edit(4, Some("smsOTPCode"), 1)), Some(FieldKind::Otp));
        assert_eq!(classify(&edit(5, Some("emailAddress"), 1)), Some(FieldKind::Email));
        assert_eq!(classify(&edit(6, Some("creditCardNumber"), 2)), None);
    }

    #[test]
    fn input_type_variations() {
        assert_eq!(classify(&edit(1, None, 0x81)), Some(FieldKind::Password)); // textPassword
        assert_eq!(classify(&edit(1, None, 0xe1)), Some(FieldKind::Password)); // webPassword
        assert_eq!(classify(&edit(1, None, 0x91)), Some(FieldKind::Password)); // visiblePassword
        assert_eq!(classify(&edit(1, None, 0x12)), Some(FieldKind::Password)); // numberPassword
        assert_eq!(classify(&edit(1, None, 0x21)), Some(FieldKind::Email));
        assert_eq!(classify(&edit(1, None, 1)), None);
    }

    #[test]
    fn html_and_names() {
        let mut n = edit(1, None, 1);
        n.html_info = Some(HtmlInfo { tag: "input".into(), attributes: vec![("type".into(), "password".into())] });
        assert_eq!(classify(&n), Some(FieldKind::Password));
        let mut n = edit(1, None, 1);
        n.html_info = Some(HtmlInfo { tag: "input".into(), attributes: vec![("autocomplete".into(), "section-x username".into())] });
        assert_eq!(classify(&n), Some(FieldKind::Username));
        let mut n = edit(1, None, 1);
        n.id_entry = Some("login_password".into());
        assert_eq!(classify(&n), Some(FieldKind::Password));
        // a label is not a field
        let mut n = edit(1, None, 1);
        n.class_name = Some("android.widget.TextView".into());
        n.id_entry = Some("password_label".into());
        assert_eq!(classify(&n), None);
        // no autofill id: not fillable
        let mut n = edit(1, Some("password"), 1);
        n.autofill_id = None;
        assert_eq!(classify(&n), None);
    }

    #[test]
    fn query_collects_fields_domain_and_skips_invisible() {
        let mut user = edit(1, Some("username"), 1);
        user.web_domain = Some("example.com".into());
        user.flags = node_flags::FOCUSED;
        let pass = edit(2, Some("password"), 0x81);
        let mut hidden = edit(3, Some("password"), 0x81);
        hidden.flags = node_flags::GONE;
        let root = ViewNode { children: vec![user, pass, hidden], ..Default::default() };
        let s = Structure { windows: vec![WindowNode { x: 0, y: 0, width: 1, height: 1, title: None, display_id: 0, root }], ..Default::default() };
        let q = build_query("org.example", &s, None);
        assert_eq!(q.fields.len(), 2);
        assert_eq!(q.web_domain.as_deref(), Some("example.com"));
        assert!(q.fields[0].focused && !q.fields[1].focused);
        assert_eq!(q.matching_key(), "example.com");
        assert_eq!(q.field_ids(FieldKind::is_password), vec![AutofillId::view(2)]);
        let q2 = build_query("org.example", &Structure::default(), None);
        assert!(!q2.is_credential_form());
        assert_eq!(q2.matching_key(), "android:org.example");
    }
}
