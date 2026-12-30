//! Expression system for SQL queries.
//!
//! This module provides types and traits for building SQL expressions:
//!
//! - [`SimpleExpr`]: The core expression AST
//! - [`Expr`]: Builder for creating expressions
//! - [`ExprTrait`]: Trait providing expression operations
//! - [`Condition`] and [`Cond`]: Condition building for WHERE/HAVING clauses
//! - [`CaseStatement`]: CASE WHEN expressions
//! - [`AdvisoryKey`] and [`AdvisoryNamespace`]: PostgreSQL advisory lock keys

mod advisory_lock;
mod condition;
// Module named `expr` inside the `expr` parent module follows reinhardt-query convention
#[allow(clippy::module_inception)]
mod expr;
mod expr_trait;
mod func;
mod simple_expr;

pub use advisory_lock::{AdvisoryKey, AdvisoryNamespace, PgAdvisoryXactLock};
pub use condition::{
	Cond, Condition, ConditionExpression, ConditionHolder, ConditionType, IntoCondition,
};
pub(crate) use condition::{ResolvedCondition, ResolvedConditionExpr};
pub use expr::{CaseExprBuilder, Expr};
pub use expr_trait::ExprTrait;
pub use func::Func;
pub use simple_expr::{
	CaseStatement, JsonContainsValue, JsonPathSegment, JsonReadType, Keyword, SimpleExpr,
	SubQueryOper, TemporalTimeZone, TemporalTruncKind, TemporalTruncOutput, format_json_path,
};
pub(crate) use simple_expr::{has_unsupported_sqlite_json_path, is_unsupported_sqlite_json_key};

#[cfg(test)]
mod tests;
