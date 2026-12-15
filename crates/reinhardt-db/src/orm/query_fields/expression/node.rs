//! Structured expression nodes and relation-join requirements.

use super::super::comparison::ComparisonOperator;
use super::kind::AggregateOutputKind;
use super::operand::{AggregateOperation, ArithmeticOperation};
use crate::orm::field_codec::{DatabaseStorageKind, DatabaseValue};
use crate::orm::relations::RelationStep;
#[cfg(test)]
use reinhardt_query::prelude::{Alias, BinOper, Expr, ExprTrait, Func, Keyword};
use reinhardt_query::prelude::{JsonContainsValue, JsonPathSegment, JsonReadType, SimpleExpr};

/// Root-column metadata retained independently from rendered SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RootColumnOperand {
	pub(crate) logical_name: String,
	pub(crate) physical_column: String,
	pub(crate) storage_kind: DatabaseStorageKind,
}

/// Related-column metadata retained independently from rendered SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RelatedColumnOperand {
	pub(crate) relation_steps: Vec<RelationStep>,
	pub(crate) terminal_column: String,
	pub(crate) storage_kind: DatabaseStorageKind,
	/// Whether the terminal relation target has a composite primary key.
	pub(crate) composite_primary_key: bool,
}

/// Relation joins required by an expression node.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct JoinRequirements {
	pub(crate) paths: Vec<Vec<RelationStep>>,
}

impl JoinRequirements {
	pub(crate) fn from_relation_steps(relation_steps: Vec<RelationStep>) -> Self {
		if relation_steps.is_empty() {
			Self::default()
		} else {
			Self {
				paths: vec![relation_steps],
			}
		}
	}

	pub(crate) fn combine(mut self, other: Self) -> Self {
		for path in other.paths {
			if !self.paths.contains(&path) {
				self.paths.push(path);
			}
		}
		self
	}
}

/// A typed expression represented as structured metadata rather than raw SQL.
#[derive(Debug, Clone)]
pub(crate) enum ExpressionNode {
	/// A column on the root model.
	RootColumn(RootColumnOperand),
	/// A column reached through generated relation steps.
	RelatedColumn(RelatedColumnOperand),
	/// A typed, database-bound literal.
	Literal(DatabaseValue),
	/// An aggregate operation applied to an operand.
	Aggregate {
		operation: AggregateOperation,
		operand: Box<Self>,
		distinct: bool,
		output_kind: Option<AggregateOutputKind>,
	},
	/// A `COUNT(*)` operation with no column operand.
	CountAll,
	/// An arithmetic operation applied to two operands.
	Arithmetic {
		left: Box<Self>,
		operation: ArithmeticOperation,
		right: Box<Self>,
	},
	/// A single-branch conditional expression.
	Case {
		condition: Box<Self>,
		condition_error: Option<String>,
		result: Box<Self>,
		otherwise: Option<Box<Self>>,
	},
	/// A two-operand coalescing expression.
	Coalesce { left: Box<Self>, right: Box<Self> },
	/// A comparison between two typed expressions.
	Comparison {
		left: Box<Self>,
		operator: ComparisonOperator,
		right: Box<Self>,
	},
	/// SQL `IS NULL`.
	IsNull(Box<Self>),
	/// SQL `IS NOT NULL`.
	IsNotNull(Box<Self>),
	/// SQL `IN (...)` or `NOT IN (...)` with typed bound values.
	In {
		expr: Box<Self>,
		values: Vec<DatabaseValue>,
		negated: bool,
	},
	/// SQL `BETWEEN lower AND upper`.
	Between {
		expr: Box<Self>,
		lower: Box<Self>,
		upper: Box<Self>,
	},
	/// Escaped SQL `LIKE` or case-insensitive `LIKE`/`ILIKE` with bound pattern.
	Like {
		expr: Box<Self>,
		pattern: String,
		case_insensitive: bool,
	},
	/// Regular expression match with bound pattern.
	Regex {
		expr: Box<Self>,
		pattern: String,
		case_insensitive: bool,
	},
	/// Type-guarded scalar extraction from a JSON column.
	JsonExtract {
		target: Box<Self>,
		path: Vec<JsonPathSegment>,
		read_as: JsonReadType,
	},
	/// Whether a JSON path resolves to any value (including JSON `null`).
	JsonExists {
		target: Box<Self>,
		path: Vec<JsonPathSegment>,
	},
	/// Whether a JSON path resolves specifically to JSON `null`.
	JsonIsNull {
		target: Box<Self>,
		path: Vec<JsonPathSegment>,
	},
	/// JSON object containment predicate with scalar leaves.
	JsonContains {
		target: Box<Self>,
		entries: Vec<(Vec<JsonPathSegment>, JsonContainsValue)>,
	},
	/// A pre-existing query-builder expression retained for compatibility.
	ExistingSimpleExpr(SimpleExpr),
	/// A deferred validation failure retained by an infallible expression builder.
	Invalid(String),
}

