//! DDL-safe expressions for schema definitions.

use crate::types::{ColumnType, DynIden, IntoIden};
use crate::value::{IntoValue, Value};

/// DDL-safe expression subset for generated columns.
///
/// # Extensibility
///
/// Both `SchemaExpr` and each of its fielded variants are `#[non_exhaustive]`:
/// construct expressions through [`SchemaExpr::col`], [`SchemaExpr::val`],
/// [`SchemaExpr::binary`], [`SchemaExpr::function`], [`SchemaExpr::concat`],
/// [`SchemaExpr::coalesce`], [`SchemaExpr::cast`], or the `SchemaExpr::null_*`
/// helpers, and include `..` when destructuring variants plus a wildcard arm
/// when matching outside `reinhardt-query`.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum SchemaExpr {
	/// Column reference by identifier.
	#[non_exhaustive]
	Column(DynIden),
	/// Inline literal value.
	#[non_exhaustive]
	Value(Value),
	/// Binary arithmetic expression.
	#[non_exhaustive]
	Binary {
		/// Left operand.
		left: Box<SchemaExpr>,
		/// Binary operator.
		op: SchemaBinOper,
		/// Right operand.
		right: Box<SchemaExpr>,
	},
	/// Backend-rendered function call.
	#[non_exhaustive]
	Function {
		/// Function kind.
		func: SchemaFunc,
		/// Function arguments.
		args: Vec<SchemaExpr>,
	},
	/// SQL cast expression.
	#[non_exhaustive]
	Cast {
		/// Expression to cast.
		expr: Box<SchemaExpr>,
		/// Target column type.
		ty: ColumnType,
	},
}

impl PartialEq for SchemaExpr {
	fn eq(&self, other: &Self) -> bool {
		match (self, other) {
			(Self::Column(left), Self::Column(right)) => left.to_string() == right.to_string(),
			(Self::Value(left), Self::Value(right)) => left == right,
			(
				Self::Binary {
					left: left_expr,
					op: left_op,
					right: left_right,
				},
				Self::Binary {
					left: right_expr,
					op: right_op,
					right: right_right,
				},
			) => left_expr == right_expr && left_op == right_op && left_right == right_right,
			(
				Self::Function {
					func: left_func,
					args: left_args,
				},
				Self::Function {
					func: right_func,
					args: right_args,
				},
			) => left_func == right_func && left_args == right_args,
			(
				Self::Cast {
					expr: left_expr,
					ty: left_ty,
				},
				Self::Cast {
					expr: right_expr,
					ty: right_ty,
				},
			) => left_expr == right_expr && left_ty == right_ty,
			_ => false,
		}
	}
}

/// Binary operators allowed in schema expressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SchemaBinOper {
	/// Addition.
	Add,
	/// Subtraction.
	Sub,
	/// Multiplication.
	Mul,
	/// Division.
	Div,
}

impl SchemaBinOper {
	/// Return the SQL operator token.
	#[must_use]
	pub fn as_str(self) -> &'static str {
		match self {
			Self::Add => "+",
			Self::Sub => "-",
			Self::Mul => "*",
			Self::Div => "/",
		}
	}
}

/// Functions allowed in schema expressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SchemaFunc {
	/// String concatenation.
	Concat,
	/// First non-null value.
	Coalesce,
}

/// Generated-column storage mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum GeneratedStorage {
	/// Persist the generated value.
	Stored,
	/// Compute the generated value on read.
	Virtual,
}

impl GeneratedStorage {
	/// Return the SQL storage keyword.
	#[must_use]
	pub fn as_str(self) -> &'static str {
		match self {
			Self::Stored => "STORED",
			Self::Virtual => "VIRTUAL",
		}
	}
}

/// Generated-column expression metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct GeneratedColumn {
	/// Typed generated expression.
	pub expr: Option<SchemaExpr>,
	/// Explicit backend-specific raw SQL body.
	pub raw_sql: Option<String>,
	/// Generated-column storage mode.
	pub storage: GeneratedStorage,
}

impl SchemaExpr {
	/// Create a column reference.
	#[must_use]
	pub fn col(name: impl IntoIden) -> Self {
		Self::Column(name.into_iden())
	}

	/// Create an inline literal value.
	#[must_use]
	pub fn val(value: impl IntoValue) -> Self {
		Self::Value(value.into_value())
	}

	/// Create a binary arithmetic expression.
	#[must_use]
	pub fn binary(self, op: SchemaBinOper, right: SchemaExpr) -> Self {
		Self::Binary {
			left: Box::new(self),
			op,
			right: Box::new(right),
		}
	}

