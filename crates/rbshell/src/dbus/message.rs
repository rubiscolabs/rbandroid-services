//! D-Bus messages: header fields, framing, encode / decode.

use super::marshal::{signature_of, MarshalError, Reader, Type, Value, Writer};

pub const METHOD_CALL: u8 = 1;
pub const METHOD_RETURN: u8 = 2;
pub const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;

pub const FLAG_NO_REPLY_EXPECTED: u8 = 0x1;
pub const FLAG_NO_AUTO_START: u8 = 0x2;

const F_PATH: u8 = 1;
const F_INTERFACE: u8 = 2;
const F_MEMBER: u8 = 3;
const F_ERROR_NAME: u8 = 4;
const F_REPLY_SERIAL: u8 = 5;
const F_DESTINATION: u8 = 6;
const F_SENDER: u8 = 7;
const F_SIGNATURE: u8 = 8;
const F_UNIX_FDS: u8 = 9;

/// The spec allows 128 MiB; we refuse more than this (a picture in a notification hint is the biggest thing we send).
pub const MAX_MESSAGE: usize = 64 << 20;

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub kind: u8,
    pub flags: u8,
    pub serial: u32,
    pub path: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub error_name: Option<String>,
    pub reply_serial: Option<u32>,
    pub destination: Option<String>,
    pub sender: Option<String>,
    pub body: Vec<Value>,
}

impl Message {
    fn blank(kind: u8) -> Message {
        Message {
            kind,
            flags: 0,
            serial: 0,
            path: None,
            interface: None,
            member: None,
            error_name: None,
            reply_serial: None,
            destination: None,
            sender: None,
            body: vec![],
        }
    }

    pub fn method_call(destination: &str, path: &str, interface: &str, member: &str) -> Message {
        let mut m = Message::blank(METHOD_CALL);
        m.destination = Some(destination.into());
        m.path = Some(path.into());
        m.interface = Some(interface.into());
        m.member = Some(member.into());
        m
    }

    pub fn signal(path: &str, interface: &str, member: &str) -> Message {
        let mut m = Message::blank(SIGNAL);
        m.path = Some(path.into());
        m.interface = Some(interface.into());
        m.member = Some(member.into());
        m
    }

    pub fn method_return(to: &Message) -> Message {
        let mut m = Message::blank(METHOD_RETURN);
        m.reply_serial = Some(to.serial);
        m.destination = to.sender.clone();
        m.flags = FLAG_NO_REPLY_EXPECTED;
        m
    }

    pub fn error(to: &Message, name: &str, text: &str) -> Message {
        let mut m = Message::blank(ERROR);
        m.reply_serial = Some(to.serial);
        m.destination = to.sender.clone();
        m.error_name = Some(name.into());
        m.flags = FLAG_NO_REPLY_EXPECTED;
        if !text.is_empty() {
            m.body = vec![Value::s(text)];
        }
        m
    }

    pub fn with_body(mut self, body: Vec<Value>) -> Message {
        self.body = body;
        self
    }
    pub fn no_reply(mut self) -> Message {
        self.flags |= FLAG_NO_REPLY_EXPECTED;
        self
    }
    pub fn no_auto_start(mut self) -> Message {
        self.flags |= FLAG_NO_AUTO_START;
        self
    }

    pub fn signature(&self) -> String {
        signature_of(&self.body)
    }

