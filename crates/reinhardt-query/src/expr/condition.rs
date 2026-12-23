//! Condition system for WHERE and HAVING clauses.
//!
//! This module provides [`Condition`] and [`Cond`] for building complex
//! filter conditions.

use super::simple_expr::SimpleExpr;
use crate::types::LogicalChainOper;

/// Type of condition combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConditionType {
	/// All conditions must be true (AND)
	#[default]
	All,
	/// Any condition must be true (OR)
	Any,
}

impl ConditionType {
	/// The truth value that leaves a chain of this type unchanged: true for
	/// AND, false for OR.
	const fn identity(self) -> bool {
		matches!(self, Self::All)
	}
}

/// A single condition expression in a condition chain.
#[derive(Debug, Clone)]
pub enum ConditionExpression {
	/// A simple expression
	SimpleExpr(SimpleExpr),
	/// A nested condition
	Condition(Condition),
}

/// A condition tree resolved in a single pass with identity sub-chains removed.
pub(crate) enum ResolvedCondition<'a> {
	/// A chain with no effective sub-conditions, carrying its constant truth value.
	Constant(bool),
	/// A chain with at least one effective sub-condition.
	Chain {
		condition_type: ConditionType,
		negate: bool,
		conditions: Vec<ResolvedConditionExpr<'a>>,
	},
}

