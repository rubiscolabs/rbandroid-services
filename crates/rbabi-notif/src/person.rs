//! `android.app.Person` (core/java/android/app/Person.java `writeToParcel`):
//! `writeCharSequence(name)`, `int hasIcon [, Icon]`, `writeString(uri)`, `writeString(key)`,
//! `boolean isImportant`, `boolean isBot`.

use rbbinder::Parcel;

use crate::icon::Icon;
use crate::text::CharSeq;
use crate::util::*;

#[derive(Debug, Clone, PartialEq)]
pub struct Person {
    pub name: Option<CharSeq>,
    pub icon: Option<Icon>,
    pub uri: Option<String>,
    pub key: Option<String>,
    pub is_important: bool,
    pub is_bot: bool,
}

pub const CLASS_NAME: &str = "android.app.Person";

impl Person {
    pub fn named(name: &str) -> Person {
        Person { name: Some(CharSeq::plain(name)), icon: None, uri: None, key: None, is_important: false, is_bot: false }
    }
    pub fn read(p: &mut Parcel) -> AbiResult<Person> {
        let name = CharSeq::read(p)?;
        let icon = if p.read_i32()? != 0 { Some(Icon::read(p)?) } else { None };
        Ok(Person { name, icon, uri: p.read_string16()?, key: p.read_string16()?, is_important: read_bool(p)?, is_bot: read_bool(p)? })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        CharSeq::write(self.name.as_ref(), p);
        match &self.icon {
            None => p.write_i32(0),
            Some(i) => {
                p.write_i32(1);
                i.write(p)?;
            }
        }
        p.write_string16(self.uri.as_deref());
        p.write_string16(self.key.as_deref());
        write_bool(p, self.is_important);
        write_bool(p, self.is_bot);
        Ok(())
    }
}
crate::impl_parcelable!(Person);

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn person_roundtrip() {
        let mut pe = Person::named("Alice");
        pe.key = Some("k".into());
        pe.is_important = true;
        let mut p = Parcel::new();
        pe.write(&mut p).unwrap();
        let b = p.data().to_vec();
        p.rewind();
        let r = Person::read(&mut p).unwrap();
        assert_eq!(r, pe);
        let mut q = Parcel::new();
        r.write(&mut q).unwrap();
        assert_eq!(q.data(), &b[..]);
        assert_eq!(p.data_avail(), 0);
    }
}
