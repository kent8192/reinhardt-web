//! Ordered path parameter storage.
//!
//! `PathParams` preserves the order in which path parameters appear in the URL
//! pattern, which is essential for correct tuple-based extraction such as
//! `Path<(T1, T2)>`. Internally it uses inline storage for the common small
//! parameter sets, but it exposes a small subset of the `HashMap`-like API
//! (`get`, `iter`, `len`, `is_empty`, `insert`, `values`) so existing callers
//! can continue to look up parameters by name without any code changes.
//!
//! # Why ordered storage and not a `HashMap`?
//!
//! `HashMap` iteration order is non-deterministic. URL routers (matchit in
//! particular) yield parameters in URL declaration order, which is the order
//! users expect when destructuring `Path<(T1, T2)>`. Storing parameters as an
//! ordered sequence preserves that order all the way from the router to the
//! extractor.
//!
//! See issue #4013 for details.

use std::{collections::HashMap, sync::Arc};

use smallvec::SmallVec;

const INLINE_PARAM_CAPACITY: usize = 4;
/// Inline capacity large enough for standard 36-byte UUID path parameters
/// while keeping `size_of::<PathParamValue>()` at 40 bytes (matching the
/// previous `SmallVec<[u8; 32]>` layout).
const INLINE_VALUE_CAPACITY: usize = 38;
type PathParamNames = SmallVec<[String; INLINE_PARAM_CAPACITY]>;
type PathParamValues = SmallVec<[PathParamValue; INLINE_PARAM_CAPACITY]>;

#[derive(Debug, Clone)]
enum PathParamValue {
	Inline {
		len: u8,
		buf: [u8; INLINE_VALUE_CAPACITY],
	},
	Shared(Arc<str>),
}

impl PartialEq for PathParamValue {
	fn eq(&self, other: &Self) -> bool {
		self.as_str() == other.as_str()
	}
}

impl Eq for PathParamValue {}

impl PathParamValue {
	fn as_str(&self) -> &str {
		match self {
			Self::Inline { len, buf } => std::str::from_utf8(&buf[..usize::from(*len)])
				.expect("path parameter values are created from valid UTF-8 strings"),
			Self::Shared(value) => value.as_ref(),
		}
	}

	fn into_string(self) -> String {
		match self {
			Self::Inline { len, buf } => String::from_utf8(buf[..usize::from(len)].to_vec())
				.expect("path parameter values are created from valid UTF-8 strings"),
			Self::Shared(value) => value.as_ref().to_owned(),
		}
	}
}

impl From<&str> for PathParamValue {
	fn from(value: &str) -> Self {
		let bytes = value.as_bytes();
		if bytes.len() <= INLINE_VALUE_CAPACITY {
			let mut buf = [0u8; INLINE_VALUE_CAPACITY];
			buf[..bytes.len()].copy_from_slice(bytes);
			Self::Inline {
				len: bytes.len() as u8,
				buf,
			}
		} else {
			Self::Shared(Arc::<str>::from(value))
		}
	}
}

impl From<String> for PathParamValue {
	fn from(value: String) -> Self {
		let bytes = value.as_bytes();
		if bytes.len() <= INLINE_VALUE_CAPACITY {
			let mut buf = [0u8; INLINE_VALUE_CAPACITY];
			buf[..bytes.len()].copy_from_slice(bytes);
			Self::Inline {
				len: bytes.len() as u8,
				buf,
			}
		} else {
			Self::Shared(Arc::<str>::from(value))
		}
	}
}

impl From<&String> for PathParamValue {
	fn from(value: &String) -> Self {
		value.as_str().into()
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PathParamNameStorage {
	Owned(PathParamNames),
	Shared(Arc<[String]>),
}

impl Default for PathParamNameStorage {
	fn default() -> Self {
		Self::Owned(PathParamNames::new())
	}
}

impl PathParamNameStorage {
	fn with_capacity(capacity: usize) -> Self {
		Self::Owned(PathParamNames::with_capacity(capacity))
	}

	fn get(&self, index: usize) -> Option<&String> {
		match self {
			Self::Owned(names) => names.get(index),
			Self::Shared(names) => names.get(index),
		}
	}

	fn position(&self, key: &str) -> Option<usize> {
		match self {
			Self::Owned(names) => names.iter().position(|name| name == key),
			Self::Shared(names) => names.iter().position(|name| name == key),
		}
	}

	fn push(&mut self, key: String) {
		self.ensure_owned().push(key);
	}

	fn ensure_owned(&mut self) -> &mut PathParamNames {
		if let Self::Shared(names) = self {
			*self = Self::Owned(names.iter().cloned().collect());
		}
		match self {
			Self::Owned(names) => names,
			Self::Shared(_) => unreachable!("shared names are materialized before mutation"),
		}
	}
}

/// Iterator over `(key, value)` pairs in declaration order.
pub struct PathParamsIter<'a> {
	params: &'a PathParams,
	index: usize,
}

impl<'a> Iterator for PathParamsIter<'a> {
	type Item = (&'a String, &'a str);

