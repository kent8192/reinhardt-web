//! Payload schema sources expanded by the HTTP method macros.
//!
//! The macros cannot require `ToSchema` on every payload type: a handler may
//! accept a type that has no OpenAPI schema. `__reinhardt_endpoint_schema!`
//! therefore selects the schema through autoref method resolution. A payload
//! that implements [`ToSchema`](crate::openapi::ToSchema) yields its schema;
//! any other payload yields `None`, and document generation reports it as a
//! missing schema.
//!
//! `__reinhardt_endpoint_schema!(@required T)` is used for declared response
//! bodies instead. It requires `T: ToSchema`, so a type without a schema is a
//! compile error.

/// Items referenced by the expansion of `__reinhardt_endpoint_schema!`.
#[doc(hidden)]
pub mod __private {
	pub use reinhardt_core::endpoint::TypeSchema;

	#[cfg(feature = "openapi")]
	pub use probe::{SchemaProbe, ViaFallback, ViaToSchema, required_schema};

	#[cfg(feature = "openapi")]
	mod probe {
		use std::any::Any;
		use std::marker::PhantomData;

		use crate::openapi::ToSchema;

		/// Zero-sized receiver whose method resolution selects a schema source.
		pub struct SchemaProbe<T>(PhantomData<fn() -> T>);

		impl<T> SchemaProbe<T> {
			/// Creates a probe for `T`.
			pub const fn new() -> Self {
				Self(PhantomData)
			}
		}

		impl<T> Default for SchemaProbe<T> {
			fn default() -> Self {
				Self::new()
			}
		}

		/// Selected when the payload implements `ToSchema`.
		pub trait ViaToSchema {
			/// Returns the payload schema boxed as `utoipa::openapi::Schema`.
			fn reinhardt_endpoint_schema(&self) -> Option<Box<dyn Any>>;
		}

		impl<T: ToSchema> ViaToSchema for &SchemaProbe<T> {
			fn reinhardt_endpoint_schema(&self) -> Option<Box<dyn Any>> {
				Some(Box::new(T::schema()))
			}
		}

		/// Returns the schema of a type that must implement `ToSchema`.
		///
		/// Used for `response = Type` and `body = Type`, where a missing
		/// implementation is a compile error rather than a placeholder.
		pub fn required_schema<T: ToSchema + ?Sized>() -> Option<Box<dyn Any>> {
			Some(Box::new(T::schema()))
		}

		/// Selected when the payload has no `ToSchema` implementation.
		pub trait ViaFallback {
			/// Returns `None`, marking the schema as missing.
			fn reinhardt_endpoint_schema(&self) -> Option<Box<dyn Any>>;
		}

		impl<T> ViaFallback for SchemaProbe<T> {
			fn reinhardt_endpoint_schema(&self) -> Option<Box<dyn Any>> {
				None
			}
		}
	}
}

/// Builds the request-body `TypeSchema` for a payload type.
///
/// Expanded by the HTTP method macros; not part of the public API.
#[cfg(feature = "openapi")]
#[doc(hidden)]
#[macro_export]
macro_rules! __reinhardt_endpoint_schema {
	(@required $ty:ty) => {
		$crate::endpoint_schema::__private::TypeSchema::new(::core::any::type_name::<$ty>, {
			fn __reinhardt_endpoint_schema()
			-> ::core::option::Option<::std::boxed::Box<dyn ::core::any::Any>> {
				$crate::endpoint_schema::__private::required_schema::<$ty>()
			}
			__reinhardt_endpoint_schema
		})
	};
	($ty:ty) => {
		$crate::endpoint_schema::__private::TypeSchema::new(::core::any::type_name::<$ty>, {
			fn __reinhardt_endpoint_schema()
			-> ::core::option::Option<::std::boxed::Box<dyn ::core::any::Any>> {
				// Only one probe trait applies to a given payload type, so the
				// other import is unused for that expansion.
				#[allow(unused_imports)]
				use $crate::endpoint_schema::__private::{ViaFallback as _, ViaToSchema as _};
				(&&$crate::endpoint_schema::__private::SchemaProbe::<$ty>::new())
					.reinhardt_endpoint_schema()
			}
			__reinhardt_endpoint_schema
		})
	};
}

/// Builds the request-body `TypeSchema` for a payload type.
///
/// Without the `openapi` feature no `ToSchema` implementation is visible, so
/// the payload type is recorded without a schema.
#[cfg(not(feature = "openapi"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __reinhardt_endpoint_schema {
	(@required $ty:ty) => {
		$crate::endpoint_schema::__private::TypeSchema::unavailable::<$ty>()
	};
	($ty:ty) => {
		$crate::endpoint_schema::__private::TypeSchema::unavailable::<$ty>()
	};
}

#[cfg(test)]
mod tests {
	use reinhardt_core::endpoint::TypeSchema;
	use rstest::rstest;

	struct Undocumented;

	#[cfg(feature = "openapi")]
	#[rstest]
	fn probe_reads_to_schema_implementation() {
		// Arrange
		const SCHEMA: TypeSchema = crate::__reinhardt_endpoint_schema!(Vec<String>);

		// Act
		let schema = SCHEMA
			.schema()
			.and_then(|schema| schema.downcast::<crate::openapi::Schema>().ok())
			.map(|schema| serde_json::to_value(*schema).unwrap());

		// Assert
		assert_eq!(SCHEMA.type_name(), "alloc::vec::Vec<alloc::string::String>");
		assert_eq!(
			schema,
			Some(
				serde_json::to_value(<Vec<String> as crate::openapi::ToSchema>::schema()).unwrap()
			)
		);
	}

	#[rstest]
	fn probe_reports_missing_schema_without_to_schema() {
		// Arrange
		const SCHEMA: TypeSchema = crate::__reinhardt_endpoint_schema!(Undocumented);

		// Act
		let schema = SCHEMA.schema();

		// Assert
		assert_eq!(
			SCHEMA.type_name(),
			"reinhardt_rest::endpoint_schema::tests::Undocumented"
		);
		assert!(schema.is_none());
	}
}
