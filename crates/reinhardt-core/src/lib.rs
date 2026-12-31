#![warn(missing_docs)]
//! # Reinhardt Core
//!
//! Core components for the Reinhardt framework, providing fundamental types,
//! exception handling, signals, macros, security, and validation utilities.
//!
//! ## Available Validators
//!
//! The validators crate provides comprehensive validation utilities:
//! - **IPAddressValidator**: IPv4/IPv6 address validation
//! - **PhoneNumberValidator**: International phone number validation (E.164)
//! - **CreditCardValidator**: Credit card validation with Luhn algorithm
//! - **IBANValidator**: International bank account number validation
//! - **ColorValidator**: Hex, RGB, HSL color validation
//! - **FileTypeValidator**: MIME type and extension validation
//! - **CustomRegexValidator**: User-defined regex pattern validation
//!
//! ## Related Backend Crates
//!
//! Backend integrations live in focused crates rather than in `reinhardt-core`.
//! See `reinhardt-db`, `reinhardt-auth`, `reinhardt-mail`,
//! `reinhardt-tasks`, and `reinhardt-utils` for database, auth, mail,
//! queue, cache, and storage integrations.
//!
//! ## Quick Start
//!
//! ```rust
//! use reinhardt_core::exception::{Error, ErrorKind};
//!
//! // Create a typed application error
//! let err = Error::NotFound("Resource not found".to_string());
//! assert_eq!(err.kind(), ErrorKind::NotFound);
//! ```
//!
//! ## Architecture
//!
//! Key modules in this crate:
//!
//! - [`exception`]: Typed error hierarchy for HTTP and application-level errors
//! - [`types`]: Fundamental types (URL, money, phone number, color, coordinates)
//! - [`signals`]: Django-style signal/slot system for decoupled event handling
//! - [`security`]: CSRF, XSS prevention, security headers, HSTS, IP filtering, redirect validation, and resource limits
//! - [`validators`]: Comprehensive input validation (IP, IBAN, phone, credit card)
//! - [`serializers`]: Data serialization and deserialization framework
//! - `pagination`: Cursor, page number, and limit-offset pagination strategies
//! - [`parsers`]: Request body parsing (JSON, form, multipart)
//! - `negotiation`: HTTP content negotiation utilities
//!
//! With the `reactive` feature, explicit `batch()` calls defer layout and passive
//! effects until the outermost batch exits, then flush layout work before passive
//! consumers while preserving write order within each timing. Layout effects remain
//! synchronous outside batches. Callback writes stay batched through the complete flush
//! and deduplicate against pending callbacks, preserving complete form reset snapshots.
//!
//! ## Feature Flags
//!
//! | Feature | Default | Description |
//! |---------|---------|-------------|
//! | `types` | enabled | Core type definitions |
//! | `exception` | enabled | Error hierarchy and HTTP status mapping |
//! | `signals` | enabled | Async signal/slot system |
//! | `macros` | enabled | Procedural macros re-export |
//! | `security` | enabled | CSRF, XSS prevention, headers, HSTS, IP filtering, redirects, and resource limits |
//! | `validators` | enabled | Comprehensive input validation |
//! | `serializers` | enabled | Data serialization framework |
//! | `parsers` | disabled | Request body parsers |
//! | `pagination` | disabled | Pagination strategies |
//! | `negotiation` | disabled | HTTP content negotiation |
//! | `messages` | disabled | Flash message storage |
//! | `page` | disabled | Page rendering types and URL-attribute safety checks; enables `security` |
//! | `reactive` | disabled | Reactive state management |
//! | `serde` | compatibility | Serde is an unconditional dependency; this feature gates only legacy module exports and derives |
//! | `json` | disabled | JSON serialization support |
//! | `xml` | disabled | XML serialization support |
//! | `yaml` | disabled | YAML serialization support |
//! | `parallel` | disabled | Parallel processing with Rayon |
//! | `i18n` | disabled | Internationalization with Fluent |

pub mod apply_update;
#[doc(hidden)]
pub use ::serde as __private_serde;
#[doc(hidden)]
pub use ::serde_json as __private_serde_json;
pub use apply_update::ApplyUpdate;
#[cfg(all(native, feature = "relationship-registry"))]
#[doc(hidden)]
pub use linkme as __private_linkme;
#[cfg(all(native, feature = "relationship-registry"))]
pub mod relationships;

/// HTTP endpoint routing and handler registration.
#[cfg(native)]
pub mod endpoint;
/// Error types and exception handling.
#[cfg(feature = "exception")]
pub mod exception;
/// Flash message storage framework.
#[cfg(feature = "messages")]
pub mod messages;
/// Target-neutral schema, policy, and payload contracts for model-backed forms.
pub mod model_form;
/// Document-level configuration for the generated OpenAPI document.
pub mod openapi_document;
/// Link-time declarations shared by apps and the ORM (P0, native only).
#[cfg(all(native, feature = "relationship-registry"))]
pub mod relationship_registry;
#[cfg(all(native, feature = "relationship-registry"))]
#[doc(hidden)]
pub use linkme;

