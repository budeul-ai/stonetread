//! A key consists of a literal prefix and zero or more (field, separator) pairs.
//! A separator contains a byte no encoded field can contain, so fields cannot overlap.

use serde_json::Value;

use crate::{Error, Result, check_grant_key};

pub(super) struct Template<'a> {
    prefix: &'a str,
    parts: Vec<(&'a str, &'a str)>,
}

fn plain(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'/' | b'-')
}

impl<'a> Template<'a> {
    pub(super) fn parse(source: &'a str) -> Result<Self> {
        let invalid = || Error::invalid_argument("invalid remember key template");
        let mut fields = source.split('{');
        let prefix = fields.next().ok_or_else(invalid)?;
        if prefix.contains('}')
            || (source.contains('{') && (!prefix.ends_with(':') || prefix.len() < 2))
        {
            return Err(invalid());
        }
        let mut shortest = prefix.to_owned();
        let mut parts = Vec::new();
        let mut fields = fields.peekable();
        while let Some(field) = fields.next() {
            let (name, separator) = field.split_once('}').ok_or_else(invalid)?;
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                || separator.contains('}')
                || (fields.peek().is_some() && separator.bytes().all(|b| plain(b) || b == b'='))
            {
                return Err(invalid());
            }
            shortest.push('x');
            shortest.push_str(separator);
            parts.push((name, separator));
        }
        check_grant_key(&shortest)?;
        Ok(Self { prefix, parts })
    }

    pub(super) fn fields(&self) -> impl Iterator<Item = &'a str> + '_ {
        self.parts.iter().map(|(field, _)| *field)
    }

    pub(super) fn render<'v>(&self, get: impl Fn(&str) -> Option<&'v Value>) -> Option<String> {
        let mut key = self.prefix.to_owned();
        for (field, separator) in &self.parts {
            match get(field)? {
                Value::String(s)
                    if !s.is_empty()
                        && s.len() <= crate::id::MAX_ID_LEN
                        && s.bytes().all(plain) =>
                {
                    key.push_str(s);
                }
                Value::Number(n) if n.is_i64() || n.is_u64() => {
                    key.push_str("i=");
                    key.push_str(&n.to_string());
                }
                Value::Bool(b) => key.push_str(if *b { "b=true" } else { "b=false" }),
                _ => return None,
            }
            key.push_str(separator);
            if key.len() > crate::id::MAX_ID_LEN {
                return None;
            }
        }
        Some(key)
    }
}
