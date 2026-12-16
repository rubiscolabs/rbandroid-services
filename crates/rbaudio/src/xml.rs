//! A very small XML reader, enough for the audio policy/effects configuration files (`<volumes>`, `<modules>`,
//! `<effects>`...): elements, attributes, text; comments, processing instructions and a DOCTYPE are skipped,
//! the five predefined entities are decoded. No namespaces (a `xi:include` is just an element named `xi:include`).

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Node {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
    pub text: String,
}

impl Node {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct XmlError(pub String);

impl std::fmt::Display for XmlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "XML error: {}", self.0)
    }
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

pub fn parse(src: &str) -> Result<Node, XmlError> {
    let b = src.as_bytes();
    let mut pos = 0;
    let mut stack: Vec<Node> = vec![];
    let mut root: Option<Node> = None;
    let err = |m: &str, pos: usize| XmlError(format!("{m} at byte {pos}"));
    while pos < b.len() {
        if b[pos] != b'<' {
            let end = src[pos..].find('<').map(|i| pos + i).unwrap_or(b.len());
            if let Some(top) = stack.last_mut() {
                let t = unescape(&src[pos..end]);
                if !t.trim().is_empty() {
                    top.text.push_str(t.trim());
                }
            }
            pos = end;
            continue;
        }
        let rest = &src[pos..];
        if rest.starts_with("<!--") {
            let end = rest.find("-->").ok_or_else(|| err("unterminated comment", pos))?;
            pos += end + 3;
        } else if rest.starts_with("<?") {
            let end = rest.find("?>").ok_or_else(|| err("unterminated processing instruction", pos))?;
            pos += end + 2;
        } else if rest.starts_with("<!") {
            let end = rest.find('>').ok_or_else(|| err("unterminated declaration", pos))?;
            pos += end + 1;
        } else if rest.starts_with("</") {
            let end = rest.find('>').ok_or_else(|| err("unterminated end tag", pos))?;
            let name = rest[2..end].trim();
            let node = stack.pop().ok_or_else(|| err("unexpected end tag", pos))?;
            if node.name != name {
                return Err(err(&format!("end tag {name} does not match {}", node.name), pos));
            }
            match stack.last_mut() {
                Some(p) => p.children.push(node),
                None => root = Some(node),
            }
            pos += end + 1;
        } else {
            // a start tag: find the closing '>' outside quotes
            let mut i = pos + 1;
            let mut quote: Option<u8> = None;
            while i < b.len() {
                match (quote, b[i]) {
                    (None, b'"') | (None, b'\'') => quote = Some(b[i]),
                    (Some(q), c) if c == q => quote = None,
                    (None, b'>') => break,
                    _ => {}
                }
                i += 1;
            }
            if i >= b.len() {
                return Err(err("unterminated start tag", pos));
            }
            let mut inner = &src[pos + 1..i];
            let self_closing = inner.ends_with('/');
            if self_closing {
                inner = &inner[..inner.len() - 1];
            }
            let inner = inner.trim();
            let name_end = inner.find(|c: char| c.is_whitespace()).unwrap_or(inner.len());
            let mut node = Node { name: inner[..name_end].to_string(), ..Default::default() };
            if node.name.is_empty() {
                return Err(err("empty tag name", pos));
            }
            // attributes
            let mut a = inner[name_end..].trim_start();
            while !a.is_empty() {
                let eq = a.find('=').ok_or_else(|| err("attribute without a value", pos))?;
                let key = a[..eq].trim().to_string();
                let v = a[eq + 1..].trim_start();
                let q = v.chars().next().ok_or_else(|| err("missing attribute value", pos))?;
                if q != '"' && q != '\'' {
                    return Err(err("unquoted attribute value", pos));
                }
                let close = v[1..].find(q).ok_or_else(|| err("unterminated attribute value", pos))?;
                node.attrs.push((key, unescape(&v[1..1 + close])));
                a = v[close + 2..].trim_start();
            }
            if self_closing {
                match stack.last_mut() {
                    Some(p) => p.children.push(node),
                    None => root = Some(node),
                }
            } else {
                stack.push(node);
            }
            pos = i + 1;
        }
    }
    if !stack.is_empty() {
        return Err(XmlError(format!("unclosed element {}", stack.last().unwrap().name)));
    }
    root.ok_or_else(|| XmlError("no root element".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_elements_attributes_text_and_skips_noise() {
        let n = parse(
            "<?xml version=\"1.0\"?>\n<!-- a <comment> -->\n<a x=\"1\" y='two &amp; three'>\n <b/>\n <c k=\"v\">text &lt;1&gt;</c>\n<!-- c --></a>",
        )
        .unwrap();
        assert_eq!(n.name, "a");
        assert_eq!(n.attr("x"), Some("1"));
        assert_eq!(n.attr("y"), Some("two & three"));
        assert_eq!(n.children.len(), 2);
        assert_eq!(n.children[0].name, "b");
        assert_eq!(n.children[1].attr("k"), Some("v"));
        assert_eq!(n.children[1].text, "text <1>");
        assert_eq!(n.children_named("c").count(), 1);
    }

    #[test]
    fn errors() {
        assert!(parse("<a><b></a>").is_err());
        assert!(parse("<a>").is_err());
        assert!(parse("").is_err());
        assert!(parse("<a x=1/>").is_err());
        assert!(parse("<a x=\"1/>").is_err());
        assert!(parse("</a>").is_err());
    }

    #[test]
    fn real_config_files_parse() {
        let v = parse(include_str!("../config/audio_policy_volumes.xml")).unwrap();
        assert_eq!(v.name, "volumes");
        assert!(v.children_named("volume").count() > 60);
        let t = parse(include_str!("../config/default_volume_tables.xml")).unwrap();
        assert!(t.children_named("reference").count() >= 12);
    }
}
