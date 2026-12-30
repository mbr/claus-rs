//! Reject ambiguous nested fields before dispatching on a record's type.

use std::fmt;

use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};

/// A JSON value in which every object key occurs exactly once.
///
/// Normal `Value` deserialization silently keeps the last value. In particular,
/// a duplicated path or permission decision must never reach an approval UI.
pub(super) struct Unique(pub Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(UniqueVisitor).map(Self)
    }
}

impl Unique {
    /// Rejects arrays and other non-object control payloads.
    pub(super) fn object(self) -> serde_json::Result<Map<String, Value>> {
        match self.0 {
            Value::Object(object) => Ok(object),
            _ => Err(serde_json::Error::custom("expected a JSON object")),
        }
    }
}

/// Validates tool arguments even when decoding a permission prompt directly.
pub(super) fn arguments<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Map<String, Value>, D::Error> {
    Unique::deserialize(deserializer)?
        .object()
        .map_err(D::Error::custom)
}

/// Builds the dispatch tree without losing duplicate keys in nested objects.
struct UniqueVisitor;

impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("unambiguous JSON")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut object = Map::new();
        while let Some((key, Unique(value))) = map.next_entry()? {
            if object.insert(key, value).is_some() {
                return Err(A::Error::custom("duplicate object key"));
            }
        }
        // Downstream crates can enable `serde_json` features via unification.
        // Never reinterpret a string as embedded JSON in a later `from_value`.
        if object.contains_key("$serde_json::private::RawValue") {
            return Err(A::Error::custom("reserved raw JSON field"));
        }
        // With `arbitrary_precision`, serde_json delivers decimals to visitors
        // as a one-entry map. Let its own number decoder validate the payload.
        if object.contains_key("$serde_json::private::Number") {
            if object.len() != 1 {
                return Err(A::Error::custom("ambiguous number representation"));
            }
            return serde_json::Number::deserialize(Value::Object(object))
                .map(Value::Number)
                .map_err(A::Error::custom);
        }
        Ok(Value::Object(object))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut array = Vec::new();
        while let Some(Unique(value)) = seq.next_element()? {
            array.push(value);
        }
        Ok(Value::Array(array))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }
}