impl ExpressionNode {
	#[cfg(test)]
	pub(crate) fn into_simple_expr(self) -> SimpleExpr {
		match self {
			Self::RootColumn(operand) => {
				Expr::col(Alias::new(operand.physical_column)).into_simple_expr()
			}
			Self::RelatedColumn(operand) => {
				Expr::col(Alias::new(operand.terminal_column)).into_simple_expr()
			}
			Self::Literal(value) => {
				Expr::value(crate::orm::database_value_to_query_value(value)).into_simple_expr()
			}
			Self::Aggregate {
				operation,
				operand,
				distinct,
				..
			} => {
				let operand = operand.into_simple_expr();
				let operand = if distinct {
					SimpleExpr::CustomWithExpr("DISTINCT ?".to_owned(), vec![operand])
				} else {
					operand
				};
				match operation {
					AggregateOperation::Count => Func::count(operand),
					AggregateOperation::Sum => Func::sum(operand),
					AggregateOperation::Average => Func::avg(operand),
					AggregateOperation::Minimum => Func::min(operand),
					AggregateOperation::Maximum => Func::max(operand),
				}
			}
			Self::CountAll => Func::count(Expr::asterisk().into_simple_expr()),
			Self::Arithmetic {
				left,
				operation,
				right,
			} => SimpleExpr::Binary(
				Box::new(left.into_simple_expr()),
				match operation {
					ArithmeticOperation::Add => BinOper::Add,
					ArithmeticOperation::Subtract => BinOper::Sub,
					ArithmeticOperation::Multiply => BinOper::Mul,
					ArithmeticOperation::Divide => BinOper::Div,
				},
				Box::new(right.into_simple_expr()),
			),
			Self::Case {
				condition,
				condition_error: _,
				result,
				otherwise,
			} => {
				let case =
					Expr::case().when(condition.into_simple_expr(), result.into_simple_expr());
				match otherwise {
					Some(otherwise) => case
						.else_result(otherwise.into_simple_expr())
						.into_simple_expr(),
					None => case.build().into_simple_expr(),
				}
			}
			Self::Coalesce { left, right } => {
				Func::coalesce(vec![left.into_simple_expr(), right.into_simple_expr()])
			}
			Self::Comparison {
				left,
				operator,
				right,
			} => {
				let left = left.into_simple_expr();
				let right = right.into_simple_expr();
				match operator {
					ComparisonOperator::Eq => left.eq(right),
					ComparisonOperator::Ne => left.ne(right),
					ComparisonOperator::Gt => left.gt(right),
					ComparisonOperator::Gte => left.gte(right),
					ComparisonOperator::Lt => left.lt(right),
					ComparisonOperator::Lte => left.lte(right),
				}
			}
			Self::IsNull(inner) => inner.into_simple_expr().is_null(),
			Self::IsNotNull(inner) => inner.into_simple_expr().is_not_null(),
			Self::In {
				expr,
				values,
				negated,
			} => {
				if values.is_empty() {
					return SimpleExpr::Constant(if negated {
						Keyword::True
					} else {
						Keyword::False
					});
				}
				let left = expr.into_simple_expr();
				let vals: Vec<_> = values
					.into_iter()
					.map(crate::orm::database_value_to_query_value)
					.collect();
				if negated {
					left.is_not_in(vals)
				} else {
					left.is_in(vals)
				}
			}
			Self::Between { expr, lower, upper } => expr
				.into_simple_expr()
				.between(lower.into_simple_expr(), upper.into_simple_expr()),
			Self::Like {
				expr,
				pattern,
				case_insensitive,
			} => {
				let left = Box::new(expr.into_simple_expr());
				let right = Box::new(Expr::val(pattern).into_simple_expr());
				if case_insensitive {
					SimpleExpr::InsensitiveLikeWithEscape(left, right)
				} else {
					SimpleExpr::LikeWithEscape(left, right)
				}
			}
			Self::Regex {
				expr,
				pattern,
				case_insensitive,
			} => SimpleExpr::Regex {
				expr: Box::new(expr.into_simple_expr()),
				pattern: Box::new(Expr::val(pattern).into_simple_expr()),
				case_insensitive,
			},
			Self::JsonExtract {
				target,
				path,
				read_as,
			} => SimpleExpr::JsonExtract {
				expr: Box::new(target.into_simple_expr()),
				path,
				read_as,
			},
			Self::JsonExists { target, path } => SimpleExpr::JsonExists {
				expr: Box::new(target.into_simple_expr()),
				path,
			},
			Self::JsonIsNull { target, path } => SimpleExpr::JsonIsNull {
				expr: Box::new(target.into_simple_expr()),
				path,
			},
			Self::JsonContains { target, entries } => SimpleExpr::JsonContains {
				expr: Box::new(target.into_simple_expr()),
				entries,
			},
			Self::ExistingSimpleExpr(expression) => expression,
			Self::Invalid(_) => Expr::cust("FALSE").into_simple_expr(),
		}
	}

