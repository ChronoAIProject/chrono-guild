//! Compact data keeps property order. Only request matching sorts keys.
use std::{collections::HashMap, fmt, sync::Arc};

use serde::{
	Deserialize, Deserializer, Serialize, Serializer,
	de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, value::RawValue};

use crate::Error;

const MAX_INTEGER: f64 = 9_007_199_254_740_991.0;
const DEPTH: usize = 64;

/// Compact JSON text in property order with ECMAScript numbers.
/// Clones share storage. Equality includes property order and the sign of zero.
#[derive(Clone, Eq, PartialEq)]
pub struct Data(Arc<str>);

impl Data {
	/// Check and compact untrusted JSON in one pass. Duplicate keys, invalid
	/// Unicode and numbers outside ±(2^53 - 1) give [Error::InvalidJson].
	/// More than 64 nested containers gives [Error::Depth]. Bound the raw
	/// transport size before calling this function.
	pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
		let mut parser = serde_json::Deserializer::from_slice(bytes);
		let data = Self::read(&mut parser).map_err(|(error, _)| error)?;
		parser.end().map_err(|_| Error::InvalidJson)?;
		Ok(data)
	}

	/// Compact an existing value. A map has already lost any duplicate keys.
	pub fn new(value: &Value) -> Result<Self, Error> {
		Self::read(value).map_err(|(error, _)| error)
	}

	pub fn as_str(&self) -> &str {
		&self.0
	}

	/// Size in UTF-8 bytes, including JSON quotes and escapes.
	#[expect(clippy::len_without_is_empty, reason = "JSON text is never empty")]
	pub fn len(&self) -> usize {
		self.0.len()
	}

	/// Expand into a tree only when the caller needs one.
	pub fn to_json(&self) -> Value {
		serde_json::from_str(&self.0).expect("validated JSON")
	}

	fn read<'de, D: Deserializer<'de>>(parser: D) -> Result<Self, (Error, D::Error)> {
		let mut writer = Writer::default();
		if let Err(e) = writer.deserialize(parser) {
			return Err((if writer.depth > DEPTH { Error::Depth } else { Error::InvalidJson }, e));
		}
		let text = std::str::from_utf8(&writer.bytes).expect("JSON writer emits UTF-8");
		Ok(Self(Arc::from(text)))
	}

	fn canonical(&self) -> Vec<u8> {
		let mut writer = Writer { canonical: true, ..Writer::default() };
		writer.deserialize(&mut serde_json::Deserializer::from_str(&self.0)).expect("validated JSON");
		writer.bytes
	}

	pub(crate) fn matches_args(&self, other: &Self) -> bool {
		self == other || self.canonical() == other.canonical()
	}
}

impl fmt::Debug for Data {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Data").finish_non_exhaustive()
	}
}

impl Serialize for Data {
	fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
		let raw: &RawValue = serde_json::from_str(&self.0).map_err(serde::ser::Error::custom)?;
		raw.serialize(serializer)
	}
}

impl<'de> Deserialize<'de> for Data {
	fn deserialize<D: Deserializer<'de>>(parser: D) -> Result<Self, D::Error> {
		Self::read(parser).map_err(|(_, error)| error)
	}
}

#[derive(Default)]
struct Writer {
	bytes: Vec<u8>,
	depth: usize,
	canonical: bool,
}

impl Writer {
	fn enter<E: de::Error>(&mut self, start: u8) -> Result<(), E> {
		self.depth += 1;
		if self.depth > DEPTH {
			return Err(E::custom("nesting limit"));
		}
		self.bytes.push(start);
		Ok(())
	}
}

impl<'de> DeserializeSeed<'de> for &mut Writer {
	type Value = ();
	fn deserialize<D: Deserializer<'de>>(self, parser: D) -> Result<(), D::Error> {
		parser.deserialize_any(self)
	}
}

impl<'de> Visitor<'de> for &mut Writer {
	type Value = ();
	fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("JSON data")
	}
	fn visit_unit<E>(self) -> Result<(), E> {
		self.bytes.extend_from_slice(b"null");
		Ok(())
	}
	fn visit_bool<E>(self, v: bool) -> Result<(), E> {
		self.bytes.extend_from_slice(if v { b"true" } else { b"false" });
		Ok(())
	}
	fn visit_str<E: de::Error>(self, v: &str) -> Result<(), E> {
		serde_json::to_writer(&mut self.bytes, v).map_err(E::custom)
	}
	fn visit_i64<E: de::Error>(self, v: i64) -> Result<(), E> {
		self.visit_f64(v as f64)
	}
	fn visit_u64<E: de::Error>(self, v: u64) -> Result<(), E> {
		self.visit_f64(v as f64)
	}
	fn visit_f64<E: de::Error>(self, n: f64) -> Result<(), E> {
		if !n.is_finite() || n.abs() > MAX_INTEGER {
			return Err(E::custom("number outside safe range"));
		}
		if !self.canonical && n == 0.0 && n.is_sign_negative() {
			self.bytes.extend_from_slice(b"-0");
		} else {
			self.bytes.extend_from_slice(ryu_js::Buffer::new().format_finite(n).as_bytes());
		}
		Ok(())
	}
	fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
		self.enter(b'[')?;
		while seq.next_element_seed(&mut *self)?.is_some() {
			self.bytes.push(b',');
		}
		if self.bytes.last() == Some(&b',') {
			self.bytes.pop();
		}
		self.bytes.push(b']');
		self.depth -= 1;
		Ok(())
	}
	fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
		self.enter(b'{')?;
		let base = self.bytes.len();
		let mut fields = HashMap::new();
		while let Some(key) = map.next_key::<String>()? {
			if !fields.is_empty() {
				self.bytes.push(b',');
			}
			let start = self.bytes.len() - base;
			self.visit_str(&key)?;
			self.bytes.push(b':');
			map.next_value_seed(&mut *self)?;
			if fields.insert(key, start..self.bytes.len() - base).is_some() {
				return Err(de::Error::custom("duplicate key"));
			}
		}
		if self.canonical && fields.len() > 1 {
			let mut fields: Vec<_> = fields.into_iter().collect();
			fields.sort_unstable_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
			let values = self.bytes.split_off(base);
			for (_, range) in fields {
				if self.bytes.len() > base {
					self.bytes.push(b',');
				}
				self.bytes.extend_from_slice(&values[range]);
			}
		}
		self.bytes.push(b'}');
		self.depth -= 1;
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn canonical_keys_use_utf16_and_numbers_use_ecmascript_spelling() {
		let data = Data::parse(r#"{"":0.000001,"😀":1.2e-7,"a":[-0.0,1.0]}"#.as_bytes()).unwrap();
		assert_eq!(data.canonical(), r#"{"a":[0,1],"😀":1.2e-7,"":0.000001}"#.as_bytes());
	}
}