/// A single effective term inside a [`ResolvedCondition`] or resolved clause.
pub(crate) enum ResolvedConditionExpr<'a> {
	/// A simple expression.
	SimpleExpr(&'a SimpleExpr),
	/// A resolved nested condition.
	Condition(ResolvedCondition<'a>),
}

/// A condition chain for WHERE, HAVING, or JOIN ON clauses.
///
/// # Empty chains
///
/// A chain with no sub-conditions stands for the identity of its operator,
/// wherever it appears: an empty [`all`](Self::all) chain is true and an empty
/// [`any`](Self::any) chain is false. [`not`](Self::not) flips the value.
///
/// An empty chain that is the identity of the chain or clause containing it is
/// left out of the SQL, and a WHERE or HAVING clause with nothing left is
/// omitted. Where a predicate is still required, such as `JOIN ... ON` or a
/// lone empty any-chain, the chain renders as `TRUE` or `FALSE` on PostgreSQL
/// and MySQL, and as `1` or `0` on SQLite so columns named `true` or `false`
/// cannot shadow the constant predicate.
///
/// ```rust
/// use reinhardt_query::{
///     Condition, Expr, ExprTrait, PostgresQueryBuilder, Query, QueryStatementBuilder,
/// };
///
/// let unchanged = Query::select()
///     .column("id")
///     .from("users")
///     .and_where(Expr::col("active").eq(true))
///     .cond_where(Condition::all())
///     .to_string(PostgresQueryBuilder);
/// assert_eq!(unchanged, r#"SELECT "id" FROM "users" WHERE "active" = TRUE"#);
///
/// let nothing = Query::select()
///     .column("id")
///     .from("users")
///     .cond_where(Condition::any())
///     .to_string(PostgresQueryBuilder);
/// assert_eq!(nothing, r#"SELECT "id" FROM "users" WHERE FALSE"#);
/// ```
///
/// An UPDATE or DELETE whose only filter is an empty all-chain therefore
/// affects every row, like a statement without a WHERE clause.
///
/// # Example
///
/// ```rust,ignore
/// use reinhardt_query::{Cond, Expr};
///
/// // All conditions (AND)
/// let cond = Cond::all()
///     .add(Expr::col("active").eq(true))
///     .add(Expr::col("age").gte(18));
///
/// // Any condition (OR)
/// let cond = Cond::any()
///     .add(Expr::col("role").eq("admin"))
///     .add(Expr::col("role").eq("moderator"));
///
/// // Nested conditions
/// let cond = Cond::all()
///     .add(Expr::col("verified").eq(true))
///     .add(Cond::any()
///         .add(Expr::col("role").eq("admin"))
///         .add(Expr::col("role").eq("moderator")));
/// ```
#[derive(Debug, Clone, Default)]
pub struct Condition {
	/// Type of condition chain (AND or OR)
	pub condition_type: ConditionType,
	/// Whether to negate the entire condition
	pub negate: bool,
	/// The conditions in this chain
	pub conditions: Vec<ConditionExpression>,
}

impl Condition {
	/// Create a new empty condition with the specified type.
	pub fn new(condition_type: ConditionType) -> Self {
		Self {
			condition_type,
			negate: false,
			conditions: Vec::new(),
		}
	}

	/// Create a new condition that requires all sub-conditions (AND).
	///
	/// Without sub-conditions it is always true. See
	/// [Empty chains](Self#empty-chains).
	pub fn all() -> Self {
		Self::new(ConditionType::All)
	}

	/// Create a new condition that requires any sub-condition (OR).
	///
	/// Without sub-conditions it is always false. See
	/// [Empty chains](Self#empty-chains).
	pub fn any() -> Self {
		Self::new(ConditionType::Any)
	}

	/// Add a condition expression.
	#[must_use]
	// Intentional builder-pattern method, not std::ops::Add
	#[allow(clippy::should_implement_trait)]
	pub fn add<C>(mut self, condition: C) -> Self
	where
		C: IntoCondition,
	{
		self.conditions.push(condition.into_condition_expression());
		self
	}

	/// Add a condition only if the option is Some.
	#[must_use]
	pub fn add_option<C>(self, condition: Option<C>) -> Self
	where
		C: IntoCondition,
	{
		if let Some(c) = condition {
			self.add(c)
		} else {
			self
		}
	}

	/// Negate the entire condition.
	#[must_use]
	// Intentional builder-pattern method, not std::ops::Not
	#[allow(clippy::should_implement_trait)]
	pub fn not(mut self) -> Self {
		self.negate = !self.negate;
		self
	}

	/// Returns true if this condition has no sub-conditions.
	pub fn is_empty(&self) -> bool {
		self.conditions.is_empty()
	}

	/// Returns the number of sub-conditions.
	pub fn len(&self) -> usize {
		self.conditions.len()
	}

	/// Returns the logical operator for this condition type.
	pub fn logical_oper(&self) -> LogicalChainOper {
		match self.condition_type {
			ConditionType::All => LogicalChainOper::And,
			ConditionType::Any => LogicalChainOper::Or,
		}
	}

	/// Resolves this condition tree in a single bottom-up pass, dropping empty
	/// sub-chains that equal this chain's operator identity.
	pub(crate) fn resolve(&self) -> ResolvedCondition<'_> {
		let identity = self.condition_type.identity();
		let mut effective = Vec::with_capacity(self.conditions.len());
		for expr in &self.conditions {
			match expr {
				ConditionExpression::SimpleExpr(simple) => {
					effective.push(ResolvedConditionExpr::SimpleExpr(simple));
				}
				ConditionExpression::Condition(child) => match child.resolve() {
					ResolvedCondition::Constant(value) if value == identity => {}
					resolved => effective.push(ResolvedConditionExpr::Condition(resolved)),
				},
			}
		}
		if effective.is_empty() {
			ResolvedCondition::Constant(identity != self.negate)
		} else {
			ResolvedCondition::Chain {
				condition_type: self.condition_type,
				negate: self.negate,
				conditions: effective,
			}
		}
	}
}

/// Helper for creating conditions.
///
/// This is a convenience wrapper around [`Condition`].
pub struct Cond;

impl Cond {
	/// Create a condition that requires all sub-conditions (AND).
	///
	/// # Example
	///
	/// ```rust,ignore
	/// use reinhardt_query::{Cond, Expr};
	///
	/// let cond = Cond::all()
	///     .add(Expr::col("active").eq(true))
	///     .add(Expr::col("verified").eq(true));
	/// ```
	pub fn all() -> Condition {
		Condition::all()
	}

	/// Create a condition that requires any sub-condition (OR).
	///
	/// # Example
	///
	/// ```rust,ignore
	/// use reinhardt_query::{Cond, Expr};
	///
	/// let cond = Cond::any()
	///     .add(Expr::col("role").eq("admin"))
	///     .add(Expr::col("role").eq("moderator"));
	/// ```
	pub fn any() -> Condition {
		Condition::any()
	}
}

