//! Model-rooted expressions for type-safe ORM queries.

pub(crate) mod compiler;
pub(crate) mod kind;
pub(crate) mod node;
pub(crate) mod operand;

use crate::orm::expressions::{FieldRef, GeneratedModelField};
use crate::orm::query_fields::comparison::ComparisonOperator;
use crate::orm::relations::{
	GeneratedRelatedField, RelatedFieldRef, RelationJoinKind, RelationPathLike,
};
use crate::orm::{DatabaseField, DatabaseScalar, Model};
pub use kind::{AggregateKind, AnnotationExpressionKind, CombineKind, ScalarKind};
use node::{ExpressionNode, JoinRequirements, RootColumnOperand, StoredExpression};
use operand::ArithmeticOperation;
use reinhardt_core::exception::Error;
use reinhardt_query::prelude::{Alias, ColumnRef, Expr, IntoIden, Order, SimpleExpr};
use reinhardt_query::types::NullOrdering;
use std::marker::PhantomData;
use std::ops::{Add, Div, Mul, Sub};

pub(crate) fn qualify_model_root(expr: &SimpleExpr, root_alias: &str) -> SimpleExpr {
	let mut qualified = expr.clone();
	qualify_model_root_in_place(&mut qualified, root_alias);
	qualified
}

fn qualify_model_root_in_place(expr: &mut SimpleExpr, root_alias: &str) {
	if let SimpleExpr::Column(ColumnRef::Column(column)) = expr {
		let column = column.clone();
		*expr = SimpleExpr::Column(ColumnRef::TableColumn(
			Alias::new(root_alias).into_iden(),
			column,
		));
		return;
	}

	match expr {
		SimpleExpr::Unary(_, expression)
		| SimpleExpr::AsEnum(_, expression)
		| SimpleExpr::ExprAlias(expression, _)
		| SimpleExpr::Cast(expression, _)
		| SimpleExpr::Grouped(expression)
		| SimpleExpr::TextCast(expression)
		| SimpleExpr::SignedIntegerCast(expression)
		| SimpleExpr::PgExtractEpoch(expression)
		| SimpleExpr::TemporalTrunc {
			expr: expression, ..
		}
		| SimpleExpr::JsonExtract {
			expr: expression, ..
		}
		| SimpleExpr::JsonExists {
			expr: expression, ..
		}
		| SimpleExpr::JsonIsNull {
			expr: expression, ..
		}
		| SimpleExpr::JsonContains {
			expr: expression, ..
		}
		| SimpleExpr::WindowNamed {
			func: expression, ..
		} => qualify_model_root_in_place(expression, root_alias),
		SimpleExpr::Binary(left, _, right)
		| SimpleExpr::LikeWithEscape(left, right)
		| SimpleExpr::InsensitiveLikeWithEscape(left, right)
		| SimpleExpr::Regex {
			expr: left,
			pattern: right,
			..
		} => {
			qualify_model_root_in_place(left, root_alias);
			qualify_model_root_in_place(right, root_alias);
		}
		SimpleExpr::FunctionCall(_, expressions)
		| SimpleExpr::Tuple(expressions)
		| SimpleExpr::CustomWithExpr(_, expressions) => {
			for expression in expressions {
				qualify_model_root_in_place(expression, root_alias);
			}
		}
		SimpleExpr::Case(case) => {
			for (condition, result) in &mut case.when_clauses {
				qualify_model_root_in_place(condition, root_alias);
				qualify_model_root_in_place(result, root_alias);
			}
			if let Some(result) = &mut case.else_clause {
				qualify_model_root_in_place(result, root_alias);
			}
		}
		SimpleExpr::Window { func, window } => {
			qualify_model_root_in_place(func, root_alias);
			for expression in &mut window.partition_by {
				qualify_model_root_in_place(expression, root_alias);
			}
			for ordering in &mut window.order_by {
				if let reinhardt_query::types::OrderExprKind::Expr(expression) = &mut ordering.expr
				{
					qualify_model_root_in_place(expression, root_alias);
				}
			}
		}
		_ => {}
	}
}

/// A SQL expression rooted in model `M` and producing values of type `R`.
#[derive(Debug, Clone)]
pub struct TypedExpression<M, R, K = ScalarKind> {
	node: ExpressionNode,
	joins: JoinRequirements,
	marker: PhantomData<TypedExpressionMarker<M, R, K>>,
}

type TypedExpressionMarker<M, R, K> = fn() -> (M, R, K);

impl<M, R, K> TypedExpression<M, R, K> {
	#[cfg(feature = "pgvector")]
	pub(crate) fn new(expr: SimpleExpr) -> Self {
		Self {
			node: ExpressionNode::ExistingSimpleExpr(expr),
			joins: JoinRequirements::default(),
			marker: PhantomData,
		}
	}