	/// Create a backend-rendered function call expression.
	///
	/// # Panics
	///
	/// Panics if `func` is [`SchemaFunc::Coalesce`] and `args` is empty.
	#[must_use]
	pub fn function<I>(func: SchemaFunc, args: I) -> Self
	where
		I: IntoIterator<Item = SchemaExpr>,
	{
		let args = args.into_iter().collect::<Vec<_>>();
		if func == SchemaFunc::Coalesce {
			assert!(
				!args.is_empty(),
				"SchemaExpr::coalesce requires at least one argument"
			);
		}
		Self::Function { func, args }
	}

	/// Create a backend-rendered concat expression.
	#[must_use]
	pub fn concat<I>(items: I) -> Self
	where
		I: IntoIterator<Item = SchemaExpr>,
	{
		Self::function(SchemaFunc::Concat, items)
	}

	/// Create a COALESCE expression.
	///
	/// # Panics
	///
	/// Panics if `items` is empty.
	#[must_use]
	pub fn coalesce<I>(items: I) -> Self
	where
		I: IntoIterator<Item = SchemaExpr>,
	{
		Self::function(SchemaFunc::Coalesce, items)
	}

	/// Create a CAST expression.
	#[must_use]
	pub fn cast(self, ty: ColumnType) -> Self {
		Self::Cast {
			expr: Box::new(self),
			ty,
		}
	}

	/// Create a typed null boolean literal (`Value::Bool(None)`).
	#[must_use]
	pub fn null_bool() -> Self {
		Self::Value(Value::Bool(None))
	}

	/// Create a typed null 8-bit signed integer literal (`Value::TinyInt(None)`).
	#[must_use]
	pub fn null_i8() -> Self {
		Self::Value(Value::TinyInt(None))
	}

	/// Create a typed null 16-bit signed integer literal (`Value::SmallInt(None)`).
	#[must_use]
	pub fn null_i16() -> Self {
		Self::Value(Value::SmallInt(None))
	}

	/// Create a typed null 32-bit signed integer literal (`Value::Int(None)`).
	#[must_use]
	pub fn null_i32() -> Self {
		Self::Value(Value::Int(None))
	}

	/// Create a typed null 64-bit signed integer literal (`Value::BigInt(None)`).
	#[must_use]
	pub fn null_i64() -> Self {
		Self::Value(Value::BigInt(None))
	}

	/// Create a typed null 8-bit unsigned integer literal (`Value::TinyUnsigned(None)`).
	#[must_use]
	pub fn null_u8() -> Self {
		Self::Value(Value::TinyUnsigned(None))
	}

	/// Create a typed null 16-bit unsigned integer literal (`Value::SmallUnsigned(None)`).
	#[must_use]
	pub fn null_u16() -> Self {
		Self::Value(Value::SmallUnsigned(None))
	}

	/// Create a typed null 32-bit unsigned integer literal (`Value::Unsigned(None)`).
	#[must_use]
	pub fn null_u32() -> Self {
		Self::Value(Value::Unsigned(None))
	}

	/// Create a typed null 64-bit unsigned integer literal (`Value::BigUnsigned(None)`).
	#[must_use]
	pub fn null_u64() -> Self {
		Self::Value(Value::BigUnsigned(None))
	}

	/// Create a typed null 32-bit floating-point literal (`Value::Float(None)`).
	#[must_use]
	pub fn null_f32() -> Self {
		Self::Value(Value::Float(None))
	}

	/// Create a typed null 64-bit floating-point literal (`Value::Double(None)`).
	#[must_use]
	pub fn null_f64() -> Self {
		Self::Value(Value::Double(None))
	}

	/// Create a typed null single-character literal (`Value::Char(None)`).
	#[must_use]
	pub fn null_char() -> Self {
		Self::Value(Value::Char(None))
	}

	/// Create a typed null string literal (`Value::String(None)`).
	#[must_use]
	pub fn null_string() -> Self {
		Self::Value(Value::String(None))
	}
}

impl GeneratedColumn {
	/// Create typed generated-column metadata.
	#[must_use]
	pub fn typed(expr: SchemaExpr, storage: GeneratedStorage) -> Self {
		Self {
			expr: Some(expr),
			raw_sql: None,
			storage,
		}
	}

	/// Create explicit raw-SQL generated-column metadata.
	#[must_use]
	pub fn raw_sql(sql: impl Into<String>, storage: GeneratedStorage) -> Self {
		Self {
			expr: None,
			raw_sql: Some(sql.into()),
			storage,
		}
	}