	// Annotation projection planning consumes structural equality to deduplicate repeated expressions.
	#[allow(dead_code)]
	pub(crate) fn structurally_eq(&self, other: &Self) -> bool {
		match (self, other) {
			(Self::RootColumn(left), Self::RootColumn(right)) => left == right,
			(Self::RelatedColumn(left), Self::RelatedColumn(right)) => left == right,
			(Self::Literal(left), Self::Literal(right)) => left == right,
			(
				Self::Aggregate {
					operation: left_operation,
					operand: left_operand,
					distinct: left_distinct,
					output_kind: left_output_kind,
				},
				Self::Aggregate {
					operation: right_operation,
					operand: right_operand,
					distinct: right_distinct,
					output_kind: right_output_kind,
				},
			) => {
				left_operation == right_operation
					&& left_distinct == right_distinct
					&& left_output_kind == right_output_kind
					&& left_operand.structurally_eq(right_operand)
			}
			(Self::CountAll, Self::CountAll) => true,
			(
				Self::Arithmetic {
					left: left_left,
					operation: left_operation,
					right: left_right,
				},
				Self::Arithmetic {
					left: right_left,
					operation: right_operation,
					right: right_right,
				},
			) => {
				left_operation == right_operation
					&& left_left.structurally_eq(right_left)
					&& left_right.structurally_eq(right_right)
			}
			(
				Self::Case {
					condition: left_condition,
					condition_error: left_condition_error,
					result: left_result,
					otherwise: left_otherwise,
				},
				Self::Case {
					condition: right_condition,
					condition_error: right_condition_error,
					result: right_result,
					otherwise: right_otherwise,
				},
			) => {
				left_condition.structurally_eq(right_condition)
					&& left_condition_error == right_condition_error
					&& left_result.structurally_eq(right_result)
					&& match (left_otherwise, right_otherwise) {
						(Some(left), Some(right)) => left.structurally_eq(right),
						(None, None) => true,
						_ => false,
					}
			}
			(
				Self::Coalesce {
					left: left_left,
					right: left_right,
				},
				Self::Coalesce {
					left: right_left,
					right: right_right,
				},
			) => left_left.structurally_eq(right_left) && left_right.structurally_eq(right_right),
			(
				Self::Comparison {
					left: left_left,
					operator: left_operator,
					right: left_right,
				},
				Self::Comparison {
					left: right_left,
					operator: right_operator,
					right: right_right,
				},
			) => {
				left_operator == right_operator
					&& left_left.structurally_eq(right_left)
					&& left_right.structurally_eq(right_right)
			}
			(Self::IsNull(left), Self::IsNull(right)) => left.structurally_eq(right),
			(Self::IsNotNull(left), Self::IsNotNull(right)) => left.structurally_eq(right),
			(
				Self::In {
					expr: left_expr,
					values: left_values,
					negated: left_negated,
				},
				Self::In {
					expr: right_expr,
					values: right_values,
					negated: right_negated,
				},
			) => {
				left_negated == right_negated
					&& left_values == right_values
					&& left_expr.structurally_eq(right_expr)
			}
			(
				Self::Between {
					expr: left_expr,
					lower: left_lower,
					upper: left_upper,
				},
				Self::Between {
					expr: right_expr,
					lower: right_lower,
					upper: right_upper,
				},
			) => {
				left_expr.structurally_eq(right_expr)
					&& left_lower.structurally_eq(right_lower)
					&& left_upper.structurally_eq(right_upper)
			}
			(
				Self::Like {
					expr: left_expr,
					pattern: left_pattern,
					case_insensitive: left_ci,
				},
				Self::Like {
					expr: right_expr,
					pattern: right_pattern,
					case_insensitive: right_ci,
				},
			)
			| (
				Self::Regex {
					expr: left_expr,
					pattern: left_pattern,
					case_insensitive: left_ci,
				},
				Self::Regex {
					expr: right_expr,
					pattern: right_pattern,
					case_insensitive: right_ci,
				},
			) => {
				left_ci == right_ci
					&& left_pattern == right_pattern
					&& left_expr.structurally_eq(right_expr)
			}
			(
				Self::JsonExtract {
					target: left_target,
					path: left_path,
					read_as: left_read_as,
				},
				Self::JsonExtract {
					target: right_target,
					path: right_path,
					read_as: right_read_as,
				},
			) => {
				left_read_as == right_read_as
					&& left_path == right_path
					&& left_target.structurally_eq(right_target)
			}
			(
				Self::JsonExists {
					target: left_target,
					path: left_path,
				},
				Self::JsonExists {
					target: right_target,
					path: right_path,
				},
			)
			| (
				Self::JsonIsNull {
					target: left_target,
					path: left_path,
				},
				Self::JsonIsNull {
					target: right_target,
					path: right_path,
				},
			) => left_path == right_path && left_target.structurally_eq(right_target),
			(
				Self::JsonContains {
					target: left_target,
					entries: left_entries,
				},
				Self::JsonContains {
					target: right_target,
					entries: right_entries,
				},
			) => left_entries == right_entries && left_target.structurally_eq(right_target),
			(Self::ExistingSimpleExpr(left), Self::ExistingSimpleExpr(right)) => {
				format!("{left:?}") == format!("{right:?}")
			}
			(Self::Invalid(left), Self::Invalid(right)) => left == right,
			_ => false,
		}
	}
}