	pub(crate) fn from_parts(node: ExpressionNode, joins: JoinRequirements) -> Self {
		Self {
			node,
			joins,
			marker: PhantomData,
		}
	}

	#[cfg(test)]
	pub(crate) fn into_simple_expr(self) -> SimpleExpr {
		self.node.into_simple_expr()
	}

	pub(crate) fn into_parts(self) -> (ExpressionNode, JoinRequirements) {
		(self.node, self.joins)
	}

	/// Erase the result type while retaining metadata required for SQL lowering.
	pub(crate) fn into_stored_expression(self, label: Option<String>) -> StoredExpression {
		StoredExpression::new(self.node, self.joins, label)
	}

	/// Assign an identifier-safe label to this expression.
	pub fn label(self, label: impl AsRef<str>) -> Result<LabeledExpression<M, K>, Error> {
		let label = label.as_ref();
		validate_label(label)?;
		Ok(LabeledExpression {
			label: label.to_owned(),
			expression: StoredExpression::new(self.node, self.joins, Some(label.to_owned())),
			marker: PhantomData,
		})
	}

	fn default_null_ordering(&self) -> Option<NullOrdering> {
		matches!(self.node, ExpressionNode::JsonExtract { .. }).then_some(NullOrdering::Last)
	}

	/// Order this expression in ascending order.
	///
	/// Typed JSON key expressions default to `NULLS LAST` so missing keys and
	/// mismatched values appear at the end in both directions; override with
	/// [`OrderedExpression::nulls_first`].
	pub fn asc(self) -> OrderedExpression<M> {
		let nulls = self.default_null_ordering();
		OrderedExpression::new(self.into_stored_expression(None), Order::Asc, nulls)
	}

	/// Order this expression in descending order.
	///
	/// Typed JSON key expressions default to `NULLS LAST` so missing keys and
	/// mismatched values appear at the end in both directions; override with
	/// [`OrderedExpression::nulls_first`].
	pub fn desc(self) -> OrderedExpression<M> {
		let nulls = self.default_null_ordering();
		OrderedExpression::new(self.into_stored_expression(None), Order::Desc, nulls)
	}
}

impl<M, R> TypedExpression<M, R, ScalarKind>
where
	R: DatabaseField,
{
	/// Compare this scalar expression for equality.
	pub fn eq<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> TypedPredicate<M> {
		self.compare(value, ComparisonOperator::Eq)
	}

	/// Compare this scalar expression for inequality.
	pub fn ne<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> TypedPredicate<M> {
		self.compare(value, ComparisonOperator::Ne)
	}

	/// Compare this scalar expression using greater-than.
	pub fn gt<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> TypedPredicate<M> {
		self.compare(value, ComparisonOperator::Gt)
	}

	/// Compare this scalar expression using greater-than-or-equal.
	pub fn ge<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> TypedPredicate<M> {
		self.compare(value, ComparisonOperator::Gte)
	}

	/// Compatibility alias for [`Self::ge`].
	pub fn gte<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> TypedPredicate<M> {
		self.ge(value)
	}

	/// Compare this scalar expression using less-than.
	pub fn lt<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> TypedPredicate<M> {
		self.compare(value, ComparisonOperator::Lt)
	}

	/// Compare this scalar expression using less-than-or-equal.
	pub fn le<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> TypedPredicate<M> {
		self.compare(value, ComparisonOperator::Lte)
	}

	/// Compatibility alias for [`Self::le`].
	pub fn lte<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> TypedPredicate<M> {
		self.le(value)
	}

	fn compare<V: crate::orm::IntoFieldValue<R>>(
		self,
		value: V,
		operator: ComparisonOperator,
	) -> TypedPredicate<M> {
		let joins = self.joins;
		let expression = value
			.into_field_value()
			.map(|value| {
				StoredExpression::new(
					ExpressionNode::Comparison {
						left: Box::new(self.node),
						operator,
						right: Box::new(ExpressionNode::Literal(value)),
					},
					joins.clone(),
					None,
				)
			})
			.map_err(|error| error.to_string());
		TypedPredicate {
			expression,
			joins,
			marker: PhantomData,
		}
	}

	/// Match rows where this expression evaluates to SQL `NULL` (including missing
	/// JSON keys, JSON `null`, and type-mismatched JSON values).
	pub fn is_null(self) -> TypedPredicate<M> {
		let joins = self.joins;
		TypedPredicate::from_node(ExpressionNode::IsNull(Box::new(self.node)), joins)
	}

	/// Match rows where this expression is not SQL `NULL`.
	pub fn is_not_null(self) -> TypedPredicate<M> {
		let joins = self.joins;
		TypedPredicate::from_node(ExpressionNode::IsNotNull(Box::new(self.node)), joins)
	}

	/// Match rows where this expression equals any value in `values`.
	///
	/// An empty iterator matches no rows (`FALSE`).
	pub fn is_in<I, V>(self, values: I) -> TypedPredicate<M>
	where
		I: IntoIterator<Item = V>,
		V: crate::orm::IntoFieldValue<R>,
	{
		self.membership(values, false)
	}

	/// Match rows where this expression does not equal any value in `values`.
	///
	/// An empty iterator matches all rows (`TRUE`).
	pub fn not_in<I, V>(self, values: I) -> TypedPredicate<M>
	where
		I: IntoIterator<Item = V>,
		V: crate::orm::IntoFieldValue<R>,
	{
		self.membership(values, true)
	}

	/// Match rows where this expression falls within the inclusive `[lower, upper]` range.
	pub fn range<L, H>(self, lower: L, upper: H) -> TypedPredicate<M>
	where
		L: crate::orm::IntoFieldValue<R>,
		H: crate::orm::IntoFieldValue<R>,
	{
		let joins = self.joins;
		let expression = match (lower.into_field_value(), upper.into_field_value()) {
			(Ok(lower), Ok(upper)) => Ok(StoredExpression::new(
				ExpressionNode::Between {
					expr: Box::new(self.node),
					lower: Box::new(ExpressionNode::Literal(lower)),
					upper: Box::new(ExpressionNode::Literal(upper)),
				},
				joins.clone(),
				None,
			)),
			(Err(error), _) | (_, Err(error)) => Err(error.to_string()),
		};
		TypedPredicate {
			expression,
			joins,
			marker: PhantomData,
		}
	}

	fn membership<I, V>(self, values: I, negated: bool) -> TypedPredicate<M>
	where
		I: IntoIterator<Item = V>,
		V: crate::orm::IntoFieldValue<R>,
	{
		let joins = self.joins;
		let encoded = values
			.into_iter()
			.map(crate::orm::IntoFieldValue::into_field_value)
			.collect::<std::result::Result<Vec<_>, _>>();
		let expression = encoded
			.map(|values| {
				StoredExpression::new(
					ExpressionNode::In {
						expr: Box::new(self.node),
						values,
						negated,
					},
					joins.clone(),
					None,
				)
			})
			.map_err(|error| error.to_string());
		TypedPredicate {
			expression,
			joins,
			marker: PhantomData,
		}
	}
}