/// Trait for types that can be converted into a condition expression.
pub trait IntoCondition {
	/// Convert into a ConditionExpression.
	fn into_condition_expression(self) -> ConditionExpression;

	/// Convert into a Condition (wrapping if necessary).
	fn into_condition(self) -> Condition
	where
		Self: Sized,
	{
		let expr = self.into_condition_expression();
		match expr {
			ConditionExpression::Condition(c) => c,
			ConditionExpression::SimpleExpr(e) => Condition::all().add(e),
		}
	}
}

impl IntoCondition for Condition {
	fn into_condition_expression(self) -> ConditionExpression {
		ConditionExpression::Condition(self)
	}

	fn into_condition(self) -> Condition {
		self
	}
}

impl IntoCondition for SimpleExpr {
	fn into_condition_expression(self) -> ConditionExpression {
		ConditionExpression::SimpleExpr(self)
	}
}

impl IntoCondition for super::expr::Expr {
	fn into_condition_expression(self) -> ConditionExpression {
		ConditionExpression::SimpleExpr(self.into_simple_expr())
	}
}

/// Holder for conditions in query builders.
///
/// This is used internally by query builders to hold WHERE and HAVING clauses.
#[derive(Debug, Clone, Default)]
pub struct ConditionHolder {
	/// The conditions
	pub conditions: Vec<ConditionExpression>,
}

impl ConditionHolder {
	/// Create a new empty condition holder.
	pub fn new() -> Self {
		Self::default()
	}

	/// Add a condition with AND.
	pub fn add_and<C>(&mut self, condition: C)
	where
		C: IntoCondition,
	{
		self.conditions.push(condition.into_condition_expression());
	}

	/// Add a condition with OR (wraps existing conditions).
	pub fn add_or<C>(&mut self, condition: C)
	where
		C: IntoCondition,
	{
		// If we have existing conditions, wrap them in an OR
		if !self.conditions.is_empty() {
			let existing = std::mem::take(&mut self.conditions);
			let mut or_cond = Condition::any();
			for c in existing {
				or_cond.conditions.push(c);
			}
			or_cond
				.conditions
				.push(condition.into_condition_expression());
			self.conditions
				.push(ConditionExpression::Condition(or_cond));
		} else {
			self.conditions.push(condition.into_condition_expression());
		}
	}

	/// Set all conditions from a Condition.
	pub fn set_condition(&mut self, condition: Condition) {
		self.conditions = vec![ConditionExpression::Condition(condition)];
	}

	/// Returns true if there are no conditions.
	pub fn is_empty(&self) -> bool {
		self.conditions.is_empty()
	}

	/// Returns the number of conditions.
	pub fn len(&self) -> usize {
		self.conditions.len()
	}

	/// Resolves the conditions that affect this clause in a single pass. The
	/// clause joins its conditions with AND, so empty all-chains are left out.
	pub(crate) fn resolve(&self) -> Vec<ResolvedConditionExpr<'_>> {
		let mut effective = Vec::with_capacity(self.conditions.len());
		for expr in &self.conditions {
			match expr {
				ConditionExpression::SimpleExpr(simple) => {
					effective.push(ResolvedConditionExpr::SimpleExpr(simple));
				}
				ConditionExpression::Condition(child) => match child.resolve() {
					ResolvedCondition::Constant(true) => {}
					resolved => effective.push(ResolvedConditionExpr::Condition(resolved)),
				},
			}
		}
		effective
	}

	/// Build into a single Condition.
	pub fn into_condition(mut self) -> Option<Condition> {
		if self.conditions.is_empty() {
			return None;
		}

		if self.conditions.len() == 1 {
			// Take the single condition out
			match self.conditions.pop() {
				Some(ConditionExpression::Condition(c)) => return Some(c),
				Some(ConditionExpression::SimpleExpr(e)) => {
					return Some(Condition::all().add(e));
				}
				None => return None,
			}
		}

		let mut cond = Condition::all();
		cond.conditions = self.conditions;
		Some(cond)
	}
}