/// Expression data stored after its result type is erased by a label.
#[derive(Debug, Clone)]
pub(crate) struct StoredExpression {
	// Annotation projection planning consumes these fields after a result type is erased by a label.
	#[allow(dead_code)]
	pub(crate) node: ExpressionNode,
	// Annotation projection planning consumes these fields after a result type is erased by a label.
	#[allow(dead_code)]
	pub(crate) joins: JoinRequirements,
	/// Aggregate result storage metadata, when this expression is an aggregate.
	pub(crate) output: Option<AggregateOutputKind>,
	/// Aggregate function represented by this expression, when applicable.
	pub(crate) aggregate_function: Option<TypedAggregateFn>,
	/// Scalar storage metadata used to decode MIN/MAX aggregate results.
	pub(crate) aggregate_storage_kind: Option<DatabaseStorageKind>,
	/// Optional identifier retained with the erased expression.
	// Annotation projection planning consumes this label in the next query phase.
	#[allow(dead_code)]
	pub(crate) label: Option<String>,
}

impl StoredExpression {
	pub(crate) fn contains_aggregate(&self) -> bool {
		self.node.contains_aggregate()
	}
	pub(crate) fn new(
		node: ExpressionNode,
		joins: JoinRequirements,
		label: Option<String>,
	) -> Self {
		let output = node.aggregate_output_kind();
		let aggregate_function = node.aggregate_function();
		let aggregate_storage_kind = node.aggregate_storage_kind();
		Self {
			node,
			joins,
			output,
			aggregate_function,
			aggregate_storage_kind,
			label,
		}
	}