/// Text lookups on a scalar string expression.
///
/// `contains`, `startswith`, and `endswith` compile to `LIKE`, so their case
/// sensitivity is the backend's: case-sensitive on PostgreSQL; on MySQL it
/// follows the operand's collation (JSON key text uses `utf8mb4_bin`, so it is
/// case-sensitive); on SQLite `LIKE` ignores ASCII case. This matches the
/// ORM's other `LIKE` lookups. On PostgreSQL and MySQL, [`Self::regex`] is
/// case-sensitive regardless of collation.
impl<M> TypedExpression<M, String, ScalarKind> {
	/// Substring match (`LIKE '%value%' ESCAPE '\'`), escaping `%`, `_`, and
	/// `\` in `value`. See the impl docs for case sensitivity per backend.
	pub fn contains(self, value: impl AsRef<str>) -> TypedPredicate<M> {
		self.like_lookup(format!("%{}%", escape_like_literal(value.as_ref())), false)
	}

	/// Case-insensitive substring match (`ILIKE` on PostgreSQL, `LOWER(...) LIKE LOWER(...)`
	/// on MySQL/SQLite), escaping `%`, `_`, and `\` in `value`.
	pub fn icontains(self, value: impl AsRef<str>) -> TypedPredicate<M> {
		self.like_lookup(format!("%{}%", escape_like_literal(value.as_ref())), true)
	}

	/// Prefix match (`LIKE 'value%' ESCAPE '\'`), escaping `%`, `_`, and `\`
	/// in `value`. See the impl docs for case sensitivity per backend.
	pub fn startswith(self, value: impl AsRef<str>) -> TypedPredicate<M> {
		self.like_lookup(format!("{}%", escape_like_literal(value.as_ref())), false)
	}

	/// Case-insensitive prefix match, escaping `%`, `_`, and `\` in `value`.
	pub fn istartswith(self, value: impl AsRef<str>) -> TypedPredicate<M> {
		self.like_lookup(format!("{}%", escape_like_literal(value.as_ref())), true)
	}

	/// Suffix match (`LIKE '%value' ESCAPE '\'`), escaping `%`, `_`, and `\`
	/// in `value`. See the impl docs for case sensitivity per backend.
	pub fn endswith(self, value: impl AsRef<str>) -> TypedPredicate<M> {
		self.like_lookup(format!("%{}", escape_like_literal(value.as_ref())), false)
	}

	/// Case-insensitive suffix match, escaping `%`, `_`, and `\` in `value`.
	pub fn iendswith(self, value: impl AsRef<str>) -> TypedPredicate<M> {
		self.like_lookup(format!("%{}", escape_like_literal(value.as_ref())), true)
	}