    /// Wire bytes, little endian, with `serial`.
    pub fn encode(&self, serial: u32) -> Result<Vec<u8>, MarshalError> {
        let sig = self.signature();
        let mut body = Writer::new();
        for v in &self.body {
            body.value(v)?;
        }
        let body = body.buf;
        if body.len() > MAX_MESSAGE {
            return Err(MarshalError("message too large".into()));
        }

        let mut w = Writer::new();
        w.u8(b'l');
        w.u8(self.kind);
        w.u8(self.flags);
        w.u8(1);
        w.u32(body.len() as u32);
        w.u32(serial);
        // header fields: a(yv)
        let mut fields: Vec<Value> = vec![];
        let mut add = |code: u8, v: Value| fields.push(Value::Struct(vec![Value::Byte(code), Value::variant(v)]));
        if let Some(p) = &self.path {
            add(F_PATH, Value::ObjectPath(p.clone()));
        }
        if let Some(i) = &self.interface {
            add(F_INTERFACE, Value::s(i.clone()));
        }
        if let Some(m) = &self.member {
            add(F_MEMBER, Value::s(m.clone()));
        }
        if let Some(e) = &self.error_name {
            add(F_ERROR_NAME, Value::s(e.clone()));
        }
        if let Some(r) = self.reply_serial {
            add(F_REPLY_SERIAL, Value::U32(r));
        }
        if let Some(d) = &self.destination {
            add(F_DESTINATION, Value::s(d.clone()));
        }
        if let Some(s) = &self.sender {
            add(F_SENDER, Value::s(s.clone()));
        }
        if !sig.is_empty() {
            add(F_SIGNATURE, Value::Signature(sig));
        }
        let arr = Value::Array(Type::Struct(vec![Type::Byte, Type::Variant]), fields);
        w.value(&arr)?;
        w.pad(8);
        w.buf.extend_from_slice(&body);
        Ok(w.buf)
    }

    /// Decodes one complete message (`data` = exactly [`frame_len`] bytes).
    pub fn decode(data: &[u8]) -> Result<Message, MarshalError> {
        if data.len() < 16 {
            return Err(MarshalError("message shorter than its fixed header".into()));
        }
        let big = match data[0] {
            b'l' => false,
            b'B' => true,
            _ => return Err(MarshalError("bad endianness byte".into())),
        };
        if data[3] != 1 {
            return Err(MarshalError("unsupported protocol version".into()));
        }
        let mut r = Reader::new(data, 4, big);
        let body_len = r.u32()? as usize;
        let serial = r.u32()?;
        let hdr_ty = Type::parse_all("a(yv)")?;
        let fields = r.value(&hdr_ty[0])?;
        let body_start = r.pos.div_ceil(8) * 8;
        if body_start.checked_add(body_len) != Some(data.len()) {
            return Err(MarshalError("body length does not match the frame".into()));
        }
        let mut m = Message::blank(data[1]);
        m.flags = data[2];
        m.serial = serial;
        let mut sig = String::new();
        for f in fields.as_array().unwrap_or(&[]) {
            let Value::Struct(kv) = f else { continue };
            let (Some(Value::Byte(code)), Some(Value::Variant(v))) = (kv.first(), kv.get(1)) else { continue };
            match (*code, &**v) {
                (F_PATH, Value::ObjectPath(s)) => m.path = Some(s.clone()),
                (F_INTERFACE, Value::Str(s)) => m.interface = Some(s.clone()),
                (F_MEMBER, Value::Str(s)) => m.member = Some(s.clone()),
                (F_ERROR_NAME, Value::Str(s)) => m.error_name = Some(s.clone()),
                (F_REPLY_SERIAL, Value::U32(n)) => m.reply_serial = Some(*n),
                (F_DESTINATION, Value::Str(s)) => m.destination = Some(s.clone()),
                (F_SENDER, Value::Str(s)) => m.sender = Some(s.clone()),
                (F_SIGNATURE, Value::Signature(s)) => sig = s.clone(),
                (F_UNIX_FDS, _) => {}
                _ => {}
            }
        }
        match m.kind {
            METHOD_CALL if m.path.is_none() || m.member.is_none() => return Err(MarshalError("method call without path or member".into())),
            SIGNAL if m.path.is_none() || m.interface.is_none() || m.member.is_none() => return Err(MarshalError("signal without path, interface or member".into())),
            METHOD_RETURN if m.reply_serial.is_none() => return Err(MarshalError("method return without reply serial".into())),
            ERROR if m.reply_serial.is_none() || m.error_name.is_none() => return Err(MarshalError("error without reply serial or name".into())),
            _ => {}
        }
        let types = Type::parse_all(&sig)?;
        let mut br = Reader::new(data, body_start, big);
        for t in &types {
            m.body.push(br.value(t)?);
        }
        if br.pos != data.len() {
            return Err(MarshalError("trailing bytes after the body".into()));
        }
        Ok(m)
    }
}