	// Annotation projection planning consumes structural equality to deduplicate repeated expressions.
	#[allow(dead_code)]
	pub(crate) fn structurally_eq(&self, other: &Self) -> bool {
		self.joins == other.joins
			&& self.output == other.output
			&& self.aggregate_function == other.aggregate_function
			&& self.aggregate_storage_kind == other.aggregate_storage_kind
			&& self.node.structurally_eq(&other.node)
	}

	// Annotation projection planning consumes this helper when building a SELECT list.
	#[allow(dead_code)]
	pub(crate) fn deduplicate(expressions: Vec<Self>) -> Vec<Self> {
		let mut unique = Vec::with_capacity(expressions.len());
		for expression in expressions {
			if !unique
				.iter()
				.any(|existing: &Self| existing.structurally_eq(&expression))
			{
				unique.push(expression);
			}
		}
		unique
	}
}

impl ExpressionNode {
	pub(crate) fn contains_aggregate(&self) -> bool {
		match self {
			Self::Aggregate { .. } | Self::CountAll => true,
			Self::Arithmetic { left, right, .. } | Self::Coalesce { left, right } => {
				left.contains_aggregate() || right.contains_aggregate()
			}
			Self::Comparison { left, right, .. } => {
				left.contains_aggregate() || right.contains_aggregate()
			}
			Self::Between { expr, lower, upper } => {
				expr.contains_aggregate()
					|| lower.contains_aggregate()
					|| upper.contains_aggregate()
			}
			Self::IsNull(inner)
			| Self::IsNotNull(inner)
			| Self::In { expr: inner, .. }
			| Self::Like { expr: inner, .. }
			| Self::Regex { expr: inner, .. }
			| Self::JsonExtract { target: inner, .. }
			| Self::JsonExists { target: inner, .. }
			| Self::JsonIsNull { target: inner, .. }
			| Self::JsonContains { target: inner, .. } => inner.contains_aggregate(),
			Self::Case {
				result, otherwise, ..
			} => {
				result.contains_aggregate()
					|| otherwise.as_deref().is_some_and(Self::contains_aggregate)
			}
			_ => false,
		}
	}

	pub(crate) fn scalar_grouping_nodes(&self) -> Vec<Self> {
		if !self.contains_aggregate() {
			return vec![self.clone()];
		}
		match self {
			Self::Arithmetic { left, right, .. }
			| Self::Coalesce { left, right }
			| Self::Comparison { left, right, .. } => left
				.scalar_grouping_nodes()
				.into_iter()
				.chain(right.scalar_grouping_nodes())
				.collect(),
			Self::Between { expr, lower, upper } => expr
				.scalar_grouping_nodes()
				.into_iter()
				.chain(lower.scalar_grouping_nodes())
				.chain(upper.scalar_grouping_nodes())
				.collect(),
			Self::IsNull(inner)
			| Self::IsNotNull(inner)
			| Self::In { expr: inner, .. }
			| Self::Like { expr: inner, .. }
			| Self::Regex { expr: inner, .. }
			| Self::JsonExtract { target: inner, .. }
			| Self::JsonExists { target: inner, .. }
			| Self::JsonIsNull { target: inner, .. }
			| Self::JsonContains { target: inner, .. } => inner.scalar_grouping_nodes(),
			Self::Case {
				condition,
				result,
				otherwise,
				..
			} => condition
				.scalar_grouping_nodes()
				.into_iter()
				.chain(result.scalar_grouping_nodes())
				.chain(
					otherwise
						.iter()
						.flat_map(|node| node.scalar_grouping_nodes()),
				)
				.collect(),
			Self::Aggregate { .. } | Self::CountAll => Vec::new(),
			_ => vec![self.clone()],
		}
	}