	/// Case-insensitive exact match, escaping `%`, `_`, and `\` in `value`.
	pub fn iexact(self, value: impl AsRef<str>) -> TypedPredicate<M> {
		self.like_lookup(escape_like_literal(value.as_ref()), true)
	}

	/// Case-sensitive regular expression match (`~` on PostgreSQL,
	/// `REGEXP_LIKE(..., 'c')` on MySQL).
	///
	/// Returns `DatabaseErrorKind::Unsupported` on SQLite, which has no
	/// built-in `REGEXP` operator.
	pub fn regex(self, pattern: impl AsRef<str>) -> TypedPredicate<M> {
		self.regex_lookup(pattern.as_ref().to_owned(), false)
	}

	/// Case-insensitive regular expression match (`~*` on PostgreSQL,
	/// `REGEXP_LIKE(..., 'i')` on MySQL).
	///
	/// Returns `DatabaseErrorKind::Unsupported` on SQLite, which has no
	/// built-in `REGEXP` operator.
	pub fn iregex(self, pattern: impl AsRef<str>) -> TypedPredicate<M> {
		self.regex_lookup(pattern.as_ref().to_owned(), true)
	}

	fn like_lookup(self, pattern: String, case_insensitive: bool) -> TypedPredicate<M> {
		let joins = self.joins;
		TypedPredicate::from_node(
			ExpressionNode::Like {
				expr: Box::new(self.node),
				pattern,
				case_insensitive,
			},
			joins,
		)
	}

	fn regex_lookup(self, pattern: String, case_insensitive: bool) -> TypedPredicate<M> {
		let joins = self.joins;
		TypedPredicate::from_node(
			ExpressionNode::Regex {
				expr: Box::new(self.node),
				pattern,
				case_insensitive,
			},
			joins,
		)
	}
}

fn escape_like_literal(value: &str) -> String {
	let mut escaped = String::with_capacity(value.len());
	for ch in value.chars() {
		if matches!(ch, '\\' | '%' | '_') {
			escaped.push('\\');
		}
		escaped.push(ch);
	}
	escaped
}

impl<M, R> TypedExpression<M, R, AggregateKind>
where
	R: DatabaseField,
{
	/// Apply SQL `DISTINCT` to this aggregate's operand.
	///
	/// `COUNT(*)` has no operand and therefore cannot be made distinct.
	/// Aggregate constructors retain the shared [`AggregateKind`] return type,
	/// so this method validates the structured node instead of using a separate
	/// public type for `COUNT(*)`.
	///
	/// # Panics
	/// Panics when called for `COUNT(*)` or an aggregate-kind composition. Use
	/// [`Self::try_distinct`] when the expression is not known to be an operand
	/// aggregate node.
	pub fn distinct(self) -> Self {
		self.try_distinct()
			.unwrap_or_else(|error| panic!("{error}"))
	}

	/// Try to apply SQL `DISTINCT` to this aggregate's operand.
	///
	/// `COUNT(*)` and aggregate-kind compositions return a validation error
	/// because they are not operand aggregate nodes.
	pub fn try_distinct(mut self) -> Result<Self, Error> {
		match &mut self.node {
			ExpressionNode::Aggregate { distinct, .. } => {
				*distinct = true;
				Ok(self)
			}
			ExpressionNode::CountAll => Err(Error::Validation(
				"COUNT(*) does not support DISTINCT because it has no operand".to_owned(),
			)),
			_ => Err(Error::Validation(
				"DISTINCT is only available on operand aggregate nodes".to_owned(),
			)),
		}
	}

	/// Compare this aggregate expression for equality in a HAVING clause.
	pub fn eq<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> HavingPredicate<M> {
		self.compare(value, ComparisonOperator::Eq)
	}

	/// Compare this aggregate expression for inequality in a HAVING clause.
	pub fn ne<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> HavingPredicate<M> {
		self.compare(value, ComparisonOperator::Ne)
	}

	/// Compare this aggregate expression using greater-than in a HAVING clause.
	pub fn gt<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> HavingPredicate<M> {
		self.compare(value, ComparisonOperator::Gt)
	}

	/// Compare this aggregate expression using greater-than-or-equal in a HAVING clause.
	pub fn ge<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> HavingPredicate<M> {
		self.compare(value, ComparisonOperator::Gte)
	}

	/// Compatibility alias for [`Self::ge`].
	pub fn gte<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> HavingPredicate<M> {
		self.ge(value)
	}

	/// Compare this aggregate expression using less-than in a HAVING clause.
	pub fn lt<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> HavingPredicate<M> {
		self.compare(value, ComparisonOperator::Lt)
	}

	/// Compare this aggregate expression using less-than-or-equal in a HAVING clause.
	pub fn le<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> HavingPredicate<M> {
		self.compare(value, ComparisonOperator::Lte)
	}

	/// Compatibility alias for [`Self::le`].
	pub fn lte<V: crate::orm::IntoFieldValue<R>>(self, value: V) -> HavingPredicate<M> {
		self.le(value)
	}

	fn compare<V: crate::orm::IntoFieldValue<R>>(
		self,
		value: V,
		operator: ComparisonOperator,
	) -> HavingPredicate<M> {
		let joins = self.joins.clone();
		let node = match value.into_field_value() {
			Ok(value) => ExpressionNode::Comparison {
				left: Box::new(self.node),
				operator,
				right: Box::new(ExpressionNode::Literal(value)),
			},
			Err(error) => ExpressionNode::Invalid(format!(
				"typed aggregate comparison value could not be encoded: {error}"
			)),
		};
		HavingPredicate {
			expression: StoredExpression::new(node, joins, None),
			marker: PhantomData,
		}
	}
}