/// Create an ALL (AND) condition from multiple expressions.
///
/// # Example
///
/// ```rust,ignore
/// use reinhardt_query::{all, Expr};
///
/// let cond = all![
///     Expr::col("active").eq(true),
///     Expr::col("verified").eq(true),
/// ];
/// ```
#[macro_export]
macro_rules! all {
    ($($expr:expr),* $(,)?) => {
        {
            let mut cond = $crate::expr::Cond::all();
            $(
                cond = cond.add($expr);
            )*
            cond
        }
    };
}

/// Create an ANY (OR) condition from multiple expressions.
///
/// # Example
///
/// ```rust,ignore
/// use reinhardt_query::{any, Expr};
///
/// let cond = any![
///     Expr::col("role").eq("admin"),
///     Expr::col("role").eq("moderator"),
/// ];
/// ```
#[macro_export]
macro_rules! any {
    ($($expr:expr),* $(,)?) => {
        {
            let mut cond = $crate::expr::Cond::any();
            $(
                cond = cond.add($expr);
            )*
            cond
        }
    };
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::expr::{Expr, ExprTrait};
	use rstest::rstest;

	#[rstest]
	fn test_condition_all() {
		let cond = Cond::all()
			.add(Expr::col("active").eq(true))
			.add(Expr::col("verified").eq(true));

		assert_eq!(cond.condition_type, ConditionType::All);
		assert_eq!(cond.len(), 2);
		assert!(!cond.is_empty());
	}

	#[rstest]
	fn test_condition_any() {
		let cond = Cond::any()
			.add(Expr::col("role").eq("admin"))
			.add(Expr::col("role").eq("moderator"));

		assert_eq!(cond.condition_type, ConditionType::Any);
		assert_eq!(cond.len(), 2);
	}

	#[rstest]
	fn test_condition_nested() {
		let cond = Cond::all().add(Expr::col("verified").eq(true)).add(
			Cond::any()
				.add(Expr::col("role").eq("admin"))
				.add(Expr::col("role").eq("moderator")),
		);

		assert_eq!(cond.len(), 2);
	}

	#[rstest]
	fn test_condition_not() {
		let cond = Cond::all().add(Expr::col("deleted").eq(true)).not();

		assert!(cond.negate);
	}

	#[rstest]
	fn test_condition_add_option() {
		let filter_active: Option<bool> = Some(true);
		let filter_role: Option<&str> = None;

		let cond = Cond::all()
			.add_option(filter_active.map(|v| Expr::col("active").eq(v)))
			.add_option(filter_role.map(|v| Expr::col("role").eq(v)));

		assert_eq!(cond.len(), 1); // Only active filter added
	}

	#[rstest]
	fn test_condition_empty() {
		let cond = Cond::all();
		assert!(cond.is_empty());
		assert_eq!(cond.len(), 0);
	}

	#[rstest]
	fn test_condition_holder() {
		let mut holder = ConditionHolder::new();
		assert!(holder.is_empty());

		holder.add_and(Expr::col("active").eq(true));
		holder.add_and(Expr::col("verified").eq(true));

		assert!(!holder.is_empty());
		assert_eq!(holder.len(), 2);
	}

	#[rstest]
	fn test_condition_holder_into_condition() {
		let mut holder = ConditionHolder::new();
		holder.add_and(Expr::col("active").eq(true));
		holder.add_and(Expr::col("verified").eq(true));

		let cond = holder.into_condition();
		assert!(cond.is_some());
	}

	#[rstest]
	fn test_all_macro() {
		let cond = all![Expr::col("a").eq(1), Expr::col("b").eq(2),];

		assert_eq!(cond.condition_type, ConditionType::All);
		assert_eq!(cond.len(), 2);
	}

	#[rstest]
	fn test_any_macro() {
		let cond = any![Expr::col("a").eq(1), Expr::col("b").eq(2),];

		assert_eq!(cond.condition_type, ConditionType::Any);
		assert_eq!(cond.len(), 2);
	}

	#[rstest]
	fn test_logical_oper() {
		assert_eq!(Cond::all().logical_oper(), LogicalChainOper::And);
		assert_eq!(Cond::any().logical_oper(), LogicalChainOper::Or);
	}
}