	fn aggregate_output_kind(&self) -> Option<AggregateOutputKind> {
		match self {
			Self::Aggregate { output_kind, .. } => *output_kind,
			Self::CountAll => Some(AggregateOutputKind::I64),
			Self::Arithmetic { left, right, .. } | Self::Coalesce { left, right } => left
				.aggregate_output_kind()
				.or_else(|| right.aggregate_output_kind()),
			Self::Case {
				result, otherwise, ..
			} => result.aggregate_output_kind().or_else(|| {
				otherwise
					.as_deref()
					.and_then(ExpressionNode::aggregate_output_kind)
			}),
			Self::Comparison { left, right, .. } => left
				.aggregate_output_kind()
				.or_else(|| right.aggregate_output_kind()),
			Self::Between { expr, lower, upper } => expr
				.aggregate_output_kind()
				.or_else(|| lower.aggregate_output_kind())
				.or_else(|| upper.aggregate_output_kind()),
			Self::IsNull(inner)
			| Self::IsNotNull(inner)
			| Self::In { expr: inner, .. }
			| Self::Like { expr: inner, .. }
			| Self::Regex { expr: inner, .. } => inner.aggregate_output_kind(),
			_ => None,
		}
	}

	fn aggregate_function(&self) -> Option<TypedAggregateFn> {
		match self {
			Self::Aggregate { operation, .. } => Some(match operation {
				AggregateOperation::Count => TypedAggregateFn::Count,
				AggregateOperation::Sum => TypedAggregateFn::Sum,
				AggregateOperation::Average => TypedAggregateFn::Avg,
				AggregateOperation::Minimum => TypedAggregateFn::Min,
				AggregateOperation::Maximum => TypedAggregateFn::Max,
			}),
			Self::CountAll => Some(TypedAggregateFn::Count),
			Self::Arithmetic { left, right, .. } | Self::Coalesce { left, right } => left
				.aggregate_function()
				.or_else(|| right.aggregate_function()),
			Self::Case {
				result, otherwise, ..
			} => result.aggregate_function().or_else(|| {
				otherwise
					.as_deref()
					.and_then(ExpressionNode::aggregate_function)
			}),
			Self::Comparison { left, right, .. } => left
				.aggregate_function()
				.or_else(|| right.aggregate_function()),
			Self::Between { expr, lower, upper } => expr
				.aggregate_function()
				.or_else(|| lower.aggregate_function())
				.or_else(|| upper.aggregate_function()),
			Self::IsNull(inner)
			| Self::IsNotNull(inner)
			| Self::In { expr: inner, .. }
			| Self::Like { expr: inner, .. }
			| Self::Regex { expr: inner, .. } => inner.aggregate_function(),
			_ => None,
		}
	}

	fn aggregate_storage_kind(&self) -> Option<DatabaseStorageKind> {
		match self {
			Self::Aggregate { operand, .. } => operand.scalar_storage_kind(),
			Self::Arithmetic { left, right, .. } | Self::Coalesce { left, right } => left
				.scalar_storage_kind()
				.or_else(|| right.scalar_storage_kind()),
			Self::Case {
				result, otherwise, ..
			} => result
				.scalar_storage_kind()
				.or_else(|| otherwise.as_deref().and_then(Self::scalar_storage_kind)),
			Self::Comparison { left, right, .. } => left
				.scalar_storage_kind()
				.or_else(|| right.scalar_storage_kind()),
			_ => None,
		}
	}