impl<M, T> From<FieldRef<M, T, GeneratedModelField>> for TypedExpression<M, T>
where
	T: DatabaseField,
{
	fn from(field: FieldRef<M, T, GeneratedModelField>) -> Self {
		Self::from_parts(
			ExpressionNode::RootColumn(RootColumnOperand {
				logical_name: field.logical_name().to_owned(),
				physical_column: field.name().to_owned(),
				storage_kind: <T::Storage as DatabaseScalar>::STORAGE_KIND,
			}),
			JoinRequirements::default(),
		)
	}
}

impl<Root, Target, Value> From<RelatedFieldRef<Root, Target, Value, GeneratedRelatedField>>
	for TypedExpression<Root, Value>
where
	Root: Model,
	Target: Model,
	Value: DatabaseField,
{
	fn from(field: RelatedFieldRef<Root, Target, Value, GeneratedRelatedField>) -> Self {
		let terminal_column = Target::field_metadata()
			.into_iter()
			.find(|metadata| metadata.name == field.name())
			.map_or_else(
				|| field.name().to_owned(),
				|metadata| metadata.db_column_name().to_owned(),
			);
		let mut relation_steps = field.path().steps().to_vec();
		if field.path().join_kind() == RelationJoinKind::Left {
			for step in &mut relation_steps {
				step.default_join_kind = RelationJoinKind::Left;
			}
		}
		Self::from_parts(
			ExpressionNode::RelatedColumn(node::RelatedColumnOperand {
				relation_steps: relation_steps.clone(),
				terminal_column,
				storage_kind: <Value::Storage as DatabaseScalar>::STORAGE_KIND,
				composite_primary_key: false,
			}),
			JoinRequirements::from_relation_steps(relation_steps),
		)
	}
}

impl<M, R, LeftKind, RightKind> Add<TypedExpression<M, R, RightKind>>
	for TypedExpression<M, R, LeftKind>
where
	LeftKind: CombineKind<RightKind>,
	RightKind: AnnotationExpressionKind,
{
	type Output = TypedExpression<M, R, <LeftKind as CombineKind<RightKind>>::Output>;

	fn add(self, right: TypedExpression<M, R, RightKind>) -> Self::Output {
		compose_arithmetic(self, right, ArithmeticOperation::Add)
	}
}

impl<M, R, LeftKind, RightKind> Sub<TypedExpression<M, R, RightKind>>
	for TypedExpression<M, R, LeftKind>
where
	LeftKind: CombineKind<RightKind>,
	RightKind: AnnotationExpressionKind,
{
	type Output = TypedExpression<M, R, <LeftKind as CombineKind<RightKind>>::Output>;

	fn sub(self, right: TypedExpression<M, R, RightKind>) -> Self::Output {
		compose_arithmetic(self, right, ArithmeticOperation::Subtract)
	}
}

impl<M, R, LeftKind, RightKind> Mul<TypedExpression<M, R, RightKind>>
	for TypedExpression<M, R, LeftKind>
where
	LeftKind: CombineKind<RightKind>,
	RightKind: AnnotationExpressionKind,
{
	type Output = TypedExpression<M, R, <LeftKind as CombineKind<RightKind>>::Output>;

	fn mul(self, right: TypedExpression<M, R, RightKind>) -> Self::Output {
		compose_arithmetic(self, right, ArithmeticOperation::Multiply)
	}
}

impl<M, R, LeftKind, RightKind> Div<TypedExpression<M, R, RightKind>>
	for TypedExpression<M, R, LeftKind>
where
	LeftKind: CombineKind<RightKind>,
	RightKind: AnnotationExpressionKind,
{
	type Output = TypedExpression<M, R, <LeftKind as CombineKind<RightKind>>::Output>;

	fn div(self, right: TypedExpression<M, R, RightKind>) -> Self::Output {
		compose_arithmetic(self, right, ArithmeticOperation::Divide)
	}
}

