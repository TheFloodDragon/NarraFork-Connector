//! Bound work before allocating a JSON tree. A duplicate member, including one in
//! an ignored subtree, must not change which scope or payload the reader sees.
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;

use super::{Result, WireError};

pub(super) const PAGE_BYTES: usize = 8 * 1024 * 1024;
pub(super) const FRAME_BYTES: usize = 2 * 1024 * 1024;
const MAX_NODES: usize = 100_000;
const MAX_DEPTH: usize = 48;
const MAX_KEY: usize = 256;

struct Budget {
    left: usize,
    exceeded: bool,
}

impl Budget {
    fn limit<E: de::Error>(&mut self) -> E {
        self.exceeded = true;
        E::custom("limit")
    }
}

struct Node<'a> {
    budget: &'a mut Budget,
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for Node<'_> {
    type Value = Value;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Value, D::Error> {
        if self.depth > MAX_DEPTH || self.budget.left == 0 {
            return Err(self.budget.limit());
        }
        self.budget.left -= 1;
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Node<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bounded JSON")
    }
    fn visit_unit<E: de::Error>(self) -> std::result::Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> std::result::Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<Value, E> {
        serde_json::Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| E::custom("number"))
    }
    fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }
    fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Value, E> {
        Ok(Value::String(v))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(v) = seq.next_element_seed(Node {
            budget: self.budget,
            depth: self.depth + 1,
        })? {
            out.push(v);
        }
        Ok(Value::Array(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(k) = map.next_key::<String>()? {
            if k.len() > MAX_KEY {
                return Err(self.budget.limit());
            }
            if out.contains_key(&k) {
                return Err(de::Error::custom("duplicate"));
            }
            let v = map.next_value_seed(Node {
                budget: self.budget,
                depth: self.depth + 1,
            })?;
            out.insert(k, v);
        }
        Ok(Value::Object(out))
    }
}

pub(super) fn parse(raw: &[u8], cap: usize) -> Result<Value> {
    if raw.len() > cap {
        return Err(WireError::TooLarge);
    }
    let mut budget = Budget {
        left: MAX_NODES,
        exceeded: false,
    };
    let mut de = serde_json::Deserializer::from_slice(raw);
    let v = Node {
        budget: &mut budget,
        depth: 0,
    }
    .deserialize(&mut de)
    .map_err(|_| {
        if budget.exceeded {
            WireError::TooLarge
        } else {
            WireError::Malformed
        }
    })?;
    de.end().map_err(|_| WireError::Malformed)?;
    if !v.is_object() {
        return Err(WireError::Malformed);
    }
    Ok(v)
}