	pub(crate) fn scalar_storage_kind(&self) -> Option<DatabaseStorageKind> {
		scalar_storage_kind(self)
	}

	pub(crate) fn contains_json_operation(&self) -> bool {
		match self {
			Self::JsonExtract { .. }
			| Self::JsonExists { .. }
			| Self::JsonIsNull { .. }
			| Self::JsonContains { .. } => true,
			Self::Aggregate { operand, .. }
			| Self::IsNull(operand)
			| Self::IsNotNull(operand)
			| Self::In { expr: operand, .. }
			| Self::Like { expr: operand, .. }
			| Self::Regex { expr: operand, .. } => operand.contains_json_operation(),
			Self::Arithmetic { left, right, .. }
			| Self::Coalesce { left, right }
			| Self::Comparison { left, right, .. } => {
				left.contains_json_operation() || right.contains_json_operation()
			}
			Self::Between { expr, lower, upper } => {
				expr.contains_json_operation()
					|| lower.contains_json_operation()
					|| upper.contains_json_operation()
			}
			Self::Case {
				condition,
				result,
				otherwise,
				..
			} => {
				condition.contains_json_operation()
					|| result.contains_json_operation()
					|| otherwise
						.as_deref()
						.is_some_and(Self::contains_json_operation)
			}
			Self::RootColumn(_)
			| Self::RelatedColumn(_)
			| Self::Literal(_)
			| Self::CountAll
			| Self::ExistingSimpleExpr(_)
			| Self::Invalid(_) => false,
		}
	}

	pub(crate) fn rewrite_subtrees<F>(&self, mapper: &mut F) -> Self
	where
		F: FnMut(&Self) -> Option<Self>,
	{
		if let Some(replacement) = mapper(self) {
			return replacement;
		}
		match self {
			Self::RootColumn(_)
			| Self::RelatedColumn(_)
			| Self::Literal(_)
			| Self::CountAll
			| Self::ExistingSimpleExpr(_)
			| Self::Invalid(_) => self.clone(),
			Self::Aggregate {
				operation,
				operand,
				distinct,
				output_kind,
			} => Self::Aggregate {
				operation: *operation,
				operand: Box::new(operand.rewrite_subtrees(mapper)),
				distinct: *distinct,
				output_kind: *output_kind,
			},
			Self::Arithmetic {
				left,
				operation,
				right,
			} => Self::Arithmetic {
				left: Box::new(left.rewrite_subtrees(mapper)),
				operation: *operation,
				right: Box::new(right.rewrite_subtrees(mapper)),
			},
			Self::Case {
				condition,
				condition_error,
				result,
				otherwise,
			} => Self::Case {
				condition: Box::new(condition.rewrite_subtrees(mapper)),
				condition_error: condition_error.clone(),
				result: Box::new(result.rewrite_subtrees(mapper)),
				otherwise: otherwise
					.as_deref()
					.map(|node| Box::new(node.rewrite_subtrees(mapper))),
			},
			Self::Coalesce { left, right } => Self::Coalesce {
				left: Box::new(left.rewrite_subtrees(mapper)),
				right: Box::new(right.rewrite_subtrees(mapper)),
			},
			Self::Comparison {
				left,
				operator,
				right,
			} => Self::Comparison {
				left: Box::new(left.rewrite_subtrees(mapper)),
				operator: *operator,
				right: Box::new(right.rewrite_subtrees(mapper)),
			},
			Self::IsNull(inner) => Self::IsNull(Box::new(inner.rewrite_subtrees(mapper))),
			Self::IsNotNull(inner) => Self::IsNotNull(Box::new(inner.rewrite_subtrees(mapper))),
			Self::In {
				expr,
				values,
				negated,
			} => Self::In {
				expr: Box::new(expr.rewrite_subtrees(mapper)),
				values: values.clone(),
				negated: *negated,
			},
			Self::Between { expr, lower, upper } => Self::Between {
				expr: Box::new(expr.rewrite_subtrees(mapper)),
				lower: Box::new(lower.rewrite_subtrees(mapper)),
				upper: Box::new(upper.rewrite_subtrees(mapper)),
			},
			Self::Like {
				expr,
				pattern,
				case_insensitive,
			} => Self::Like {
				expr: Box::new(expr.rewrite_subtrees(mapper)),
				pattern: pattern.clone(),
				case_insensitive: *case_insensitive,
			},
			Self::Regex {
				expr,
				pattern,
				case_insensitive,
			} => Self::Regex {
				expr: Box::new(expr.rewrite_subtrees(mapper)),
				pattern: pattern.clone(),
				case_insensitive: *case_insensitive,
			},
			Self::JsonExtract {
				target,
				path,
				read_as,
			} => Self::JsonExtract {
				target: Box::new(target.rewrite_subtrees(mapper)),
				path: path.clone(),
				read_as: *read_as,
			},
			Self::JsonExists { target, path } => Self::JsonExists {
				target: Box::new(target.rewrite_subtrees(mapper)),
				path: path.clone(),
			},
			Self::JsonIsNull { target, path } => Self::JsonIsNull {
				target: Box::new(target.rewrite_subtrees(mapper)),
				path: path.clone(),
			},
			Self::JsonContains { target, entries } => Self::JsonContains {
				target: Box::new(target.rewrite_subtrees(mapper)),
				entries: entries.clone(),
			},
		}
	}
}

