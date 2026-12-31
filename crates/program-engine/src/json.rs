//! The wire format keeps ECMAScript property order. Only request comparison
//! uses RFC 8785 order and number formatting.
use std::{cell::Cell, fmt, io};

use serde::{
	Deserialize, Deserializer,
	de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
};

use crate::Error;

pub type Json = serde_json::Value;
const MAX_INTEGER: f64 = 9_007_199_254_740_991.0;
const DEPTH: usize = 64;

/// Parse untrusted JSON before turning it into a map, which would lose
/// duplicate keys. Bound raw message sizes at the transport as well.
pub fn parse_json(bytes: &[u8]) -> Result<Json, Error> {
	let mut parser = serde_json::Deserializer::from_slice(bytes);
	let overflow = Cell::new(false);
	let result = Strict { depth: 0, overflow: &overflow }.deserialize(&mut parser);
	let value = result.map_err(|_| if overflow.get() { Error::Depth } else { Error::InvalidJson })?;
	parser.end().map_err(|_| Error::InvalidJson)?;
	Ok(value)
}

// Apply the same checks when a host deserializes an entire history directly.
pub(crate) fn data<'de, D: Deserializer<'de>>(parser: D) -> Result<Json, D::Error> {
	Strict { depth: 0, overflow: &Cell::new(false) }.deserialize(parser)
}

pub(crate) fn answer<'de, D: Deserializer<'de>>(parser: D) -> Result<Result<Json, Json>, D::Error> {
	#[derive(Deserialize)]
	struct Payload(#[serde(deserialize_with = "data")] Json);
	Ok(Result::<Payload, Payload>::deserialize(parser)?.map(|v| v.0).map_err(|v| v.0))
}

#[derive(Clone, Copy)]
struct Strict<'a> {
	depth: usize,
	overflow: &'a Cell<bool>,
}

impl<'a> Strict<'a> {
	fn child<E: de::Error>(self) -> Result<Self, E> {
		if self.depth == DEPTH {
			self.overflow.set(true);
			return Err(E::custom("nesting limit"));
		}
		Ok(Self { depth: self.depth + 1, ..self })
	}
}

impl<'de> DeserializeSeed<'de> for Strict<'_> {
	type Value = Json;
	fn deserialize<D: de::Deserializer<'de>>(self, parser: D) -> Result<Json, D::Error> {
		parser.deserialize_any(self)
	}
}

impl<'de> Visitor<'de> for Strict<'_> {
	type Value = Json;
	fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("JSON data")
	}
	fn visit_unit<E>(self) -> Result<Json, E> {
		Ok(Json::Null)
	}
	fn visit_bool<E>(self, v: bool) -> Result<Json, E> {
		Ok(v.into())
	}
	fn visit_str<E>(self, v: &str) -> Result<Json, E> {
		Ok(v.into())
	}
	fn visit_i64<E: de::Error>(self, v: i64) -> Result<Json, E> {
		check(v as f64).map_err(E::custom)?;
		Ok(v.into())
	}
	fn visit_u64<E: de::Error>(self, v: u64) -> Result<Json, E> {
		check(v as f64).map_err(E::custom)?;
		Ok(v.into())
	}
	fn visit_f64<E: de::Error>(self, v: f64) -> Result<Json, E> {
		check(v).map_err(E::custom)?;
		Ok(v.into())
	}
	fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
		let child = self.child()?;
		let mut items = Vec::new();
		while let Some(v) = seq.next_element_seed(child)? {
			items.push(v);
		}
		Ok(Json::Array(items))
	}
	fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
		let child = self.child()?;
		let mut items = serde_json::Map::new();
		while let Some(key) = map.next_key::<String>()? {
			if items.contains_key(&key) {
				return Err(de::Error::custom("duplicate key"));
			}
			items.insert(key, map.next_value_seed(child)?);
		}
		Ok(Json::Object(items))
	}
}

fn check(n: f64) -> Result<(), Error> {
	if n.abs() <= MAX_INTEGER { Ok(()) } else { Err(Error::InvalidJson) }
}

pub(crate) fn encode(value: &Json, limit: usize, too_large: Error, canonical: bool) -> Result<Vec<u8>, Error> {
	let mut encoder = Encoder { bytes: Vec::new(), limit, too_large, canonical };
	encoder.value(value, 0)?;
	Ok(encoder.bytes)
}

struct Encoder {
	bytes: Vec<u8>,
	limit: usize,
	too_large: Error,
	canonical: bool,
}

impl io::Write for Encoder {
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		self.push(buf).map_err(|_| io::ErrorKind::WriteZero)?;
		Ok(buf.len())
	}
	fn flush(&mut self) -> io::Result<()> {
		Ok(())
	}
}

impl Encoder {
	fn push(&mut self, bytes: &[u8]) -> Result<(), Error> {
		if bytes.len() > self.limit - self.bytes.len() {
			return Err(self.too_large.clone());
		}
		self.bytes.extend_from_slice(bytes);
		Ok(())
	}

	fn string(&mut self, s: &str) -> Result<(), Error> {
		if s.len() > self.limit - self.bytes.len() {
			return Err(self.too_large.clone());
		}
		serde_json::to_writer(&mut *self, s).map_err(|_| self.too_large.clone())
	}

	fn value(&mut self, value: &Json, depth: usize) -> Result<(), Error> {
		match value {
			Json::Null => self.push(b"null"),
			Json::Bool(b) => self.push(if *b { b"true" } else { b"false" }),
			Json::String(s) => self.string(s),
			Json::Number(n) => {
				let n = n.as_f64().ok_or(Error::InvalidJson)?;
				check(n)?;
				if !self.canonical && n == 0.0 && n.is_sign_negative() {
					return self.push(b"-0");
				}
				self.push(ryu_js::Buffer::new().format_finite(n).as_bytes())
			}
			_ if depth == DEPTH => Err(Error::Depth),
			Json::Array(items) => {
				self.push(b"[")?;
				for (i, v) in items.iter().enumerate() {
					if i != 0 {
						self.push(b",")?;
					}
					self.value(v, depth + 1)?;
				}
				self.push(b"]")
			}
			Json::Object(items) => {
				self.push(b"{")?;
				// Bound both allocation and key comparisons before sorting.
				let mut left = self.limit - self.bytes.len();
				for k in items.keys() {
					left = left.checked_sub(k.len() + 4).ok_or_else(|| self.too_large.clone())?;
				}
				let mut fields: Vec<_> = items.iter().collect();
				if self.canonical {
					fields.sort_unstable_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
				}
				for (i, (k, v)) in fields.into_iter().enumerate() {
					if i != 0 {
						self.push(b",")?;
					}
					self.string(k)?;
					self.push(b":")?;
					self.value(v, depth + 1)?;
				}
				self.push(b"}")
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn canonical_keys_use_utf16_and_numbers_use_ecmascript_spelling() {
		let data = parse_json(r#"{"":0.000001,"😀":1.2e-7,"a":[-0.0,1.0]}"#.as_bytes()).unwrap();
		let bytes = encode(&data, 128, Error::OutputSize, true).unwrap();
		assert_eq!(bytes, r#"{"a":[0,1],"😀":1.2e-7,"":0.000001}"#.as_bytes());
	}
}