fn compose_arithmetic<M, R, LeftKind, RightKind>(
	left: TypedExpression<M, R, LeftKind>,
	right: TypedExpression<M, R, RightKind>,
	operation: ArithmeticOperation,
) -> TypedExpression<M, R, <LeftKind as CombineKind<RightKind>>::Output>
where
	LeftKind: CombineKind<RightKind>,
	RightKind: AnnotationExpressionKind,
{
	TypedExpression::from_parts(
		ExpressionNode::Arithmetic {
			left: Box::new(left.node),
			operation,
			right: Box::new(right.node),
		},
		left.joins.combine(right.joins),
	)
}

/// Create a typed database literal for an expression rooted at `M`.
pub fn literal<M, T: DatabaseField>(value: T) -> Result<TypedExpression<M, T>, Error> {
	let value = value
		.encode_database()
		.map(DatabaseScalar::into_database_value)
		.map_err(|error| Error::Validation(error.to_string()))?;
	Ok(TypedExpression::from_parts(
		ExpressionNode::Literal(value),
		JoinRequirements::default(),
	))
}

/// Combine two nullable-compatible expressions with SQL `COALESCE`.
pub fn coalesce<M, R, LeftKind, RightKind>(
	left: TypedExpression<M, R, LeftKind>,
	right: TypedExpression<M, R, RightKind>,
) -> TypedExpression<M, R, <LeftKind as CombineKind<RightKind>>::Output>
where
	LeftKind: CombineKind<RightKind>,
	RightKind: AnnotationExpressionKind,
{
	TypedExpression::from_parts(
		ExpressionNode::Coalesce {
			left: Box::new(left.node),
			right: Box::new(right.node),
		},
		left.joins.combine(right.joins),
	)
}

/// Start a typed SQL `CASE WHEN` expression.
pub fn case_when<M, R, K>(
	condition: TypedPredicate<M>,
	result: TypedExpression<M, R, K>,
) -> CaseWhen<M, R, K> {
	CaseWhen { condition, result }
}

/// A pending `CASE WHEN` expression that requires its `ELSE` branch.
#[derive(Debug, Clone)]
pub struct CaseWhen<M, R, K = ScalarKind> {
	condition: TypedPredicate<M>,
	result: TypedExpression<M, R, K>,
}

impl<M, R, LeftKind> CaseWhen<M, R, LeftKind> {
	/// Complete this case expression with a same-model, same-result-type fallback.
	pub fn otherwise<RightKind>(
		self,
		otherwise: TypedExpression<M, R, RightKind>,
	) -> TypedExpression<M, R, <LeftKind as CombineKind<RightKind>>::Output>
	where
		LeftKind: CombineKind<RightKind>,
		RightKind: AnnotationExpressionKind,
	{
		let (condition, condition_error) = match self.condition.expression {
			Ok(expression) => (expression.node, None),
			Err(message) => (
				ExpressionNode::ExistingSimpleExpr(Expr::cust("FALSE").into_simple_expr()),
				Some(message),
			),
		};
		TypedExpression::from_parts(
			ExpressionNode::Case {
				condition: Box::new(condition),
				condition_error,
				result: Box::new(self.result.node),
				otherwise: Some(Box::new(otherwise.node)),
			},
			self.condition
				.joins
				.combine(self.result.joins)
				.combine(otherwise.joins),
		)
	}
}

/// An expression whose result type has been erased after applying a label.
#[derive(Debug)]
pub struct LabeledExpression<M, K = ScalarKind> {
	label: String,
	expression: StoredExpression,
	marker: PhantomData<fn() -> (M, K)>,
}

impl<M, K> Clone for LabeledExpression<M, K> {
	fn clone(&self) -> Self {
		Self {
			label: self.label.clone(),
			expression: self.expression.clone(),
			marker: PhantomData,
		}
	}
}

impl<M, K> LabeledExpression<M, K> {
	/// Return the validated SQL label for this expression.
	pub fn label(&self) -> &str {
		&self.label
	}

	// Annotation projection planning consumes the erased expression representation.
	#[allow(dead_code)]
	pub(crate) fn into_stored_expression(self) -> StoredExpression {
		self.expression
	}
}

pub(crate) fn validate_label(label: &str) -> Result<(), Error> {
	if label.is_empty() || label.len() > 63 || !label.is_ascii() {
		return Err(Error::Validation(
			"aggregate label must be 1 to 63 ASCII bytes".to_owned(),
		));
	}
	let first = label.as_bytes()[0];
	if !first.is_ascii_alphabetic() && first != b'_' {
		return Err(Error::Validation(
			"aggregate label must start with an ASCII letter or underscore".to_owned(),
		));
	}
	if !label
		.as_bytes()
		.iter()
		.all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
	{
		return Err(Error::Validation(
			"aggregate label must contain only ASCII letters, digits, or underscores".to_owned(),
		));
	}
	Ok(())
}

/// A boolean SQL expression rooted in model `M`.
#[derive(Debug, Clone)]
pub struct TypedPredicate<M> {
	pub(crate) expression: Result<StoredExpression, String>,
	pub(crate) joins: JoinRequirements,
	marker: PhantomData<fn() -> M>,
}