	fn next(&mut self) -> Option<Self::Item> {
		let index = self.index;
		self.index += 1;
		Some((
			self.params.names.get(index)?,
			self.params.values.get(index)?.as_str(),
		))
	}

	fn size_hint(&self) -> (usize, Option<usize>) {
		let remaining = self.params.len().saturating_sub(self.index);
		(remaining, Some(remaining))
	}
}

impl ExactSizeIterator for PathParamsIter<'_> {}

/// Ordered collection of path parameters extracted from a URL pattern.
///
/// Preserves insertion order so that tuple extractors like `Path<(T1, T2)>`
/// can rely on URL pattern declaration order when populating tuple fields.
///
/// # Storage Representation and Trade-offs
///
/// Values up to 38 UTF-8 bytes, including canonical UUIDs, are stored inline.
/// Cloning a longer value increments the reference count of its `Arc<str>`.
/// Neither operation allocates a value buffer. Names and the collection itself
/// can allocate separately.
///
/// For borrowed values passed to [`PathParams::from_shared_names`] and consumed
/// without cloning via [`PathParams::into_vec`] or `IntoIterator`, the value
/// allocations compare with the previous `SmallVec<[u8; 32]>` as follows:
///
/// - Empty values need no buffer in either layout.
/// - 1–32 bytes allocate once on conversion to `String` in both layouts.
/// - 33–38 bytes now allocate on conversion instead of construction. Previously
///   the spilled buffer became the `String` directly. The total stays at one.
/// - 39 bytes or more allocate on construction in both layouts. Conversion now
///   adds one allocation and copy because even a uniquely owned `Arc<str>`
///   cannot transfer its buffer to a `String`.
///
/// # Example
///
/// ```
/// use reinhardt_http::PathParams;
///
/// let mut params = PathParams::new();
/// params.insert("org", "myslug");
/// params.insert("cluster_id", "5");
///
/// // Insertion order is preserved.
/// let collected: Vec<_> = params.iter().map(|(k, v)| (k.as_str(), v)).collect();
/// assert_eq!(collected, vec![("org", "myslug"), ("cluster_id", "5")]);
///
/// // Named lookup still works.
/// assert_eq!(params.get("org"), Some("myslug"));
/// ```
#[derive(Debug, Clone, Default)]
pub struct PathParams {
	names: PathParamNameStorage,
	values: PathParamValues,
}

impl PartialEq for PathParams {
	fn eq(&self, other: &Self) -> bool {
		self.iter().eq(other.iter())
	}
}

impl Eq for PathParams {}

impl PathParams {
	/// Create a new, empty `PathParams`.
	pub fn new() -> Self {
		Self {
			names: PathParamNameStorage::default(),
			values: PathParamValues::new(),
		}
	}

	/// Create an empty `PathParams` with capacity for `capacity` entries.
	pub fn with_capacity(capacity: usize) -> Self {
		Self {
			names: PathParamNameStorage::with_capacity(capacity),
			values: PathParamValues::with_capacity(capacity),
		}
	}

	/// Build path params from shared route parameter names and request-local values.
	///
	/// Routers use this to avoid allocating key strings on every request.
	pub fn from_shared_names<I, V>(names: Arc<[String]>, values: I) -> Self
	where
		I: IntoIterator<Item = V>,
		V: AsRef<str>,
	{
		let mut path_values = PathParamValues::with_capacity(names.len());
		for value in values {
			path_values.push(PathParamValue::from(value.as_ref()));
		}
		assert_eq!(
			names.len(),
			path_values.len(),
			"shared path parameter names and values must have the same length"
		);
		Self {
			names: PathParamNameStorage::Shared(names),
			values: path_values,
		}
	}

	/// Number of stored parameters.
	pub fn len(&self) -> usize {
		self.values.len()
	}

	/// `true` if no parameters are stored.
	pub fn is_empty(&self) -> bool {
		self.values.is_empty()
	}

	/// Look up a parameter by name.
	///
	/// Returns the first match if multiple entries share the same name (which
	/// should not happen in practice because URL patterns require unique names).
	pub fn get(&self, key: &str) -> Option<&str> {
		let index = self.names.position(key)?;
		self.values.get(index).map(PathParamValue::as_str)
	}

	/// Insert or update a parameter.
	///
	/// If `key` already exists, its value is replaced and its position is kept.
	/// Otherwise the new entry is appended, preserving insertion order.
	pub fn insert(&mut self, key: impl Into<String>, value: impl AsRef<str>) {
		let key = key.into();
		let value = PathParamValue::from(value.as_ref());
		if let Some(index) = self.names.position(&key) {
			self.values[index] = value;
		} else {
			self.names.push(key);
			self.values.push(value);
		}
	}