	/// Validate that exactly one generated-column body is present.
	pub fn validate(&self) -> Result<(), &'static str> {
		match (self.expr.is_some(), self.raw_sql.is_some()) {
			(true, false) | (false, true) => Ok(()),
			_ => Err("generated columns require exactly one typed expression or raw SQL body"),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;

	#[test]
	fn concat_stores_ordered_arguments() {
		let expr = SchemaExpr::concat([
			SchemaExpr::col("first_name"),
			SchemaExpr::val(" "),
			SchemaExpr::col("last_name"),
		]);

		match expr {
			SchemaExpr::Function { func, args } => {
				assert_eq!(func, SchemaFunc::Concat);
				assert_eq!(args.len(), 3);
				assert_eq!(args[0], SchemaExpr::col("first_name"));
				assert_eq!(args[1], SchemaExpr::val(" "));
				assert_eq!(args[2], SchemaExpr::col("last_name"));
			}
			other => panic!("expected concat function, got {other:?}"),
		}
	}

	#[test]
	#[should_panic(expected = "SchemaExpr::coalesce requires at least one argument")]
	fn coalesce_rejects_empty_arguments() {
		let _ = SchemaExpr::coalesce(std::iter::empty::<SchemaExpr>());
	}

	#[rstest]
	#[case(
		SchemaFunc::Concat,
		vec![SchemaExpr::col("first_name"), SchemaExpr::val(" ")],
	)]
	#[case(
		SchemaFunc::Coalesce,
		vec![SchemaExpr::col("nickname"), SchemaExpr::val("anonymous")],
	)]
	fn function_constructs_expected_variant(
		#[case] func: SchemaFunc,
		#[case] args: Vec<SchemaExpr>,
	) {
		// Arrange & Act
		let expr = SchemaExpr::function(func, args.clone());

		// Assert
		assert_eq!(expr, SchemaExpr::Function { func, args });
	}

	#[rstest]
	fn function_allows_empty_concat_arguments() {
		// Arrange & Act
		let expr = SchemaExpr::function(SchemaFunc::Concat, std::iter::empty::<SchemaExpr>());

		// Assert
		assert_eq!(
			expr,
			SchemaExpr::Function {
				func: SchemaFunc::Concat,
				args: Vec::new(),
			}
		);
	}

	#[rstest]
	#[should_panic(expected = "SchemaExpr::coalesce requires at least one argument")]
	fn function_coalesce_rejects_empty_arguments() {
		// Arrange & Act
		let _ = SchemaExpr::function(SchemaFunc::Coalesce, std::iter::empty::<SchemaExpr>());
	}

	#[rstest]
	#[case(SchemaExpr::null_bool(), Value::Bool(None))]
	#[case(SchemaExpr::null_i8(), Value::TinyInt(None))]
	#[case(SchemaExpr::null_i16(), Value::SmallInt(None))]
	#[case(SchemaExpr::null_i32(), Value::Int(None))]
	#[case(SchemaExpr::null_i64(), Value::BigInt(None))]
	#[case(SchemaExpr::null_u8(), Value::TinyUnsigned(None))]
	#[case(SchemaExpr::null_u16(), Value::SmallUnsigned(None))]
	#[case(SchemaExpr::null_u32(), Value::Unsigned(None))]
	#[case(SchemaExpr::null_u64(), Value::BigUnsigned(None))]
	#[case(SchemaExpr::null_f32(), Value::Float(None))]
	#[case(SchemaExpr::null_f64(), Value::Double(None))]
	#[case(SchemaExpr::null_char(), Value::Char(None))]
	#[case(SchemaExpr::null_string(), Value::String(None))]
	fn typed_null_constructors_produce_expected_value_variant(
		#[case] expr: SchemaExpr,
		#[case] expected: Value,
	) {
		// Assert
		assert_eq!(expr, SchemaExpr::Value(expected));
	}

	#[test]
	fn generated_column_requires_exactly_one_body() {
		let typed = GeneratedColumn::typed(SchemaExpr::col("name"), GeneratedStorage::Stored);
		assert!(typed.validate().is_ok());

		let raw = GeneratedColumn::raw_sql("LOWER(name)", GeneratedStorage::Stored);
		assert!(raw.validate().is_ok());

		let invalid = GeneratedColumn {
			expr: None,
			raw_sql: None,
			storage: GeneratedStorage::Stored,
		};
		assert_eq!(
			invalid.validate(),
			Err("generated columns require exactly one typed expression or raw SQL body")
		);
	}

	#[test]
	fn column_expression_equality_compares_identifier_names() {
		assert_eq!(SchemaExpr::col("first_name"), SchemaExpr::col("first_name"));
		assert_ne!(SchemaExpr::col("first_name"), SchemaExpr::col("last_name"));
	}
}