impl<M> TypedPredicate<M> {
	pub(crate) fn from_node(node: ExpressionNode, joins: JoinRequirements) -> Self {
		let expression = Ok(StoredExpression::new(node, joins.clone(), None));
		Self {
			expression,
			joins,
			marker: PhantomData,
		}
	}

	pub(crate) fn from_error(message: impl Into<String>, joins: JoinRequirements) -> Self {
		Self {
			expression: Err(message.into()),
			joins,
			marker: PhantomData,
		}
	}
}

/// A boolean aggregate comparison to be compiled as a HAVING predicate.
#[derive(Debug, Clone)]
pub struct HavingPredicate<M> {
	/// Structured aggregate comparison consumed by the query planner.
	pub(crate) expression: StoredExpression,
	marker: PhantomData<fn() -> M>,
}

impl<M> HavingPredicate<M> {
	/// Erase the model marker after the root type has been checked by `QuerySet`.
	pub(crate) fn into_stored_expression(self) -> StoredExpression {
		self.expression
	}
}

/// A model-rooted expression with an ordering direction.
#[derive(Debug, Clone)]
pub struct OrderedExpression<M> {
	pub(crate) expression: StoredExpression,
	pub(crate) order: Order,
	pub(crate) nulls: Option<NullOrdering>,
	marker: PhantomData<fn() -> M>,
}

impl<M> OrderedExpression<M> {
	fn new(expression: StoredExpression, order: Order, nulls: Option<NullOrdering>) -> Self {
		Self {
			expression,
			order,
			nulls,
			marker: PhantomData,
		}
	}

	/// Place `NULL` / missing values before non-`NULL` values in this ordering.
	pub fn nulls_first(mut self) -> Self {
		self.nulls = Some(NullOrdering::First);
		self
	}

	/// Place `NULL` / missing values after non-`NULL` values in this ordering.
	pub fn nulls_last(mut self) -> Self {
		self.nulls = Some(NullOrdering::Last);
		self
	}
}

