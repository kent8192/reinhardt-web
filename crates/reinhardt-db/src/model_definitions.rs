//! Keep competing definitions until validation can diagnose them. A constructor
//! cannot know whether another crate will register the same qualified name.
use std::any::TypeId;

#[derive(Debug)]
pub(crate) struct Definitions<T>(Vec<(String, String, Option<TypeId>, T)>);

impl<T> Default for Definitions<T> {
	fn default() -> Self {
		Self(Vec::new())
	}
}

impl<T> Definitions<T> {
	pub(crate) fn insert(&mut self, path: String, origin: String, id: Option<TypeId>, value: T) {
		// A new snapshot of the same definition can carry edited field
		// metadata. Refresh only that definition, preserving other claims.
		if let Some(existing) = self.0.iter_mut().find(|(other, site, type_id, _)| {
			(*other == path && *site == origin) || (id.is_some() && id == *type_id)
		}) {
			existing.2 = existing.2.or(id);
			existing.3 = value;
			return;
		}
		self.0.push((path, origin, id, value));
		self.0.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
	}

	pub(crate) fn unique(&self) -> Option<&T> {
		match self.0.as_slice() {
			[(_, _, _, value)] => Some(value),
			_ => None,
		}
	}

	pub(crate) fn values(&self) -> impl ExactSizeIterator<Item = &T> {
		self.0.iter().map(|entry| &entry.3)
	}

	#[cfg(feature = "migrations")]
	pub(crate) fn sources(&self) -> String {
		self.0
			.iter()
			.map(|(path, origin, _, _)| format!("{path} at {origin}"))
			.collect::<Vec<_>>()
			.join(", ")
	}
}