fn scalar_storage_kind(node: &ExpressionNode) -> Option<DatabaseStorageKind> {
	match node {
		ExpressionNode::RootColumn(column) => Some(column.storage_kind),
		ExpressionNode::RelatedColumn(column) => Some(column.storage_kind),
		ExpressionNode::JsonExtract { read_as, .. } => Some(match read_as {
			JsonReadType::Text => DatabaseStorageKind::String,
			JsonReadType::Float64 => DatabaseStorageKind::F64,
			JsonReadType::Int64 => DatabaseStorageKind::I64,
			JsonReadType::Bool => DatabaseStorageKind::Bool,
			JsonReadType::Timestamp => DatabaseStorageKind::DateTime,
		}),
		ExpressionNode::JsonExists { .. }
		| ExpressionNode::JsonIsNull { .. }
		| ExpressionNode::JsonContains { .. }
		| ExpressionNode::IsNull(_)
		| ExpressionNode::IsNotNull(_)
		| ExpressionNode::In { .. }
		| ExpressionNode::Between { .. }
		| ExpressionNode::Like { .. }
		| ExpressionNode::Regex { .. } => Some(DatabaseStorageKind::Bool),
		ExpressionNode::Aggregate { operand, .. } => scalar_storage_kind(operand),
		ExpressionNode::Arithmetic { left, right, .. }
		| ExpressionNode::Coalesce { left, right }
		| ExpressionNode::Comparison { left, right, .. } => {
			scalar_storage_kind(left).or_else(|| scalar_storage_kind(right))
		}
		ExpressionNode::Case {
			result, otherwise, ..
		} => scalar_storage_kind(result)
			.or_else(|| otherwise.as_deref().and_then(scalar_storage_kind)),
		ExpressionNode::CountAll
		| ExpressionNode::Literal(_)
		| ExpressionNode::ExistingSimpleExpr(_)
		| ExpressionNode::Invalid(_) => None,
	}
}

/// Aggregate operation metadata retained by stored expressions.
///
/// This is intentionally private to the expression planner. Public callers
/// construct aggregates through [`crate::orm::func`] instead of naming a
/// function or supplying a field string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TypedAggregateFn {
	/// COUNT.
	Count,
	/// SUM.
	Sum,
	/// AVG.
	Avg,
	/// MIN.
	Min,
	/// MAX.
	Max,
}