	/// Iterate over `(key, value)` pairs in insertion order.
	pub fn iter(&self) -> PathParamsIter<'_> {
		PathParamsIter {
			params: self,
			index: 0,
		}
	}

	/// Iterate over values in insertion order.
	pub fn values(&self) -> impl Iterator<Item = &str> {
		self.values.iter().map(PathParamValue::as_str)
	}

	/// Clone the ordered `(key, value)` pairs into a `Vec`.
	pub fn to_vec(&self) -> Vec<(String, String)> {
		self.iter()
			.map(|(key, value)| (key.clone(), value.to_string()))
			.collect()
	}

	/// Consume the wrapper and return the inner ordered `Vec`.
	pub fn into_vec(self) -> Vec<(String, String)> {
		match self.names {
			PathParamNameStorage::Owned(names) => names
				.into_iter()
				.zip(self.values.into_iter().map(PathParamValue::into_string))
				.collect(),
			PathParamNameStorage::Shared(names) => names
				.iter()
				.cloned()
				.zip(self.values.into_iter().map(PathParamValue::into_string))
				.collect(),
		}
	}
}

impl<K, V> FromIterator<(K, V)> for PathParams
where
	K: Into<String>,
	V: AsRef<str>,
{
	fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
		let mut params = PathParams::new();
		for (k, v) in iter {
			params.insert(k, v);
		}
		params
	}
}

impl IntoIterator for PathParams {
	type Item = (String, String);
	type IntoIter = std::vec::IntoIter<(String, String)>;

	fn into_iter(self) -> Self::IntoIter {
		self.into_vec().into_iter()
	}
}

impl<'a> IntoIterator for &'a PathParams {
	type Item = (&'a String, &'a str);
	type IntoIter = PathParamsIter<'a>;

	fn into_iter(self) -> Self::IntoIter {
		self.iter()
	}
}

impl From<Vec<(String, String)>> for PathParams {
	fn from(inner: Vec<(String, String)>) -> Self {
		// Caller is responsible for the ordering of the supplied vector.
		let mut params = Self::with_capacity(inner.len());
		for (key, value) in inner {
			params.insert(key, value);
		}
		params
	}
}

