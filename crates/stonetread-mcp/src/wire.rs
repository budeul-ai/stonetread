//! Validate JSON object keys before decoding through rmcp's typed messages. Its
//! extensible fields use JSON maps, which otherwise silently keep the last value.
use std::collections::HashSet;

use serde::Deserializer;
use serde::de::{DeserializeOwned, DeserializeSeed, Error as _, MapAccess, SeqAccess, Visitor};

// The HTTP reader bounds the body or event before this pass. Also bound the
// index of keys retained by nested objects, even for a body full of tiny keys.
// Finishing an object releases its keys; arrays do not grow the index.
const MAX_LIVE_KEYS: usize = 65_536;

pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    if !valid(bytes) {
        return None;
    }
    serde_json::from_slice(bytes).ok()
}

// Keep the original bytes for typed deserialization. No second JSON tree, user
// supplied keys, or parser diagnostics are carried past the check.
pub(crate) fn valid(bytes: &[u8]) -> bool {
    let mut parser = serde_json::Deserializer::from_slice(bytes);
    let mut budget = Keys(MAX_LIVE_KEYS);
    budget.deserialize(&mut parser).is_ok() && parser.end().is_ok()
}

struct Keys(usize);

impl<'de> DeserializeSeed<'de> for &mut Keys {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, parser: D) -> Result<(), D::Error> {
        parser.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for &mut Keys {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an unambiguous JSON message")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
        let mut names = HashSet::new();
        let before = self.0;
        while let Some(name) = map.next_key::<String>()? {
            if self.0 == 0 || !names.insert(name) {
                return Err(M::Error::custom("ambiguous or oversized MCP object"));
            }
            self.0 -= 1;
            map.next_value_seed(&mut *self)?;
        }
        self.0 = before;
        Ok(())
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut sequence: S) -> Result<(), S::Error> {
        while sequence.next_element_seed(&mut *self)?.is_some() {}
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_keys_are_compared_decoded_within_one_object() {
        for bad in [
            r#"{"id":1,"id":1}"#,
            r#"{"value":[{},{"name":true,"\u006Eame":false}]}"#,
            r#"{"error":{"code":-1,"details":{"a/b":1,"a\/b":2}}}"#,
            r#"{"☀":0,"\u2600":1}"#,
            r#"{"🎨":0,"\ud83c\udfa8":1}"#,
            r#"{"one":1} {"two":2}"#,
        ] {
            assert!(!valid(bad.as_bytes()));
        }
        let allowed = concat!(
            r#"{"id":1,"Id":2,"items":[{"id":1},{"id":2}],"#,
            r#""data":[null,-5,0.2,true,false,"{\"x\":1,\"x\":2}"]}"#
        );
        assert!(valid(allowed.as_bytes()));
    }

    #[test]
    fn key_budget_is_shared_across_open_objects_and_released_between_siblings() {
        let fields = (0..MAX_LIVE_KEYS)
            .map(|n| format!(r#""{n}":0"#))
            .collect::<Vec<_>>()
            .join(",");
        assert!(valid(format!("[{{{fields}}},{{{fields}}}]").as_bytes()));
        assert!(!valid(format!(r#"{{"parent":{{{fields}}}}}"#).as_bytes()));
    }
}