/// How many bytes the message that starts `head` (at least 16 bytes) occupies; `Err` if it is malformed
/// or too large.
pub fn frame_len(head: &[u8]) -> Result<usize, MarshalError> {
    if head.len() < 16 {
        return Err(MarshalError("need 16 bytes".into()));
    }
    let big = match head[0] {
        b'l' => false,
        b'B' => true,
        _ => return Err(MarshalError("bad endianness byte".into())),
    };
    let rd = |o: usize| -> u32 {
        let b: [u8; 4] = head[o..o + 4].try_into().unwrap();
        if big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) }
    };
    let body = rd(4) as usize;
    let hdr = rd(12) as usize;
    if hdr > 1 << 20 {
        return Err(MarshalError("header fields too long".into()));
    }
    let total = (16 + hdr).div_ceil(8) * 8 + body;
    if total > MAX_MESSAGE {
        return Err(MarshalError("message too large".into()));
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_call_golden() {
        // org.freedesktop.DBus.Hello with serial 1, as every libdbus client sends it:
        let m = Message::method_call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "Hello");
        let b = m.encode(1).unwrap();
        // fixed: 'l' 1 0 1, body 0, serial 1
        assert_eq!(&b[..12], &[b'l', 1, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0]);
        // first header field: path (code 1, variant "o"), string length 21
        let alen = u32::from_le_bytes(b[12..16].try_into().unwrap()) as usize;
        assert_eq!(b.len(), (16 + alen).div_ceil(8) * 8);
        assert_eq!(&b[16..24], &[1, 1, b'o', 0, 21, 0, 0, 0]);
        assert_eq!(frame_len(&b).unwrap(), b.len());
        let d = Message::decode(&b).unwrap();
        assert_eq!(d.member.as_deref(), Some("Hello"));
        assert_eq!(d.destination.as_deref(), Some("org.freedesktop.DBus"));
        assert_eq!(d.serial, 1);
    }

    #[test]
    fn round_trip_with_body_and_errors() {
        let m = Message::method_call(":1.5", "/com/rubisco/Shell/Keyboard", "com.rubisco.Shell.Keyboard", "ShowForApp")
            .with_body(vec![Value::s("waydroid."), Value::s("normal")]);
        let b = m.encode(77).unwrap();
        let d = Message::decode(&b).unwrap();
        assert_eq!(d.body, m.body);
        assert_eq!(d.signature(), "ss");
        let mut call = d.clone();
        call.sender = Some(":1.9".into());
        let e = Message::error(&call, "org.freedesktop.DBus.Error.UnknownMethod", "nope");
        let e2 = Message::decode(&e.encode(3).unwrap()).unwrap();
        assert_eq!(e2.kind, ERROR);
        assert_eq!(e2.reply_serial, Some(77));
        assert_eq!(e2.destination.as_deref(), Some(":1.9"));
        assert_eq!(e2.body, vec![Value::s("nope")]);
    }

    #[test]
    fn malformed_messages_are_refused() {
        let m = Message::signal("/a", "a.b", "C").with_body(vec![Value::U32(1)]);
        let b = m.encode(1).unwrap();
        // truncated
        assert!(Message::decode(&b[..b.len() - 1]).is_err());
        // a signal without a member
        let mut bad = Message::signal("/a", "a.b", "C");
        bad.member = None;
        assert!(Message::decode(&bad.encode(1).unwrap()).is_err());
        // bad endianness
        let mut b2 = b.clone();
        b2[0] = b'x';
        assert!(Message::decode(&b2).is_err());
        assert!(frame_len(&b2).is_err());
        // random garbage never panics
        let mut x = 0x9E3779B97F4A7C15u64;
        for _ in 0..3000 {
            let mut g = vec![0u8; 16 + (x as usize % 90)];
            for v in &mut g {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *v = x as u8;
            }
            g[0] = b'l';
            g[3] = 1;
            let _ = Message::decode(&g);
        }
    }
}