impl<M> crate::orm::query::QueryFilterInput<M> for TypedPredicate<M>
where
	M: Model,
{
	fn into_filter_condition(self) -> crate::orm::query::FilterCondition {
		crate::orm::query::FilterCondition::Single(crate::orm::query::Filter::typed_predicate(self))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::orm::expressions::{FieldRef, GeneratedModelField};
	use crate::orm::query_fields::literal;
	use reinhardt_core::exception::Error;
	use reinhardt_query::prelude::{PostgresQueryBuilder, Query, QueryStatementBuilder};

	#[rstest::rstest]
	fn epoch_extraction_qualifies_its_model_operand() {
		// Arrange
		let expression = reinhardt_query::Func::pg_extract_epoch(Expr::col("occurred_at").into());
		// Act
		let sql = Query::select()
			.expr(qualify_model_root(&expression, "root"))
			.to_string(PostgresQueryBuilder);
		// Assert
		assert_eq!(sql, "SELECT EXTRACT(EPOCH FROM \"root\".\"occurred_at\")");
	}

	#[rstest::rstest]
	#[case(false, r#"SELECT "root"."name" LIKE "root"."pattern" ESCAPE '\'"#)]
	#[case(true, r#"SELECT ("root"."name" ILIKE "root"."pattern" ESCAPE '\')"#)]
	fn escaped_like_qualifies_both_model_operands(
		#[case] insensitive: bool,
		#[case] expected: &str,
	) {
		// Arrange
		let operands = (
			Box::new(Expr::col("name").into()),
			Box::new(Expr::col("pattern").into()),
		);
		let expression = if insensitive {
			SimpleExpr::InsensitiveLikeWithEscape(operands.0, operands.1)
		} else {
			SimpleExpr::LikeWithEscape(operands.0, operands.1)
		};

		// Act
		let qualified = qualify_model_root(&expression, "root");
		let sql = Query::select()
			.expr(qualified)
			.to_string(PostgresQueryBuilder);

		// Assert
		assert_eq!(sql, expected);
	}

	#[derive(Clone)]
	struct TestModel;

	#[derive(Clone, serde::Deserialize, serde::Serialize)]
	struct RejectingValue;

	impl crate::orm::DatabaseField for RejectingValue {
		type Storage = i64;

		fn encode_database(&self) -> Result<Self::Storage, crate::orm::FieldCodecError> {
			Err(crate::orm::FieldCodecError::Serialization(
				"rejected test value".to_owned(),
			))
		}

		fn decode_database(
			_value: Self::Storage,
			_context: &crate::orm::FieldCodecContext,
		) -> Result<Self, crate::orm::FieldCodecError> {
			Ok(Self)
		}
	}

	fn typed_i64_expression() -> TypedExpression<TestModel, i64> {
		literal(42_i64).expect("integer literals are valid database values")
	}

	fn generated_i64_field(name: &'static str) -> FieldRef<TestModel, i64, GeneratedModelField> {
		// SAFETY: the test fixture declares a distinct i64-backed model column for each name.
		unsafe { FieldRef::from_generated_model_field_with_names(name, name) }
	}

	#[test]
	fn scalar_comparison_retains_field_encoding_failure() {
		let field: FieldRef<TestModel, RejectingValue, GeneratedModelField> =
			unsafe { FieldRef::from_generated_model_field_with_names("rejecting", "rejecting") };
		let predicate = TypedExpression::from(field).eq(RejectingValue);

		assert!(matches!(
			predicate.expression,
			Err(message) if message.contains("rejected test value")
		));
	}

	#[test]
	fn label_accepts_a_valid_ascii_identifier() {
		assert!(typed_i64_expression().label("total_1").is_ok());
	}

	#[test]
	fn label_rejects_an_empty_identifier() {
		assert!(matches!(
			typed_i64_expression().label(""),
			Err(Error::Validation(message)) if message == "aggregate label must be 1 to 63 ASCII bytes"
		));
	}

	#[test]
	fn label_rejects_an_identifier_starting_with_a_digit() {
		assert!(matches!(
			typed_i64_expression().label("9total"),
			Err(Error::Validation(message)) if message == "aggregate label must start with an ASCII letter or underscore"
		));
	}

	#[test]
	fn label_rejects_invalid_identifier_forms() {
		assert!(typed_i64_expression().label("a".repeat(64)).is_err());
		assert!(typed_i64_expression().label("total-value").is_err());
		assert!(typed_i64_expression().label("合計").is_err());
	}

	#[test]
	fn identical_structured_nodes_are_deduplicated() {
		let first = typed_i64_expression()
			.label("first")
			.expect("valid label must succeed");
		let duplicate = typed_i64_expression()
			.label("duplicate")
			.expect("valid label must succeed");

		let unique = StoredExpression::deduplicate(vec![first.expression, duplicate.expression]);

		assert_eq!(unique.len(), 1);
	}

	#[test]
	fn distinct_physical_columns_are_not_deduplicated() {
		let first: TypedExpression<TestModel, i64> = generated_i64_field("first_total").into();
		let second: TypedExpression<TestModel, i64> = generated_i64_field("second_total").into();
		let first = first.label("first").expect("valid label must succeed");
		let second = second.label("second").expect("valid label must succeed");

		let unique = StoredExpression::deduplicate(vec![first.expression, second.expression]);

		assert_eq!(unique.len(), 2);
	}

	#[test]
	fn identical_case_nodes_are_deduplicated() {
		let first = case_when(
			literal(1.0_f64)
				.expect("floating point literals are valid database values")
				.eq(1.0),
			typed_i64_expression(),
		)
		.otherwise(typed_i64_expression())
		.label("first")
		.expect("valid label must succeed");
		let duplicate = case_when(
			literal(1.0_f64)
				.expect("floating point literals are valid database values")
				.eq(1.0),
			typed_i64_expression(),
		)
		.otherwise(typed_i64_expression())
		.label("duplicate")
		.expect("valid label must succeed");

		let unique = StoredExpression::deduplicate(vec![first.expression, duplicate.expression]);

		assert_eq!(unique.len(), 1);
	}

	#[test]
	fn distinct_operand_aggregate_retains_structured_state_and_renders_sql() {
		let expression = crate::orm::func::sum(generated_i64_field("total")).distinct();
		let (node, _) = expression.clone().into_parts();

		assert!(matches!(
			node,
			ExpressionNode::Aggregate { distinct: true, .. }
		));

		let mut statement = Query::select();
		statement
			.expr(expression.into_simple_expr())
			.from("test_models");
		assert_eq!(
			statement.to_string(PostgresQueryBuilder),
			r#"SELECT SUM(DISTINCT "total") FROM "test_models""#
		);
	}

	#[test]
	fn count_all_rejects_distinct_without_creating_operand_state() {
		assert!(matches!(
			crate::orm::func::count_all::<TestModel>().try_distinct(),
			Err(Error::Validation(message)) if message == "COUNT(*) does not support DISTINCT because it has no operand"
		));
	}

	#[test]
	fn composed_aggregate_rejects_distinct_without_panicking() {
		let expression = crate::orm::func::sum(generated_i64_field("total"))
			+ literal::<TestModel, _>(1_i64).expect("integer literals are valid database values");

		assert!(matches!(
			expression.try_distinct(),
			Err(Error::Validation(message)) if message == "DISTINCT is only available on operand aggregate nodes"
		));
	}

	#[test]
	#[should_panic(expected = "COUNT(*) does not support DISTINCT")]
	fn count_all_distinct_panics_to_preserve_the_operand_only_contract() {
		let _ = crate::orm::func::count_all::<TestModel>().distinct();
	}
}