impl From<HashMap<String, String>> for PathParams {
	/// Convert from a `HashMap`. Iteration order is **not** preserved because
	/// `HashMap` does not have a defined order. Prefer `From<Vec<_>>` when
	/// order matters.
	fn from(map: HashMap<String, String>) -> Self {
		map.into_iter().collect()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;

	#[rstest]
	fn insert_preserves_order() {
		// Arrange
		let mut params = PathParams::new();

		// Act
		params.insert("z", "first");
		params.insert("a", "second");
		params.insert("m", "third");

		// Assert
		let order: Vec<&str> = params.iter().map(|(k, _)| k.as_str()).collect();
		assert_eq!(order, vec!["z", "a", "m"]);
	}

	#[rstest]
	fn get_finds_by_name() {
		// Arrange
		let mut params = PathParams::new();
		params.insert("org", "myslug");
		params.insert("cluster_id", "5");

		// Act
		let org = params.get("org");
		let cluster_id = params.get("cluster_id");
		let missing = params.get("missing");

		// Assert
		assert_eq!(org, Some("myslug"));
		assert_eq!(cluster_id, Some("5"));
		assert_eq!(missing, None);
	}

	#[rstest]
	fn insert_replaces_existing_in_place() {
		// Arrange
		let mut params = PathParams::new();
		params.insert("a", "1");
		params.insert("b", "2");

		// Act
		params.insert("a", "updated");

		// Assert: order unchanged, value replaced
		let collected: Vec<_> = params.iter().map(|(k, v)| (k.as_str(), v)).collect();
		assert_eq!(collected, vec![("a", "updated"), ("b", "2")]);
	}

	#[rstest]
	fn from_vec_preserves_caller_order() {
		// Arrange
		let vec = vec![
			("org".to_string(), "myslug".to_string()),
			("cluster_id".to_string(), "5".to_string()),
		];

		// Act
		let params = PathParams::from(vec);

		// Assert
		let order: Vec<&str> = params.iter().map(|(k, _)| k.as_str()).collect();
		assert_eq!(order, vec!["org", "cluster_id"]);
	}

	#[rstest]
	fn from_iter_collects_in_order() {
		// Arrange
		let pairs = vec![("z", "1"), ("a", "2")];

		// Act
		let params: PathParams = pairs.into_iter().collect();

		// Assert
		let order: Vec<&str> = params.iter().map(|(k, _)| k.as_str()).collect();
		assert_eq!(order, vec!["z", "a"]);
	}

	#[rstest]
	fn consuming_iterator_keeps_public_vec_iterator_type() {
		// Arrange
		let params = PathParams::from(vec![("org".to_string(), "myslug".to_string())]);

		// Act
		let mut iter: std::vec::IntoIter<(String, String)> = params.into_iter();

		// Assert
		assert_eq!(iter.next(), Some(("org".to_string(), "myslug".to_string())));
		assert_eq!(iter.next(), None);
	}

	#[rstest]
	fn path_param_value_layout_stays_at_40_bytes() {
		assert_eq!(std::mem::size_of::<PathParamValue>(), 40);
	}

	#[rstest]
	#[case(0)]
	#[case(8)]
	#[case(31)]
	#[case(32)]
	#[case(33)]
	#[case(36)]
	#[case(38)]
	#[case(39)]
	#[case(40)]
	#[case(41)]
	#[case(64)]
	#[case(256)]
	fn value_roundtrips_across_inline_and_shared_boundaries(#[case] len: usize) {
		// Arrange
		let raw = "a".repeat(len);
		let names: Arc<[String]> = Arc::from([String::from("id")]);

		// Act
		let params = PathParams::from_shared_names(Arc::clone(&names), [raw.as_str()]);
		let cloned = params.clone();

		// Assert
		assert_eq!(params.get("id"), Some(raw.as_str()));
		assert_eq!(cloned.get("id"), Some(raw.as_str()));
		assert_eq!(params, cloned);
		assert_eq!(cloned.into_vec(), vec![("id".to_string(), raw)]);
	}

	#[rstest]
	fn multibyte_utf8_roundtrips_across_inline_boundary() {
		// 12 * 3 = 36 bytes (inline), 13 * 3 = 39 bytes (shared)
		let inline_jp = "あ".repeat(12);
		let shared_jp = "あ".repeat(13);
		assert_eq!(inline_jp.len(), 36);
		assert_eq!(shared_jp.len(), 39);

		let mut params = PathParams::new();
		params.insert("short", &inline_jp);
		params.insert("long", &shared_jp);
		let cloned = params.clone();

		assert_eq!(cloned.get("short"), Some(inline_jp.as_str()));
		assert_eq!(cloned.get("long"), Some(shared_jp.as_str()));
		assert_eq!(
			cloned.into_vec(),
			vec![
				("short".to_string(), inline_jp),
				("long".to_string(), shared_jp),
			]
		);
	}

	#[rstest]
	fn clone_and_update_remain_independent_for_inline_and_shared_values() {
		// Arrange
		let inline_orig = "550e8400-e29b-41d4-a716-446655440000"; // 36 bytes (inline)
		let shared_orig = format!("prefix-{}", "あ".repeat(15)); // 52 bytes UTF-8 (shared)
		assert!(inline_orig.len() <= INLINE_VALUE_CAPACITY);
		assert!(shared_orig.len() > INLINE_VALUE_CAPACITY);

		let names: Arc<[String]> = Arc::from([String::from("id"), String::from("slug")]);
		let mut original =
			PathParams::from_shared_names(Arc::clone(&names), [inline_orig, shared_orig.as_str()]);
		let mut cloned = original.clone();

		// Act: overwrite both inline and shared entries on the clone, and update original differently
		cloned.insert("id", "replacement-short-id");
		cloned.insert("slug", "x".repeat(64));
		cloned.insert("extra", "added-on-clone");
		original.insert("id", "original-updated-id");

		// Assert: mutations never leak across clones on either representation
		assert_eq!(original.get("id"), Some("original-updated-id"));
		assert_eq!(original.get("slug"), Some(shared_orig.as_str()));
		assert_eq!(original.get("extra"), None);

		assert_eq!(cloned.get("id"), Some("replacement-short-id"));
		assert_eq!(cloned.get("slug"), Some("x".repeat(64).as_str()));
		assert_eq!(cloned.get("extra"), Some("added-on-clone"));
	}

	#[rstest]
	fn no_clone_consuming_long_utf8_values_preserves_order_and_content() {
		// Arrange — exercises the consuming no-clone `into_vec` / `IntoIterator` path
		// with multiple >= 39-byte UTF-8 values.
		let long_a = format!("tenant-{}-{}", "α".repeat(20), "end");
		let long_b = format!("resource-{}-{}", "日本語".repeat(10), "tail");
		assert!(long_a.len() > INLINE_VALUE_CAPACITY);
		assert!(long_b.len() > INLINE_VALUE_CAPACITY);

		let mut params = PathParams::new();
		params.insert("tenant", long_a.as_str());
		params.insert("resource", long_b.as_str());

		// Act
		let consumed: Vec<(String, String)> = params.into_iter().collect();

		// Assert
		assert_eq!(
			consumed,
			vec![
				("tenant".to_string(), long_a),
				("resource".to_string(), long_b),
			]
		);
	}
}