/// Target-neutral metadata traits emitted by model macros.
pub mod model_info {
	use std::marker::PhantomData;

	/// Uses declared identity when present, retaining legacy metadata otherwise (P2).
	pub const fn resolve_qualified_target(
		qualified: &'static str,
		fallback: &'static str,
	) -> &'static str {
		if qualified.is_empty() {
			fallback
		} else {
			qualified
		}
	}

	/// Minimal model identity needed by generated `{Model}Info` companion types.
	///
	/// Unlike the ORM `Model` trait, this trait is available on WASM and
	/// shares declared identity and key types across targets (P2).
	pub trait InfoModel {
		/// Owning application (P2).
		const APP_LABEL: &'static str = "default";
		/// Struct name at its declaration, independent of imports (P2).
		const MODEL_NAME: &'static str = "";
		/// Declared `app.Model` identity (P2).
		const QUALIFIED_NAME: &'static str = "";

		/// Primary-key type used by generated DTO companion fields.
		type PrimaryKey;

		/// Database table name used by generated relation-aware client metadata.
		fn table_name() -> &'static str {
			""
		}
	}

	/// Lightweight relationship reference used by generated `{Model}Info` fields (Issue #5272).
	#[derive(serde::Serialize, serde::Deserialize)]
	#[serde(bound(
		serialize = "T::PrimaryKey: serde::Serialize",
		deserialize = "T::PrimaryKey: serde::Deserialize<'de>"
	))]
	pub struct RelationInfo<T: InfoModel> {
		/// Primary key of the related model.
		pub id: T::PrimaryKey,
		#[serde(skip)]
		_model: PhantomData<T>,
	}

	impl<T: InfoModel> RelationInfo<T> {
		/// Creates a relationship reference from a related model primary key.
		pub const fn new(id: T::PrimaryKey) -> Self {
			Self {
				id,
				_model: PhantomData,
			}
		}

		/// Returns the related model primary key.
		pub const fn id(&self) -> &T::PrimaryKey {
			&self.id
		}

		/// Converts this relationship reference into its primary key.
		pub fn into_id(self) -> T::PrimaryKey {
			self.id
		}
	}

	impl<T> Default for RelationInfo<T>
	where
		T: InfoModel,
		T::PrimaryKey: Default,
	{
		fn default() -> Self {
			Self::new(T::PrimaryKey::default())
		}
	}

	impl<T> std::fmt::Debug for RelationInfo<T>
	where
		T: InfoModel,
		T::PrimaryKey: std::fmt::Debug,
	{
		fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
			f.debug_struct("RelationInfo")
				.field("id", &self.id)
				.finish()
		}
	}

	impl<T> Clone for RelationInfo<T>
	where
		T: InfoModel,
		T::PrimaryKey: Clone,
	{
		fn clone(&self) -> Self {
			Self::new(self.id.clone())
		}
	}

	impl<T> PartialEq for RelationInfo<T>
	where
		T: InfoModel,
		T::PrimaryKey: PartialEq,
	{
		fn eq(&self, other: &Self) -> bool {
			self.id == other.id
		}
	}

	/// Lightweight many-to-many relationship payload for generated `{Model}Info` (Issue #5272).
	#[derive(serde::Serialize, serde::Deserialize)]
	#[serde(bound(
		serialize = "Target::PrimaryKey: serde::Serialize",
		deserialize = "Target::PrimaryKey: serde::Deserialize<'de>"
	))]
	pub struct ManyToManyInfo<Source, Target: InfoModel> {
		/// Primary keys of related target models.
		pub target_ids: Vec<Target::PrimaryKey>,
		#[serde(skip)]
		_source: PhantomData<Source>,
	}

	impl<Source, Target> ManyToManyInfo<Source, Target>
	where
		Target: InfoModel,
	{
		/// Creates a many-to-many payload from target primary keys.
		pub fn new<I>(target_ids: I) -> Self
		where
			I: IntoIterator<Item = Target::PrimaryKey>,
		{
			Self {
				target_ids: target_ids.into_iter().collect(),
				_source: PhantomData,
			}
		}

		/// Creates an empty many-to-many payload.
		pub const fn empty() -> Self {
			Self {
				target_ids: Vec::new(),
				_source: PhantomData,
			}
		}

		/// Returns the target model primary keys.
		pub fn target_ids(&self) -> &[Target::PrimaryKey] {
			&self.target_ids
		}

		/// Converts this payload into the target primary-key list.
		pub fn into_target_ids(self) -> Vec<Target::PrimaryKey> {
			self.target_ids
		}
	}

	impl<Source, Target> Default for ManyToManyInfo<Source, Target>
	where
		Target: InfoModel,
	{
		fn default() -> Self {
			Self::empty()
		}
	}

	impl<Source, Target> std::fmt::Debug for ManyToManyInfo<Source, Target>
	where
		Target: InfoModel,
		Target::PrimaryKey: std::fmt::Debug,
	{
		fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
			f.debug_struct("ManyToManyInfo")
				.field("target_ids", &self.target_ids)
				.finish()
		}
	}

	impl<Source, Target> Clone for ManyToManyInfo<Source, Target>
	where
		Target: InfoModel,
		Target::PrimaryKey: Clone,
	{
		fn clone(&self) -> Self {
			Self::new(self.target_ids.clone())
		}
	}

	impl<Source, Target> PartialEq for ManyToManyInfo<Source, Target>
	where
		Target: InfoModel,
		Target::PrimaryKey: PartialEq,
	{
		fn eq(&self, other: &Self) -> bool {
			self.target_ids == other.target_ids
		}
	}

	/// Reference with an explicit key and no dependency on the target model.
	///
	/// P2 on native and WASM. Serde uses the same single `id` property as [`RelationInfo`].
	#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
	#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
	pub struct RelationKeyInfo<K> {
		/// Stored reference value.
		pub id: K,
	}

	impl<K> RelationKeyInfo<K> {
		/// Wraps a stored key.
		pub const fn new(id: K) -> Self {
			Self { id }
		}
		/// Borrows the stored key.
		pub const fn id(&self) -> &K {
			&self.id
		}
		/// Returns the stored key.
		pub fn into_id(self) -> K {
			self.id
		}
	}

	#[cfg(test)]
	mod tests {
		#[cfg(feature = "serde")]
		#[rstest::rstest]
		fn explicit_key_preserves_relation_wire_format() {
			let json = serde_json::to_value(super::RelationKeyInfo::new(7_i64)).unwrap();
			assert_eq!(json, serde_json::json!({"id":7}));
			assert_eq!(
				json,
				serde_json::to_value(RelationInfo::<Post>::new(7)).unwrap()
			);
			assert_eq!(
				serde_json::from_value::<super::RelationKeyInfo<i64>>(json)
					.unwrap()
					.into_id(),
				7
			);
		}

		use super::{InfoModel, ManyToManyInfo, RelationInfo};

		#[derive(Debug)]
		struct Post;

		impl InfoModel for Post {
			type PrimaryKey = i64;
		}

		#[test]
		fn relation_info_preserves_primary_key() {
			let relation = RelationInfo::<Post>::new(7);
			assert_eq!(*relation.id(), 7);
			assert_eq!(relation.into_id(), 7);
		}

		#[test]
		fn many_to_many_info_preserves_target_ids() {
			let info = ManyToManyInfo::<(), Post>::new([1, 2, 3]);
			assert_eq!(info.target_ids(), &[1, 2, 3]);
		}
	}
}
/// Content negotiation for request/response formats.
#[cfg(feature = "negotiation")]
pub mod negotiation;
/// Pagination strategies (page-based, cursor, limit-offset).
#[cfg(feature = "pagination")]
pub mod pagination;
/// Request body parsers (JSON, form, multipart, etc.).
#[cfg(feature = "parsers")]
pub mod parsers;
/// Rate limiting strategies.
pub mod rate_limit;
/// Reactive state management primitives.
#[cfg(feature = "reactive")]
pub mod reactive;
/// Security utilities (CSRF, XSS prevention, headers, HSTS, IP filtering, redirects, and resource limits).
#[cfg(feature = "security")]
pub mod security;
/// Data serialization framework.
#[cfg(feature = "serializers")]
pub mod serializers;
/// Signal/event dispatch system.
#[cfg(feature = "signals")]
pub mod signals;
/// Core type definitions.
#[cfg(feature = "types")]
pub mod types;
/// Field and data validators.
#[cfg(feature = "validators")]
pub mod validators;
/// WebSocket routing primitives shared across reinhardt crates.
#[cfg(native)]
pub mod ws;

// Re-export Page types when page feature is enabled
// This provides Page, PageElement, IntoPage, Head, EventType, etc.
#[cfg(all(feature = "types", feature = "page"))]
pub use crate::types::page;

#[cfg(feature = "macros")]
pub use reinhardt_macros as macros;
#[cfg(feature = "macros")]
pub use reinhardt_macros::Validate;

// Re-export rate limiting types
pub use crate::rate_limit::RateLimitStrategy;

// Re-export common external dependencies
pub use async_trait::async_trait;

// Re-export tokio only on non-WASM targets
#[cfg(native)]
pub use tokio;

#[doc(hidden)]
pub use {::serde as __serde, ::serde_json};

/// Re-export of Serde and serde_json on both targets (P2).
pub mod serde {
	pub use ::serde::*;
	pub use ::serde_json as json;
}
