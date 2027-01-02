//! SQL Backend implementations
//!
//! This module provides database-specific SQL generation backends for PostgreSQL,
//! MySQL, SQLite, and CockroachDB.

use crate::{
	dcl::{
		AlterDefaultPrivilegesStatement, AlterRoleStatement, AlterUserStatement,
		CreateRoleStatement, CreateUserStatement, DropRoleStatement, DropUserStatement,
		GrantRoleStatement, GrantStatement, RenameUserStatement, ResetRoleStatement,
		RevokeRoleStatement, RevokeStatement, SetDefaultRoleStatement, SetRoleStatement,
	},
	expr::{JsonContainsValue, JsonPathSegment, SimpleExpr},
	query::{
		AlterDatabaseStatement, AlterFunctionStatement, AlterIndexStatement,
		AlterMaterializedViewStatement, AlterProcedureStatement, AlterSchemaStatement,
		AlterSequenceStatement, AlterTableStatement, AlterTypeStatement, AnalyzeStatement,
		CheckTableStatement, CommentStatement, CreateDatabaseStatement, CreateFunctionStatement,
		CreateIndexStatement, CreateMaterializedViewStatement, CreateProcedureStatement,
		CreateSchemaStatement, CreateSequenceStatement, CreateTableStatement,
		CreateTriggerStatement, CreateTypeStatement, CreateViewStatement, DeleteStatement,
		DropDatabaseStatement, DropFunctionStatement, DropIndexStatement,
		DropMaterializedViewStatement, DropProcedureStatement, DropSchemaStatement,
		DropSequenceStatement, DropTableStatement, DropTriggerStatement, DropTypeStatement,
		DropViewStatement, InsertStatement, OptimizeTableStatement,
		RefreshMaterializedViewStatement, ReindexStatement, RepairTableStatement, SelectStatement,
		TruncateTableStatement, UpdateStatement, VacuumStatement,
	},
	types::{BinOper, DynIden},
	value::Values,
};

mod cockroachdb;
mod mysql;
mod postgres;
mod sql_writer;
mod sqlite;

pub use cockroachdb::CockroachDBQueryBuilder;
pub use mysql::{ConfiguredMySqlQueryBuilder, MySqlQueryBuilder};
pub use postgres::PostgresQueryBuilder;
pub use sql_writer::SqlWriter;
pub use sqlite::SqliteQueryBuilder;

/// Render a function name as identifiers, never as executable SQL syntax.
fn safe_function_name(name: &DynIden, quote: char) -> String {
	name.to_string()
		.split('.')
		.map(|segment| {
			let mut chars = segment.chars();
			if chars
				.next()
				.is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
				&& chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
			{
				segment.to_owned()
			} else {
				format!(
					"{quote}{}{quote}",
					segment.replace(quote, &format!("{quote}{quote}"))
				)
			}
		})
		.collect::<Vec<_>>()
		.join(".")
}

#[cfg(test)]
mod security_tests {
	use super::safe_function_name;
	use crate::types::IntoIden;

	#[rstest::rstest]
	fn function_name_cannot_escape_identifier() {
		let name = "count); DROP TABLE users; --".into_iden();
		assert_eq!(
			safe_function_name(&name, '"'),
			"\"count); DROP TABLE users; --\""
		);
		assert_eq!(safe_function_name(&"COUNT".into_iden(), '"'), "COUNT");
	}
}

// Precedence levels shared by the MySQL and SQLite writers.
const PORTABLE_NOT_PRECEDENCE: u8 = 3;
const PORTABLE_PREDICATE_PRECEDENCE: u8 = 4;
const PORTABLE_BITWISE_PRECEDENCE: u8 = 5;

// MySQL and SQLite agree on the relative order of OR, AND, NOT, predicates,
// bitwise operators, and arithmetic, but not within the predicate and bitwise
// levels (SQLite binds `<` tighter than `=`; MySQL orders `|`, `&`, and
// shifts). Those levels are non-associative here, so nested operands within
// them are always grouped. Parentheses are omitted only where both dialects
// parse the rendered text as the expression tree. Operators without a portable
// precedence return `None` and always group their compound operands.
fn portable_precedence(op: BinOper) -> Option<u8> {
	match op {
		BinOper::Or => Some(1),
		BinOper::And => Some(2),
		// Logical NOT has precedence 3.
		BinOper::Equal
		| BinOper::NotEqual
		| BinOper::SmallerThan
		| BinOper::SmallerThanOrEqual
		| BinOper::GreaterThan
		| BinOper::GreaterThanOrEqual
		| BinOper::Is
		| BinOper::IsNot
		| BinOper::Like
		| BinOper::NotLike
		| BinOper::ILike
		| BinOper::NotILike
		| BinOper::SimilarTo
		| BinOper::NotSimilarTo
		| BinOper::Matches
		| BinOper::NotMatches
		| BinOper::Between
		| BinOper::NotBetween
		| BinOper::In
		| BinOper::NotIn => Some(PORTABLE_PREDICATE_PRECEDENCE),
		BinOper::BitAnd | BinOper::BitOr | BinOper::LShift | BinOper::RShift => {
			Some(PORTABLE_BITWISE_PRECEDENCE)
		}
		BinOper::Add | BinOper::Sub => Some(6),
		BinOper::Mul | BinOper::Div | BinOper::Mod => Some(7),
		BinOper::PgOperator(_) => None,
	}
}

// Whether an operand renders as an unparenthesized operator expression.
fn is_compound_operand(expr: &SimpleExpr) -> bool {
	match expr {
		SimpleExpr::Binary(..)
		| SimpleExpr::Unary(..)
		| SimpleExpr::LikeWithEscape(..)
		| SimpleExpr::JsonExists { .. }
		| SimpleExpr::JsonIsNull { .. }
		| SimpleExpr::Regex { .. }
		| SimpleExpr::Custom(_)
		| SimpleExpr::CustomWithExpr(..) => true,
		// MySQL and SQLite render enum casts as their inner expression.
		SimpleExpr::AsEnum(_, inner) => is_compound_operand(inner),
		_ => false,
	}
}

// Whether MySQL or SQLite could bind `expr` differently from the expression
// tree when it is rendered as an operand of `parent`.
fn binary_operand_needs_grouping(expr: &SimpleExpr, parent: BinOper, right_operand: bool) -> bool {
	let Some(parent_precedence) = portable_precedence(parent) else {
		return is_compound_operand(expr);
	};
	match expr {
		SimpleExpr::Binary(_, child, _) => {
			let Some(child_precedence) = portable_precedence(*child) else {
				return true;
			};
			let associative_logical = matches!(
				(parent, child),
				(BinOper::And, BinOper::And) | (BinOper::Or, BinOper::Or)
			);
			let non_associative = matches!(
				parent_precedence,
				PORTABLE_PREDICATE_PRECEDENCE | PORTABLE_BITWISE_PRECEDENCE
			);
			child_precedence < parent_precedence
				|| (child_precedence == parent_precedence
					// Equal-precedence right operands retain their grouping
					// even for addition and multiplication: reassociation can
					// change rounding.
					&& (non_associative || (right_operand && !associative_logical)))
		}
		SimpleExpr::LikeWithEscape(..)
		| SimpleExpr::JsonExists { .. }
		| SimpleExpr::JsonIsNull { .. } => parent_precedence >= PORTABLE_PREDICATE_PRECEDENCE,
		SimpleExpr::Unary(..) => parent_precedence > PORTABLE_NOT_PRECEDENCE,
		// Opaque predicates have unknown precedence. Group them at boolean
		// composition boundaries without interpreting their SQL text.
		SimpleExpr::Custom(_) | SimpleExpr::CustomWithExpr(..) => {
			matches!(parent, BinOper::And | BinOper::Or)
		}
		SimpleExpr::AsEnum(_, inner) => binary_operand_needs_grouping(inner, parent, right_operand),
		_ => false,
	}
}

// Write an operand of a MySQL or SQLite binary operator, preserving the
// expression tree's grouping.
fn write_binary_operand(
	writer: &mut SqlWriter,
	expr: &SimpleExpr,
	parent: BinOper,
	right_operand: bool,
	line_comment_markers: &[&str],
	write_expr: impl FnOnce(&mut SqlWriter, &SimpleExpr),
) {
	let parenthesized = binary_operand_needs_grouping(expr, parent, right_operand);
	write_grouped_operand(
		writer,
		expr,
		parenthesized,
		line_comment_markers,
		write_expr,
	);
}

// Write the operand of a MySQL or SQLite `NOT`. Compound operands are always
// grouped: MySQL's HIGH_NOT_PRECEDENCE mode binds NOT tighter than comparisons.
fn write_not_operand(
	writer: &mut SqlWriter,
	expr: &SimpleExpr,
	line_comment_markers: &[&str],
	write_expr: impl FnOnce(&mut SqlWriter, &SimpleExpr),
) {
	let parenthesized = is_compound_operand(expr) && !matches!(expr, SimpleExpr::Unary(..));
	write_grouped_operand(
		writer,
		expr,
		parenthesized,
		line_comment_markers,
		write_expr,
	);
}

fn write_grouped_operand(
	writer: &mut SqlWriter,
	expr: &SimpleExpr,
	parenthesized: bool,
	line_comment_markers: &[&str],
	write_expr: impl FnOnce(&mut SqlWriter, &SimpleExpr),
) {
	let inherited_comment_epoch = if parenthesized && writer.has_active_custom_scan() {
		writer.advance_custom(false)
	} else {
		None
	};
	if parenthesized {
		writer.push("(");
	}
	let expression_start = writer.len();
	write_expr(writer, expr);
	if parenthesized {
		if writer.has_active_custom_scan() {
			writer.advance_and_fence_custom(true, inherited_comment_epoch);
		} else {
			// Inspect the whole operand to include nested custom expressions, and
			// conservatively terminate possible line comments without parsing SQL.
			let operand_sql = &writer.sql()[expression_start..];
			if !operand_sql.ends_with('\n')
				&& line_comment_markers
					.iter()
					.any(|marker| operand_sql.contains(*marker))
			{
				writer.push("\n");
			}
		}
		writer.push(")");
	}
}

/// Dialect lexical profile used when scanning custom SQL fragments for
/// trailing unterminated line comments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SqlCommentDialect {
	Postgres,
	MySql,
	Sqlite,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ScannerState {
	Normal { ident_len: usize },
	PgDollarTagCandidate { tag_buf: Vec<u8> },
	SingleQuote { backslash_escapes: bool },
	DoubleQuote { backslash_escapes: bool },
	BacktickQuote,
	BracketIdent,
	DollarQuote { tag: Box<[u8]>, matched: usize },
	BlockComment(usize),
	LineComment,
}

/// PostgreSQL §4.1.2.1 / §4.1.2.2 newline string-continuation state after
/// closing an `E'...'` escape string segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PgEscapeCont {
	None,
	AwaitNewline,
	Ready,
}

/// Incremental linear-time SQL lexical state machine for tracking quotes and
/// comments across custom SQL fragments and parameterized templates.
#[derive(Clone, Debug)]
pub(super) struct SqlCommentScanner {
	dialect: SqlCommentDialect,
	state: ScannerState,
	cursor: usize,
	line_comment_epoch: usize,
	pg_escape_cont: PgEscapeCont,
}

impl SqlCommentScanner {
	pub(super) fn new(dialect: SqlCommentDialect) -> Self {
		Self {
			dialect,
			state: ScannerState::Normal { ident_len: 0 },
			cursor: 0,
			line_comment_epoch: 0,
			pg_escape_cont: PgEscapeCont::None,
		}
	}

	pub(super) fn fork_for_subwriter(&self) -> Self {
		Self {
			dialect: self.dialect,
			state: self.state.clone(),
			cursor: 0,
			line_comment_epoch: self.line_comment_epoch,
			pg_escape_cont: self.pg_escape_cont,
		}
	}

	pub(super) fn in_line_comment(&self) -> bool {
		matches!(self.state, ScannerState::LineComment)
	}

	pub(super) fn active_line_comment_epoch(&self) -> Option<usize> {
		self.in_line_comment().then_some(self.line_comment_epoch)
	}

	fn enter_line_comment(&mut self) {
		self.line_comment_epoch += 1;
		self.state = ScannerState::LineComment;
	}

	pub(super) fn needs_fence_before_part(
		&self,
		bytes: &[u8],
		part: &str,
		inherited_comment_epoch: Option<usize>,
	) -> bool {
		let next_terminates_comment = part.starts_with('\n')
			|| (matches!(self.dialect, SqlCommentDialect::Postgres) && part.starts_with('\r'));
		if self.in_line_comment()
			&& self.active_line_comment_epoch() != inherited_comment_epoch
			&& !next_terminates_comment
		{
			return true;
		}
		matches!(self.dialect, SqlCommentDialect::MySql)
			&& matches!(self.state, ScannerState::Normal { .. })
			&& &bytes[self.cursor..] == b"--"
			&& !next_terminates_comment
			&& part
				.as_bytes()
				.first()
				.is_some_and(|b| b.is_ascii_whitespace() || b.is_ascii_control())
	}

	/// Advance the scanner over newly appended bytes in `bytes` (the contiguous
	/// custom-expression slice starting at `custom_start`).
	///
	/// When `at_expression_end` is `false`, multi-byte boundary prefixes at the
	/// end of `bytes` (such as trailing `-`, `/`, `*`, or backslash escapes) hold
	/// `self.cursor` at the prefix start until subsequent bytes arrive or final
	/// end-of-expression scanning runs.
	pub(super) fn advance(&mut self, bytes: &[u8], at_expression_end: bool) {
		while self.cursor < bytes.len() {
			if self.step(bytes, at_expression_end) {
				break;
			}
		}
	}

	fn step_complete_byte(&mut self, bytes: &[u8]) {
		let start = self.cursor;
		while self.cursor == start && self.cursor < bytes.len() {
			let _ = self.step(bytes, true);
		}
	}

	/// Renumber PostgreSQL `$1..=$num_params` positional placeholders by `+offset`
	/// while honoring the full PostgreSQL lexical state (`E'...'` backslash escapes,
	/// `'...'`, `"..."`, `$tag$...$tag$`, `--` line comments, nested `/* ... */`
	/// block comments, unquoted identifiers like `foo$1`, and any inherited outer
	/// custom-template quote/comment context).
	pub(super) fn rewrite_postgres_placeholders(
		&mut self,
		sql: &str,
		num_params: usize,
		offset: usize,
	) -> String {
		if offset == 0 || num_params == 0 {
			return sql.to_string();
		}
		let bytes = sql.as_bytes();
		let len = bytes.len();
		let mut out = Vec::with_capacity(len + num_params * 2);
		self.cursor = 0;

		while self.cursor < len {
			let i = self.cursor;
			if matches!(self.state, ScannerState::Normal { ident_len: 0 })
				&& bytes[i] == b'$'
				&& !(i > 0 && bytes[i - 1].is_ascii_digit())
			{
				let start = i + 1;
				let mut end = start;
				while end < len && bytes[end].is_ascii_digit() {
					end += 1;
				}
				let valid_param_boundary = end > start
					&& !bytes.get(end).is_some_and(|next| {
						next.is_ascii_alphabetic()
							|| *next == b'_' || *next == b'$'
							|| *next >= 0x80
					});
				if valid_param_boundary
					&& let Ok(n) = sql[start..end].parse::<usize>()
					&& n >= 1 && n <= num_params
				{
					use std::io::Write;
					let _ = write!(out, "${}", n + offset);
					self.pg_escape_cont = PgEscapeCont::None;
					self.cursor = end;
					continue;
				}
			}

			self.step_complete_byte(bytes);
			out.extend_from_slice(&bytes[i..self.cursor]);
		}

		String::from_utf8(out).expect("rewritten PostgreSQL SQL must remain valid UTF-8")
	}

	/// Execute one lexical transition at `self.cursor`. Returns `true` if scanning
	/// paused on an incomplete multi-byte prefix at the end of `bytes` when
	/// `!at_expression_end`.
	fn step(&mut self, bytes: &[u8], at_expression_end: bool) -> bool {
		let mut i = self.cursor;
		let b = bytes[i];
		match self.state {
			ScannerState::Normal { ident_len } => {
				if b == b'\'' {
					let is_pg_escape_str = matches!(self.dialect, SqlCommentDialect::Postgres)
						&& ((ident_len == 1 && matches!(bytes[i - 1], b'E' | b'e'))
							|| matches!(self.pg_escape_cont, PgEscapeCont::Ready));
					self.pg_escape_cont = PgEscapeCont::None;
					self.state = ScannerState::SingleQuote {
						backslash_escapes: matches!(self.dialect, SqlCommentDialect::MySql)
							|| is_pg_escape_str,
					};
					i += 1;
				} else if b == b'"' {
					self.pg_escape_cont = PgEscapeCont::None;
					self.state = ScannerState::DoubleQuote {
						backslash_escapes: matches!(self.dialect, SqlCommentDialect::MySql),
					};
					i += 1;
				} else if matches!(
					self.dialect,
					SqlCommentDialect::MySql | SqlCommentDialect::Sqlite
				) && b == b'`'
				{
					self.pg_escape_cont = PgEscapeCont::None;
					self.state = ScannerState::BacktickQuote;
					i += 1;
				} else if matches!(self.dialect, SqlCommentDialect::Sqlite) && b == b'[' {
					self.pg_escape_cont = PgEscapeCont::None;
					self.state = ScannerState::BracketIdent;
					i += 1;
				} else if matches!(self.dialect, SqlCommentDialect::Postgres)
					&& ident_len == 0
					&& !(i > 0 && bytes[i - 1].is_ascii_digit())
					&& b == b'$'
				{
					match bytes.get(i + 1) {
						None if !at_expression_end => return true,
						None => {
							self.pg_escape_cont = PgEscapeCont::None;
							self.state = ScannerState::Normal { ident_len: 0 };
							i += 1;
						}
						Some(&b'$') => {
							self.pg_escape_cont = PgEscapeCont::None;
							self.state = ScannerState::DollarQuote {
								tag: Box::from(*b"$$"),
								matched: 0,
							};
							i += 2;
						}
						Some(&first)
							if first.is_ascii_alphabetic() || first == b'_' || first >= 0x80 =>
						{
							self.pg_escape_cont = PgEscapeCont::None;
							self.state = ScannerState::PgDollarTagCandidate {
								tag_buf: vec![b'$', first],
							};
							i += 2;
						}
						Some(_) => {
							self.pg_escape_cont = PgEscapeCont::None;
							self.state = ScannerState::Normal { ident_len: 0 };
							i += 1;
						}
					}
				} else if b == b'/' {
					match bytes.get(i + 1) {
						None if !at_expression_end => return true,
						Some(&b'*') => {
							self.pg_escape_cont = PgEscapeCont::None;
							self.state = ScannerState::BlockComment(1);
							i += 2;
						}
						_ => {
							self.pg_escape_cont = PgEscapeCont::None;
							self.state = ScannerState::Normal { ident_len: 0 };
							i += 1;
						}
					}
				} else if b == b'-' {
					let Some(&next) = bytes.get(i + 1) else {
						if !at_expression_end {
							return true;
						}
						self.pg_escape_cont = PgEscapeCont::None;
						self.state = ScannerState::Normal { ident_len: 0 };
						i += 1;
						self.cursor = i;
						return false;
					};
					if next != b'-' {
						self.pg_escape_cont = PgEscapeCont::None;
						self.state = ScannerState::Normal { ident_len: 0 };
						i += 1;
						self.cursor = i;
						return false;
					}
					match self.dialect {
						SqlCommentDialect::Postgres => {
							self.enter_line_comment();
							i += 2;
						}
						SqlCommentDialect::Sqlite => {
							self.pg_escape_cont = PgEscapeCont::None;
							self.enter_line_comment();
							i += 2;
						}
						SqlCommentDialect::MySql => match bytes.get(i + 2) {
							Some(third)
								if third.is_ascii_whitespace() || third.is_ascii_control() =>
							{
								self.pg_escape_cont = PgEscapeCont::None;
								self.enter_line_comment();
								i += 2;
							}
							Some(_) => {
								self.pg_escape_cont = PgEscapeCont::None;
								self.state = ScannerState::Normal { ident_len: 0 };
								i += 1;
							}
							None if !at_expression_end => return true,
							None => {
								self.pg_escape_cont = PgEscapeCont::None;
								self.enter_line_comment();
								i += 2;
							}
						},
					}
				} else if matches!(self.dialect, SqlCommentDialect::MySql) && b == b'#' {
					self.pg_escape_cont = PgEscapeCont::None;
					self.enter_line_comment();
					i += 1;
				} else {
					if matches!(self.dialect, SqlCommentDialect::Postgres) {
						match b {
							b' ' | b'\t' | 0x0b | 0x0c => {}
							b'\n' | b'\r' => {
								if matches!(self.pg_escape_cont, PgEscapeCont::AwaitNewline) {
									self.pg_escape_cont = PgEscapeCont::Ready;
								}
							}
							_ => {
								self.pg_escape_cont = PgEscapeCont::None;
							}
						}
					}
					let next_ident_len = if ident_len == 0 {
						let is_start = b.is_ascii_alphabetic()
							|| b == b'_' || b >= 0x80
							|| (matches!(self.dialect, SqlCommentDialect::MySql) && b == b'$');
						usize::from(is_start)
					} else {
						let is_cont =
							b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || b >= 0x80;
						if is_cont { ident_len + 1 } else { 0 }
					};
					self.state = ScannerState::Normal {
						ident_len: next_ident_len,
					};
					i += 1;
				}
			}
			ScannerState::PgDollarTagCandidate { ref mut tag_buf } => {
				if b == b'$' {
					tag_buf.push(b'$');
					let tag = std::mem::take(tag_buf).into_boxed_slice();
					self.state = ScannerState::DollarQuote { tag, matched: 0 };
					i += 1;
				} else if b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80 {
					tag_buf.push(b);
					i += 1;
				} else {
					let ident_len = tag_buf.len() - 1;
					self.state = ScannerState::Normal { ident_len };
				}
			}
			ScannerState::SingleQuote { backslash_escapes } => {
				if backslash_escapes && b == b'\\' {
					if i + 1 == bytes.len() && !at_expression_end {
						return true;
					}
					i = (i + 2).min(bytes.len());
				} else if b == b'\'' {
					match bytes.get(i + 1) {
						None if !at_expression_end => return true,
						Some(&b'\'') => i += 2,
						_ => {
							self.state = ScannerState::Normal { ident_len: 0 };
							self.pg_escape_cont =
								if matches!(self.dialect, SqlCommentDialect::Postgres)
									&& backslash_escapes
								{
									PgEscapeCont::AwaitNewline
								} else {
									PgEscapeCont::None
								};
							i += 1;
						}
					}
				} else {
					i += 1;
				}
			}
			ScannerState::DoubleQuote { backslash_escapes } => {
				if backslash_escapes && b == b'\\' {
					if i + 1 == bytes.len() && !at_expression_end {
						return true;
					}
					i = (i + 2).min(bytes.len());
				} else if b == b'"' {
					match bytes.get(i + 1) {
						None if !at_expression_end => return true,
						Some(&b'"') => i += 2,
						_ => {
							self.state = ScannerState::Normal { ident_len: 0 };
							i += 1;
						}
					}
				} else {
					i += 1;
				}
			}
			ScannerState::BacktickQuote => {
				if b == b'`' {
					match bytes.get(i + 1) {
						None if !at_expression_end => return true,
						Some(&b'`') => i += 2,
						_ => {
							self.state = ScannerState::Normal { ident_len: 0 };
							i += 1;
						}
					}
				} else {
					i += 1;
				}
			}
			ScannerState::BracketIdent => {
				if b == b']' {
					self.state = ScannerState::Normal { ident_len: 0 };
				}
				i += 1;
			}
			ScannerState::DollarQuote {
				ref tag,
				ref mut matched,
			} => {
				if *matched == 0 {
					if b == b'$' {
						*matched = 1;
					}
					i += 1;
				} else if b == tag[*matched] {
					let next_matched = *matched + 1;
					if next_matched == tag.len() {
						self.state = ScannerState::Normal { ident_len: 0 };
					} else {
						*matched = next_matched;
					}
					i += 1;
				} else if b == b'$' {
					*matched = 1;
					i += 1;
				} else {
					*matched = 0;
					i += 1;
				}
			}
			ScannerState::BlockComment(depth) => {
				let nested = matches!(self.dialect, SqlCommentDialect::Postgres);
				if nested && b == b'/' {
					match bytes.get(i + 1) {
						None if !at_expression_end => return true,
						Some(&b'*') => {
							self.state = ScannerState::BlockComment(depth + 1);
							i += 2;
						}
						_ => i += 1,
					}
				} else if b == b'*' {
					match bytes.get(i + 1) {
						None if !at_expression_end => return true,
						Some(&b'/') => {
							self.state = if depth <= 1 {
								ScannerState::Normal { ident_len: 0 }
							} else {
								ScannerState::BlockComment(depth - 1)
							};
							i += 2;
						}
						_ => i += 1,
					}
				} else {
					i += 1;
				}
			}
			ScannerState::LineComment => {
				// PostgreSQL's lexer (`scan.l` `[^\n\r]*`) ends `--` comments on
				// either LF or CR, whereas SQLite (`tokenize.c`) and MySQL
				// (`sql_lex.cc`) terminate line comments only on LF (`\n`).
				let terminates = match self.dialect {
					SqlCommentDialect::Postgres => b == b'\n' || b == b'\r',
					SqlCommentDialect::MySql | SqlCommentDialect::Sqlite => b == b'\n',
				};
				if terminates {
					self.state = ScannerState::Normal { ident_len: 0 };
					if matches!(self.dialect, SqlCommentDialect::Postgres)
						&& matches!(self.pg_escape_cont, PgEscapeCont::AwaitNewline)
					{
						self.pg_escape_cont = PgEscapeCont::Ready;
					}
				}
				i += 1;
			}
		}

		self.cursor = i;
		false
	}
}

/// Return `true` when `fragment` ends inside an unterminated SQL line comment.
///
/// Honors dialect-specific quoting and comment syntax:
/// - **PostgreSQL**: `'...'` (with `E'...'` backslash escapes only at a standalone
///   `E`/`e` prefix), `"..."`, `$tag$...$tag$` (only outside unquoted identifiers
///   and integer prefixes so identifiers like `foo$tag$` do not start dollar
///   quotes), nested `/* ... */`, and `--`.
/// - **MySQL**: `'...'` and `"..."` (with default backslash escapes), `` `...` ``,
///   non-nested `/* ... */`, `#`, and `--` followed by whitespace/control (or
///   end-of-expression when `at_expression_end` is `true`, preserving internal
///   `1--?` double-minus template splits when `at_expression_end` is `false`).
/// - **SQLite**: `'...'`, `"..."`, `` `...` ``, `[...]` bracket-quoted identifiers
///   (so `[x'y] -- comment` does not enter a string literal on `'`), non-nested
///   `/* ... */`, and `--`.
#[cfg(test)]
fn ends_with_unterminated_sql_line_comment(
	fragment: &str,
	dialect: SqlCommentDialect,
	at_expression_end: bool,
) -> bool {
	let mut scanner = SqlCommentScanner::new(dialect);
	scanner.advance(fragment.as_bytes(), at_expression_end);
	scanner.in_line_comment()
}

/// Write a raw custom SQL fragment while sharing any active outer lexical scan
/// on `writer`, terminating trailing SQL line comments with `\n` only when the
/// accumulated expression is genuinely in an unterminated line comment.
pub(super) fn push_custom_sql_fragment(
	writer: &mut SqlWriter,
	fragment: &str,
	dialect: SqlCommentDialect,
) {
	let mut guard = writer.enter_custom_scan(dialect);
	let inherited_epoch = guard.advance_custom(false);
	guard.push(fragment);
	let at_end = guard.is_top_level_custom_scan();
	guard.advance_and_fence_custom(at_end, inherited_epoch);
}

/// Render a `?`-parameterized `SimpleExpr::CustomWithExpr` template in linear
/// time while sharing mutable quote and comment lexical state across arbitrary
/// template nesting, preserving internal operator/quote/comment splits (such as
/// MySQL `1--?`, PostgreSQL `E'a'?'` doubled quotes, and `1 -- ?\n + 2`
/// in-comment annotations) and fencing genuine unterminated line comments.
pub(super) fn write_custom_with_expr<E, F>(
	writer: &mut SqlWriter,
	template: &str,
	exprs: &[E],
	dialect: SqlCommentDialect,
	mut write_expr: F,
) where
	F: FnMut(&mut SqlWriter, &E),
{
	let mut guard = writer.enter_custom_scan(dialect);
	let outer_inherited_epoch = guard.advance_custom(false);
	let mut parts = template.split('?');
	if let Some(first) = parts.next() {
		guard.push(first);
	}
	let mut expr_iter = exprs.iter();
	for part in parts {
		if let Some(expr) = expr_iter.next() {
			let slot_comment_epoch = guard.advance_custom(false);
			write_expr(&mut guard, expr);
			guard.advance_and_fence_custom_before_part(part, slot_comment_epoch);
		}
		guard.push(part);
	}
	let at_end = guard.is_top_level_custom_scan();
	guard.advance_and_fence_custom(at_end, outer_inherited_epoch);
}

#[cfg(test)]
mod custom_sql_scanner_tests {
	use super::*;
	use crate::expr::{Expr, ExprTrait};
	use crate::query::Query;

	#[rstest::rstest]
	fn nested_custom_inside_quoted_or_block_comment_template_preserves_literal_across_dialects() {
		let quoted_expr = Expr::cust_with_values("'?'", [Expr::cust("a -- b")]);
		let nested_quoted_expr = Expr::cust_with_values(
			"'?'",
			[Expr::cust_with_values("? -- inner", [Expr::cust("a -- b")])],
		);
		let quote_crossing_nested_expr = Expr::cust_with_values(
			"'?'",
			[Expr::cust_with_values(
				"x' || ? || 'y",
				[Expr::cust("1 -- trailing")],
			)],
		);
		let quoted_with_trailing_comment =
			Expr::cust_with_values("'?' -- trailing", [Expr::cust("a -- b")]);
		let block_comment_expr = Expr::cust_with_values("/* ? */ 1", [Expr::cust("a -- b")]);

		let mut pg_select = Query::select();
		pg_select
			.expr(quoted_expr.clone())
			.expr(nested_quoted_expr.clone())
			.expr(quote_crossing_nested_expr.clone())
			.expr(quoted_with_trailing_comment.clone())
			.expr(block_comment_expr.clone())
			.expr(Expr::cust_with_values("$$?$$", [Expr::cust("a -- b")]))
			.expr(Expr::cust_with_values(
				"E'a'?' -- trailing",
				[Expr::cust("'b\\'x")],
			));
		let (pg_sql, pg_values) = PostgresQueryBuilder::new().build_select(&pg_select);
		assert_eq!(
			pg_sql,
			"SELECT 'a -- b', 'a -- b -- inner', 'x' || 1 -- trailing\n || 'y', 'a -- b' -- trailing\n, /* a -- b */ 1, $$a -- b$$, E'a''b\\'x' -- trailing\n"
		);
		assert!(pg_values.is_empty());

		let mut mysql_select = Query::select();
		mysql_select
			.expr(quoted_expr.clone())
			.expr(nested_quoted_expr.clone())
			.expr(quote_crossing_nested_expr.clone())
			.expr(quoted_with_trailing_comment.clone())
			.expr(block_comment_expr.clone());
		let (mysql_sql, mysql_values) = MySqlQueryBuilder::new().build_select(&mysql_select);
		assert_eq!(
			mysql_sql,
			"SELECT 'a -- b', 'a -- b -- inner', 'x' || 1 -- trailing\n || 'y', 'a -- b' -- trailing\n, /* a -- b */ 1"
		);
		assert!(mysql_values.is_empty());

		let mut sqlite_select = Query::select();
		sqlite_select
			.expr(quoted_expr)
			.expr(nested_quoted_expr)
			.expr(quote_crossing_nested_expr)
			.expr(quoted_with_trailing_comment)
			.expr(block_comment_expr);
		let (sqlite_sql, sqlite_values) = SqliteQueryBuilder::new().build_select(&sqlite_select);
		assert_eq!(
			sqlite_sql,
			"SELECT 'a -- b', 'a -- b -- inner', 'x' || 1 -- trailing\n || 'y', 'a -- b' -- trailing\n, /* a -- b */ 1"
		);
		assert!(sqlite_values.is_empty());

		// Subquery inside quoted template preserves literal `--` without injecting `\n`,
		// while a quote-crossing subquery fragment that enters code still fences `--`,
		// and an executable subquery in normal code preserves trailing-comment fencing and bind offsets.
		let quoted_subquery = Expr::cust_with_values(
			"'?'",
			[Expr::subquery(
				Query::select().expr(Expr::cust("a -- b")).to_owned(),
			)],
		);
		let quote_crossing_subquery = Expr::cust_with_values(
			"('? || 'y'",
			[Expr::subquery(
				Query::select()
					.expr(Expr::cust("x') || (SELECT 1 -- trailing"))
					.to_owned(),
			)],
		);
		let exec_subquery = Query::select()
			.expr(Expr::val(10_i32))
			.expr(Expr::subquery(
				Query::select()
					.expr(Expr::val(20_i32))
					.and_where(Expr::val(1_i32).eq(Expr::cust("1 -- sub trailing")))
					.to_owned(),
			))
			.to_owned();

		let (pg_sub_sql, pg_sub_vals) = PostgresQueryBuilder::new().build_select(
			&Query::select()
				.expr(quoted_subquery.clone())
				.expr(quote_crossing_subquery.clone())
				.to_owned(),
		);
		assert_eq!(
			pg_sub_sql,
			"SELECT '(SELECT a -- b)', ('(SELECT x') || (SELECT 1 -- trailing\n) || 'y'"
		);
		assert!(pg_sub_vals.is_empty());

		let (mysql_sub_sql, mysql_sub_vals) = MySqlQueryBuilder::new().build_select(
			&Query::select()
				.expr(quoted_subquery.clone())
				.expr(quote_crossing_subquery.clone())
				.to_owned(),
		);
		assert_eq!(
			mysql_sub_sql,
			"SELECT '(SELECT a -- b)', ('(SELECT x') || (SELECT 1 -- trailing\n) || 'y'"
		);
		assert!(mysql_sub_vals.is_empty());

		let (sqlite_sub_sql, sqlite_sub_vals) = SqliteQueryBuilder::new().build_select(
			&Query::select()
				.expr(quoted_subquery)
				.expr(quote_crossing_subquery)
				.to_owned(),
		);
		assert_eq!(
			sqlite_sub_sql,
			"SELECT '(SELECT a -- b)', ('(SELECT x') || (SELECT 1 -- trailing\n) || 'y'"
		);
		assert!(sqlite_sub_vals.is_empty());

		let (pg_exec_sql, pg_exec_vals) = PostgresQueryBuilder::new().build_select(&exec_subquery);
		assert_eq!(
			pg_exec_sql,
			"SELECT $1, (SELECT $2 WHERE $3 = 1 -- sub trailing\n)"
		);
		assert_eq!(
			pg_exec_vals.0,
			vec![
				crate::value::Value::Int(Some(10)),
				crate::value::Value::Int(Some(20)),
				crate::value::Value::Int(Some(1)),
			]
		);

		let (sqlite_exec_sql, sqlite_exec_vals) =
			SqliteQueryBuilder::new().build_select(&exec_subquery);
		assert_eq!(
			sqlite_exec_sql,
			"SELECT ?, (SELECT ? WHERE ? = 1 -- sub trailing\n)"
		);
		assert_eq!(
			sqlite_exec_vals.0,
			vec![
				crate::value::Value::Int(Some(10)),
				crate::value::Value::Int(Some(20)),
				crate::value::Value::Int(Some(1)),
			]
		);

		// Template in-comment placeholder (`1 -- ?\n + 2`) keeps substituted annotation
		// inside the comment, while MySQL grouped operands inside custom templates
		// (`Expr::cust_with_values("?", [Expr::cust("TRUE --").not()])`) terminate
		// pending trailing `--` before the closing parenthesis.
		let in_comment_annotation = Query::select()
			.expr(Expr::cust_with_values(
				"1 -- ?\n + 2",
				[Expr::cust("annotation")],
			))
			.to_owned();
		assert_eq!(
			PostgresQueryBuilder::new()
				.build_select(&in_comment_annotation)
				.0,
			"SELECT 1 -- annotation\n + 2"
		);
		assert_eq!(
			MySqlQueryBuilder::new()
				.build_select(&in_comment_annotation)
				.0,
			"SELECT 1 -- annotation\n + 2"
		);
		assert_eq!(
			SqliteQueryBuilder::new()
				.build_select(&in_comment_annotation)
				.0,
			"SELECT 1 -- annotation\n + 2"
		);

		let mysql_grouped_pending_comment = Query::select()
			.expr(Expr::cust_with_values("?", [Expr::cust("TRUE --").not()]))
			.to_owned();
		assert_eq!(
			PostgresQueryBuilder::new()
				.build_select(&mysql_grouped_pending_comment)
				.0,
			"SELECT NOT (TRUE --\n)"
		);
		assert_eq!(
			MySqlQueryBuilder::new()
				.build_select(&mysql_grouped_pending_comment)
				.0,
			"SELECT NOT (TRUE --\n)"
		);
		assert_eq!(
			SqliteQueryBuilder::new()
				.build_select(&mysql_grouped_pending_comment)
				.0,
			"SELECT NOT (TRUE --\n)"
		);

		let in_comment_grouped_not = Query::select()
			.expr(Expr::cust_with_values(
				"1 -- ?\n + 2",
				[Expr::cust("TRUE").not()],
			))
			.expr(Expr::cust_with_values(
				"1 -- ?\n + 2",
				[Expr::cust("annotation").not()],
			))
			.to_owned();
		assert_eq!(
			PostgresQueryBuilder::new()
				.build_select(&in_comment_grouped_not)
				.0,
			"SELECT 1 -- NOT (TRUE)\n + 2, 1 -- NOT (annotation)\n + 2"
		);
		assert_eq!(
			MySqlQueryBuilder::new()
				.build_select(&in_comment_grouped_not)
				.0,
			"SELECT 1 -- NOT (TRUE)\n + 2, 1 -- NOT (annotation)\n + 2"
		);
		assert_eq!(
			SqliteQueryBuilder::new()
				.build_select(&in_comment_grouped_not)
				.0,
			"SELECT 1 -- NOT (TRUE)\n + 2, 1 -- NOT (annotation)\n + 2"
		);

		// Recursive CTE and UNION SELECT arms inside a quoted custom template
		// inherit the enclosing string-literal lexical state across all dialects.
		let mut union_sub = Query::select();
		union_sub
			.expr(Expr::cust("1"))
			.union(Query::select().expr(Expr::cust("a -- b")).to_owned());
		let quoted_union_sub = Query::select()
			.expr(Expr::cust_with_values("'?'", [Expr::subquery(union_sub)]))
			.to_owned();
		assert_eq!(
			PostgresQueryBuilder::new()
				.build_select(&quoted_union_sub)
				.0,
			"SELECT '(SELECT 1 UNION SELECT a -- b)'"
		);
		assert_eq!(
			MySqlQueryBuilder::new().build_select(&quoted_union_sub).0,
			"SELECT '(SELECT 1 UNION SELECT a -- b)'"
		);
		assert_eq!(
			SqliteQueryBuilder::new().build_select(&quoted_union_sub).0,
			"SELECT '(SELECT 1 UNION SELECT a -- b)'"
		);

		let mut cte_union_sub = Query::select();
		cte_union_sub
			.with_cte("c", Query::select().expr(Expr::cust("x -- cte")).to_owned())
			.expr(Expr::cust("1"))
			.union(Query::select().expr(Expr::cust("a -- b")).to_owned());
		let quoted_cte_union_sub = Query::select()
			.expr(Expr::cust_with_values(
				"'?'",
				[Expr::subquery(cte_union_sub)],
			))
			.to_owned();
		assert_eq!(
			PostgresQueryBuilder::new()
				.build_select(&quoted_cte_union_sub)
				.0,
			"SELECT '(WITH \"c\" AS (SELECT x -- cte) SELECT 1 UNION SELECT a -- b)'"
		);
		assert_eq!(
			MySqlQueryBuilder::new()
				.build_select(&quoted_cte_union_sub)
				.0,
			"SELECT '(WITH `c` AS (SELECT x -- cte) SELECT 1 UNION SELECT a -- b)'"
		);
		assert_eq!(
			SqliteQueryBuilder::new()
				.build_select(&quoted_cte_union_sub)
				.0,
			"SELECT '(WITH \"c\" AS (SELECT x -- cte) SELECT 1 UNION SELECT a -- b)'"
		);
	}

	#[rstest::rstest]
	fn incremental_scanner_matches_one_shot_across_every_byte_split_and_single_byte_stream() {
		let samples = [
			"E'a''b\\'x' -- trailing",
			"E'a''b\\'x'",
			"E'prefix'\n'quote\\' -- inside'",
			"E'prefix' -- mid\n'quote\\' -- inside' -- trailing",
			"E'prefix' ||\n'ordinary\\' -- trailing",
			"'a''b' -- trailing",
			"\"a\"\"b\" -- trailing",
			"`a``b` -- trailing",
			"[x'y] -- trailing",
			"$tag$a$b$$tag$ -- trailing",
			"$$a$b$$ -- trailing",
			"foo$tag$ -- trailing",
			"$e'\\'x' -- trailing",
			"/* a /* b */ c */ -- trailing",
			"1--2",
			"1-- trailing",
			"1--",
			"1 -- cr\r",
			"1 # hash comment",
		];

		for dialect in [
			SqlCommentDialect::Postgres,
			SqlCommentDialect::MySql,
			SqlCommentDialect::Sqlite,
		] {
			for sample in samples {
				let bytes = sample.as_bytes();
				let expected = ends_with_unterminated_sql_line_comment(sample, dialect, true);

				for split in 0..=bytes.len() {
					let mut two_chunk = SqlCommentScanner::new(dialect);
					two_chunk.advance(&bytes[..split], false);
					two_chunk.advance(bytes, true);
					assert_eq!(
						two_chunk.in_line_comment(),
						expected,
						"two-chunk split mismatch at {split} for {dialect:?} on {sample:?}"
					);
				}

				let mut byte_stream = SqlCommentScanner::new(dialect);
				for end in 1..bytes.len() {
					byte_stream.advance(&bytes[..end], false);
				}
				byte_stream.advance(bytes, true);
				assert_eq!(
					byte_stream.in_line_comment(),
					expected,
					"single-byte stream mismatch for {dialect:?} on {sample:?}"
				);
			}
		}
	}

	#[rstest::rstest]
	fn many_placeholder_custom_template_scans_in_linear_time() {
		let count = 20_000usize;
		let template = std::iter::repeat_n("?", count)
			.collect::<Vec<_>>()
			.join(", ");
		let args: Vec<_> = (0..count as i32).map(Expr::val).collect();
		let mut select = Query::select();
		select.expr(Expr::cust_with_values(template, args));

		let start = std::time::Instant::now();
		let (sql, values) = SqliteQueryBuilder::new().build_select(&select);
		let elapsed = start.elapsed();

		let expected_sql = format!(
			"SELECT {}",
			std::iter::repeat_n("?", count)
				.collect::<Vec<_>>()
				.join(", ")
		);
		assert_eq!(sql, expected_sql);
		assert_eq!(values.len(), count);
		assert!(
			elapsed < std::time::Duration::from_secs(1),
			"20,000-placeholder custom template should scan linearly in well under 1s, took {elapsed:?}"
		);
	}
}

/// Shared regex validating RFC 3339 timestamps (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`),
/// including calendar month lengths and leap-year Feb 29 validation.
///
/// The year is matched once per alternative: ordinary dates take any `YYYY`,
/// while Feb 29 takes only a leap year.
pub(crate) const RFC3339_TIMESTAMP_REGEX: &str = "^(([0-9]{4}-(((0[13578]|1[02])-(0[1-9]|[12][0-9]|3[01]))|((0[469]|11)-(0[1-9]|[12][0-9]|30))|(02-(0[1-9]|1[0-9]|2[0-8]))))|((([0-9]{2})(0[48]|[2468][048]|[13579][26]))|(([02468][048]|[13579][26])00))-02-29)[Tt]([01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9]([.][0-9]+)?([Zz]|[+-]([01][0-9]|2[0-3]):[0-5][0-9])$";

#[derive(Debug)]
enum JsonDocTree {
	Object(std::collections::BTreeMap<String, JsonDocTree>),
	Leaf(JsonContainsValue),
}

impl JsonDocTree {
	fn insert(&mut self, path: &[JsonPathSegment], value: &JsonContainsValue) {
		if path.is_empty() {
			if matches!(value, JsonContainsValue::EmptyObject) && !matches!(self, Self::Object(_)) {
				*self = Self::Object(std::collections::BTreeMap::new());
			}
			return;
		}
		let Self::Object(map) = self else {
			return;
		};
		let key = match &path[0] {
			JsonPathSegment::Key(key) => key.clone(),
			JsonPathSegment::Index(index) => index.to_string(),
		};
		if path.len() == 1 {
			match value {
				JsonContainsValue::EmptyObject => {
					map.entry(key)
						.or_insert_with(|| Self::Object(std::collections::BTreeMap::new()));
				}
				leaf => {
					map.insert(key, Self::Leaf(leaf.clone()));
				}
			}
		} else {
			let child = map
				.entry(key)
				.or_insert_with(|| Self::Object(std::collections::BTreeMap::new()));
			child.insert(&path[1..], value);
		}
	}

	#[cfg(feature = "with-json")]
	fn into_serde_json(self) -> serde_json::Value {
		match self {
			Self::Object(map) => serde_json::Value::Object(
				map.into_iter()
					.map(|(k, v)| (k, v.into_serde_json()))
					.collect(),
			),
			Self::Leaf(leaf) => match leaf {
				JsonContainsValue::Null => serde_json::Value::Null,
				JsonContainsValue::Bool(b) => serde_json::Value::Bool(b),
				JsonContainsValue::Int(i) => serde_json::Value::Number(i.into()),
				JsonContainsValue::UInt(u) => serde_json::Value::Number(u.into()),
				JsonContainsValue::Float(f) => serde_json::Number::from_f64(f)
					.map(serde_json::Value::Number)
					.unwrap_or(serde_json::Value::Null),
				JsonContainsValue::String(s) => serde_json::Value::String(s),
				JsonContainsValue::EmptyObject => serde_json::Value::Object(Default::default()),
			},
		}
	}

	#[cfg(not(feature = "with-json"))]
	fn write_json_string(&self, out: &mut String) {
		use std::fmt::Write;
		match self {
			Self::Object(map) => {
				out.push('{');
				for (idx, (key, value)) in map.iter().enumerate() {
					if idx > 0 {
						out.push(',');
					}
					push_json_escaped_string(out, key);
					out.push(':');
					value.write_json_string(out);
				}
				out.push('}');
			}
			Self::Leaf(leaf) => match leaf {
				JsonContainsValue::Null => out.push_str("null"),
				JsonContainsValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
				JsonContainsValue::Int(i) => {
					let _ = write!(out, "{i}");
				}
				JsonContainsValue::UInt(u) => {
					let _ = write!(out, "{u}");
				}
				JsonContainsValue::Float(f) => {
					if f.is_finite() {
						let _ = write!(out, "{f}");
					} else {
						out.push_str("null");
					}
				}
				JsonContainsValue::String(s) => push_json_escaped_string(out, s),
				JsonContainsValue::EmptyObject => out.push_str("{}"),
			},
		}
	}
}

#[cfg(not(feature = "with-json"))]
fn push_json_escaped_string(out: &mut String, s: &str) {
	use std::fmt::Write;
	out.push('"');
	for ch in s.chars() {
		match ch {
			'"' => out.push_str("\\\""),
			'\\' => out.push_str("\\\\"),
			'\x08' => out.push_str("\\b"),
			'\x0c' => out.push_str("\\f"),
			'\n' => out.push_str("\\n"),
			'\r' => out.push_str("\\r"),
			'\t' => out.push_str("\\t"),
			c if (c as u32) < 0x20 => {
				let _ = write!(out, "\\u{:04x}", c as u32);
			}
			c => out.push(c),
		}
	}
	out.push('"');
}

/// Materialize `JsonContains` entries into a bound JSON `Value` (or JSON string
/// when `with-json` is disabled).
pub(crate) fn json_contains_document_value(
	entries: &[(Vec<JsonPathSegment>, JsonContainsValue)],
) -> crate::value::Value {
	let mut root = JsonDocTree::Object(std::collections::BTreeMap::new());
	for (path, value) in entries {
		root.insert(path, value);
	}
	#[cfg(feature = "with-json")]
	{
		crate::value::Value::Json(Some(Box::new(root.into_serde_json())))
	}
	#[cfg(not(feature = "with-json"))]
	{
		let mut out = String::new();
		root.write_json_string(&mut out);
		crate::value::Value::String(Some(Box::new(out)))
	}
}

/// Query builder trait for generating SQL from query statements
///
/// This trait defines the interface for database-specific query builders
/// that generate SQL syntax for different backends.
///
/// # Implementations
///
/// - [`PostgresQueryBuilder`] - PostgreSQL backend
/// - [`MySqlQueryBuilder`] - MySQL backend
/// - [`SqliteQueryBuilder`] - SQLite backend
/// - [`CockroachDBQueryBuilder`] - CockroachDB backend
///
/// # Examples
///
/// ```rust,ignore
/// use reinhardt_query::backend::{QueryBuilder, PostgresQueryBuilder};
/// use reinhardt_query::prelude::*;
///
/// let builder = PostgresQueryBuilder::new();
/// let stmt = Query::select()
///     .column("id")
///     .column("name")
///     .from("users")
///     .and_where(Expr::col("active").eq(true));
///
/// let (sql, values) = builder.build_select(&stmt);
/// // sql: SELECT "id", "name" FROM "users" WHERE "active" = $1
/// // values: [Value::Bool(true)]
/// ```
pub trait QueryBuilder {
	/// Build SELECT statement
	///
	/// Generates SQL and parameter values for a SELECT statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The SELECT statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_select(&self, stmt: &SelectStatement) -> (String, Values);

	/// Build INSERT statement
	///
	/// Generates SQL and parameter values for an INSERT statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The INSERT statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_insert(&self, stmt: &InsertStatement) -> (String, Values);

	/// Build UPDATE statement
	///
	/// Generates SQL and parameter values for an UPDATE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The UPDATE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_update(&self, stmt: &UpdateStatement) -> (String, Values);

	/// Build DELETE statement
	///
	/// Generates SQL and parameter values for a DELETE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The DELETE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_delete(&self, stmt: &DeleteStatement) -> (String, Values);

	/// Build a GRANT statement after validating statement structure and backend support.
	fn build_grant_checked(
		&self,
		stmt: &GrantStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build GRANT statement
	///
	/// Generates SQL and parameter values for a GRANT statement, panicking if
	/// validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_grant_checked`] to handle errors explicitly.
	fn build_grant(&self, stmt: &GrantStatement) -> (String, Values) {
		self.build_grant_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build a REVOKE statement after validating statement structure and backend support.
	fn build_revoke_checked(
		&self,
		stmt: &RevokeStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build REVOKE statement
	///
	/// Generates SQL and parameter values for a REVOKE statement, panicking if
	/// validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_revoke_checked`] to handle errors explicitly.
	fn build_revoke(&self, stmt: &RevokeStatement) -> (String, Values) {
		self.build_revoke_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build an ALTER DEFAULT PRIVILEGES statement after validating statement structure and backend support.
	fn build_alter_default_privileges_checked(
		&self,
		stmt: &AlterDefaultPrivilegesStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build ALTER DEFAULT PRIVILEGES statement
	///
	/// Generates SQL for an ALTER DEFAULT PRIVILEGES statement, panicking if
	/// validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_alter_default_privileges_checked`] to handle errors explicitly.
	fn build_alter_default_privileges(
		&self,
		stmt: &AlterDefaultPrivilegesStatement,
	) -> (String, Values) {
		self.build_alter_default_privileges_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build a GRANT role membership statement after validating statement structure and backend support.
	fn build_grant_role_checked(
		&self,
		stmt: &GrantRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build GRANT role membership statement
	///
	/// Generates SQL and parameter values for a GRANT role statement, panicking
	/// if validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_grant_role_checked`] to handle errors explicitly.
	fn build_grant_role(&self, stmt: &GrantRoleStatement) -> (String, Values) {
		self.build_grant_role_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build a REVOKE role membership statement after validating statement structure and backend support.
	fn build_revoke_role_checked(
		&self,
		stmt: &RevokeRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build REVOKE role membership statement
	///
	/// Generates SQL and parameter values for a REVOKE role statement, panicking
	/// if validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_revoke_role_checked`] to handle errors explicitly.
	fn build_revoke_role(&self, stmt: &RevokeRoleStatement) -> (String, Values) {
		self.build_revoke_role_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build a CREATE ROLE statement after validating statement structure and backend support.
	fn build_create_role_checked(
		&self,
		stmt: &CreateRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build CREATE ROLE statement
	///
	/// Generates SQL and parameter values for a CREATE ROLE statement, panicking
	/// if validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_create_role_checked`] to handle errors explicitly.
	fn build_create_role(&self, stmt: &CreateRoleStatement) -> (String, Values) {
		self.build_create_role_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build a DROP ROLE statement after validating statement structure and backend support.
	fn build_drop_role_checked(
		&self,
		stmt: &DropRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build DROP ROLE statement
	///
	/// Generates SQL and parameter values for a DROP ROLE statement, panicking
	/// if validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_drop_role_checked`] to handle errors explicitly.
	fn build_drop_role(&self, stmt: &DropRoleStatement) -> (String, Values) {
		self.build_drop_role_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build an ALTER ROLE statement after validating statement structure and backend support.
	fn build_alter_role_checked(
		&self,
		stmt: &AlterRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build ALTER ROLE statement
	///
	/// Generates SQL and parameter values for an ALTER ROLE statement, panicking
	/// if validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_alter_role_checked`] to handle errors explicitly.
	fn build_alter_role(&self, stmt: &AlterRoleStatement) -> (String, Values) {
		self.build_alter_role_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build a CREATE USER statement after validating statement structure and backend support.
	fn build_create_user_checked(
		&self,
		stmt: &CreateUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build CREATE USER statement
	///
	/// Generates SQL and parameter values for a CREATE USER statement, panicking
	/// if validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_create_user_checked`] to handle errors explicitly.
	fn build_create_user(&self, stmt: &CreateUserStatement) -> (String, Values) {
		self.build_create_user_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build a DROP USER statement after validating statement structure and backend support.
	fn build_drop_user_checked(
		&self,
		stmt: &DropUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build DROP USER statement
	///
	/// Generates SQL and parameter values for a DROP USER statement, panicking
	/// if validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_drop_user_checked`] to handle errors explicitly.
	fn build_drop_user(&self, stmt: &DropUserStatement) -> (String, Values) {
		self.build_drop_user_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build an ALTER USER statement after validating statement structure and backend support.
	fn build_alter_user_checked(
		&self,
		stmt: &AlterUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build ALTER USER statement
	///
	/// Generates SQL and parameter values for an ALTER USER statement, panicking
	/// if validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_alter_user_checked`] to handle errors explicitly.
	fn build_alter_user(&self, stmt: &AlterUserStatement) -> (String, Values) {
		self.build_alter_user_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build a RENAME USER statement after validating statement structure and backend support.
	fn build_rename_user_checked(
		&self,
		stmt: &RenameUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build RENAME USER statement
	///
	/// Generates SQL and parameter values for a RENAME USER statement, panicking
	/// if validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_rename_user_checked`] to handle errors explicitly.
	fn build_rename_user(&self, stmt: &RenameUserStatement) -> (String, Values) {
		self.build_rename_user_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build a SET ROLE statement after validating statement structure and backend support.
	fn build_set_role_checked(
		&self,
		stmt: &SetRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build SET ROLE statement
	///
	/// Generates SQL and parameter values for a SET ROLE statement, panicking
	/// if validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_set_role_checked`] to handle errors explicitly.
	fn build_set_role(&self, stmt: &SetRoleStatement) -> (String, Values) {
		self.build_set_role_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build a RESET ROLE statement after validating statement structure and backend support.
	fn build_reset_role_checked(
		&self,
		stmt: &ResetRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build RESET ROLE statement
	///
	/// Generates SQL and parameter values for a RESET ROLE statement, panicking
	/// if validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_reset_role_checked`] to handle errors explicitly.
	fn build_reset_role(&self, stmt: &ResetRoleStatement) -> (String, Values) {
		self.build_reset_role_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Build a SET DEFAULT ROLE statement after validating statement structure and backend support.
	fn build_set_default_role_checked(
		&self,
		stmt: &SetDefaultRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError>;

	/// Build SET DEFAULT ROLE statement
	///
	/// Generates SQL and parameter values for a SET DEFAULT ROLE statement,
	/// panicking if validation or backend capability checks fail. Prefer
	/// [`QueryBuilder::build_set_default_role_checked`] to handle errors explicitly.
	fn build_set_default_role(&self, stmt: &SetDefaultRoleStatement) -> (String, Values) {
		self.build_set_default_role_checked(stmt)
			.unwrap_or_else(|err| panic!("{err}"))
	}

	/// Escape an identifier (table name, column name, etc.)
	///
	/// # Arguments
	///
	/// * `ident` - The identifier to escape
	///
	/// # Returns
	///
	/// The escaped identifier string
	///
	/// # Examples
	///
	/// - PostgreSQL: `escape_identifier("user")` -> `"user"`
	/// - MySQL: `escape_identifier("user")` -> `` `user` ``
	/// - SQLite: `escape_identifier("user")` -> `"user"`
	fn escape_identifier(&self, ident: &str) -> String;

	/// Format a value for SQL
	///
	/// # Arguments
	///
	/// * `value` - The value to format
	/// * `index` - The parameter index (1-based)
	///
	/// # Returns
	///
	/// The formatted placeholder string
	///
	/// # Examples
	///
	/// - PostgreSQL: `format_placeholder(1)` -> `$1`
	/// - MySQL: `format_placeholder(1)` -> `?`
	/// - SQLite: `format_placeholder(1)` -> `?`
	fn format_placeholder(&self, index: usize) -> String;

	/// Build CREATE TABLE statement
	///
	/// Generates SQL and parameter values for a CREATE TABLE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The CREATE TABLE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_create_table(&self, stmt: &CreateTableStatement) -> (String, Values);

	/// Build ALTER TABLE statement
	///
	/// Generates SQL and parameter values for an ALTER TABLE statement.
	/// CockroachDB type changes can produce a semicolon-separated script; use
	/// [`CockroachDBQueryBuilder::build_alter_table_statements`] to execute those
	/// changes as individual prepared statements with escaped schema literals.
	///
	/// # Arguments
	///
	/// * `stmt` - The ALTER TABLE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_alter_table(&self, stmt: &AlterTableStatement) -> (String, Values);

	/// Build DROP TABLE statement
	///
	/// Generates SQL and parameter values for a DROP TABLE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The DROP TABLE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_drop_table(&self, stmt: &DropTableStatement) -> (String, Values);

	/// Build CREATE INDEX statement
	///
	/// Generates SQL and parameter values for a CREATE INDEX statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The CREATE INDEX statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_create_index(&self, stmt: &CreateIndexStatement) -> (String, Values);

	/// Build DROP INDEX statement
	///
	/// Generates SQL and parameter values for a DROP INDEX statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The DROP INDEX statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_drop_index(&self, stmt: &DropIndexStatement) -> (String, Values);

	/// Build CREATE VIEW statement
	///
	/// Generates SQL and parameter values for a CREATE VIEW statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The CREATE VIEW statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_create_view(&self, stmt: &CreateViewStatement) -> (String, Values);

	/// Build DROP VIEW statement
	///
	/// Generates SQL and parameter values for a DROP VIEW statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The DROP VIEW statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_drop_view(&self, stmt: &DropViewStatement) -> (String, Values);

	/// Build TRUNCATE TABLE statement
	///
	/// Generates SQL and parameter values for a TRUNCATE TABLE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The TRUNCATE TABLE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_truncate_table(&self, stmt: &TruncateTableStatement) -> (String, Values);

	/// Build CREATE TRIGGER statement
	///
	/// Generates SQL and parameter values for a CREATE TRIGGER statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The CREATE TRIGGER statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_create_trigger(&self, stmt: &CreateTriggerStatement) -> (String, Values);

	/// Build DROP TRIGGER statement
	///
	/// Generates SQL and parameter values for a DROP TRIGGER statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The DROP TRIGGER statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_drop_trigger(&self, stmt: &DropTriggerStatement) -> (String, Values);

	/// Build a CREATE POLICY statement for a PostgreSQL row security policy.
	///
	/// Using and check expressions are rendered inline, so the returned values
	/// are empty. Backends without row security panic; use the backend's
	/// `build_create_policy_checked` method to receive an error instead.
	fn build_create_policy(&self, stmt: &crate::query::CreatePolicyStatement) -> (String, Values);

	/// Build an ALTER POLICY statement for a PostgreSQL row security policy.
	///
	/// Backends without row security panic; use the backend's
	/// `build_alter_policy_checked` method to receive an error instead.
	fn build_alter_policy(&self, stmt: &crate::query::AlterPolicyStatement) -> (String, Values);

	/// Build a DROP POLICY statement for a PostgreSQL row security policy.
	///
	/// Backends without row security panic; use the backend's
	/// `build_drop_policy_checked` method to receive an error instead.
	fn build_drop_policy(&self, stmt: &crate::query::DropPolicyStatement) -> (String, Values);

	/// Build ALTER INDEX statement
	///
	/// Generates SQL and parameter values for an ALTER INDEX statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The ALTER INDEX statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_alter_index(&self, stmt: &AlterIndexStatement) -> (String, Values);

	/// Build REINDEX statement
	///
	/// Generates SQL and parameter values for a REINDEX statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The REINDEX statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_reindex(&self, stmt: &ReindexStatement) -> (String, Values);

	/// Build CREATE SCHEMA statement
	///
	/// Generates SQL and parameter values for a CREATE SCHEMA statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The CREATE SCHEMA statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_create_schema(&self, stmt: &CreateSchemaStatement) -> (String, Values);

	/// Build ALTER SCHEMA statement
	///
	/// Generates SQL and parameter values for an ALTER SCHEMA statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The ALTER SCHEMA statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_alter_schema(&self, stmt: &AlterSchemaStatement) -> (String, Values);

	/// Build DROP SCHEMA statement
	///
	/// Generates SQL and parameter values for a DROP SCHEMA statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The DROP SCHEMA statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_drop_schema(&self, stmt: &DropSchemaStatement) -> (String, Values);

	/// Build CREATE SEQUENCE statement
	///
	/// Generates SQL and parameter values for a CREATE SEQUENCE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The CREATE SEQUENCE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_create_sequence(&self, stmt: &CreateSequenceStatement) -> (String, Values);

	/// Build ALTER SEQUENCE statement
	///
	/// Generates SQL and parameter values for an ALTER SEQUENCE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The ALTER SEQUENCE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_alter_sequence(&self, stmt: &AlterSequenceStatement) -> (String, Values);

	/// Build DROP SEQUENCE statement
	///
	/// Generates SQL and parameter values for a DROP SEQUENCE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The DROP SEQUENCE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_drop_sequence(&self, stmt: &DropSequenceStatement) -> (String, Values);

	/// Build COMMENT ON statement
	///
	/// Generates SQL and parameter values for a COMMENT ON statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The COMMENT ON statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_comment(&self, stmt: &CommentStatement) -> (String, Values);

	/// Build CREATE DATABASE statement
	///
	/// Generates SQL and parameter values for a CREATE DATABASE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The CREATE DATABASE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_create_database(&self, stmt: &CreateDatabaseStatement) -> (String, Values);

	/// Build ALTER DATABASE statement
	///
	/// Generates SQL and parameter values for an ALTER DATABASE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The ALTER DATABASE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_alter_database(&self, stmt: &AlterDatabaseStatement) -> (String, Values);

	/// Build DROP DATABASE statement
	///
	/// Generates SQL and parameter values for a DROP DATABASE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The DROP DATABASE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_drop_database(&self, stmt: &DropDatabaseStatement) -> (String, Values);

	/// Build OPTIMIZE TABLE statement
	///
	/// Generates SQL and parameter values for an OPTIMIZE TABLE statement.
	/// **MySQL-only**: Other backends will panic with a helpful message.
	///
	/// # Arguments
	///
	/// * `stmt` - The OPTIMIZE TABLE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_optimize_table(&self, stmt: &OptimizeTableStatement) -> (String, Values);

	/// Build REPAIR TABLE statement
	///
	/// Generates SQL and parameter values for a REPAIR TABLE statement.
	/// **MySQL-only**: Other backends will panic with a helpful message.
	///
	/// # Arguments
	///
	/// * `stmt` - The REPAIR TABLE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_repair_table(&self, stmt: &RepairTableStatement) -> (String, Values);

	/// Build CHECK TABLE statement
	///
	/// Generates SQL and parameter values for a CHECK TABLE statement.
	/// **MySQL-only**: Other backends will panic with a helpful message.
	///
	/// # Arguments
	///
	/// * `stmt` - The CHECK TABLE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_check_table(&self, stmt: &CheckTableStatement) -> (String, Values);

	/// Build CREATE FUNCTION statement
	///
	/// Generates SQL and parameter values for a CREATE FUNCTION statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The CREATE FUNCTION statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_create_function(&self, stmt: &CreateFunctionStatement) -> (String, Values);

	/// Build ALTER FUNCTION statement
	///
	/// Generates SQL and parameter values for an ALTER FUNCTION statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The ALTER FUNCTION statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_alter_function(&self, stmt: &AlterFunctionStatement) -> (String, Values);

	/// Build DROP FUNCTION statement
	///
	/// Generates SQL and parameter values for a DROP FUNCTION statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The DROP FUNCTION statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_drop_function(&self, stmt: &DropFunctionStatement) -> (String, Values);

	/// Build CREATE PROCEDURE statement
	///
	/// Generates SQL and parameter values for a CREATE PROCEDURE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The CREATE PROCEDURE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_create_procedure(&self, stmt: &CreateProcedureStatement) -> (String, Values);

	/// Build ALTER PROCEDURE statement
	///
	/// Generates SQL and parameter values for an ALTER PROCEDURE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The ALTER PROCEDURE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_alter_procedure(&self, stmt: &AlterProcedureStatement) -> (String, Values);

	/// Build DROP PROCEDURE statement
	///
	/// Generates SQL and parameter values for a DROP PROCEDURE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The DROP PROCEDURE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_drop_procedure(&self, stmt: &DropProcedureStatement) -> (String, Values);

	/// Build CREATE TYPE statement
	///
	/// Generates SQL and parameter values for a CREATE TYPE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The CREATE TYPE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_create_type(&self, stmt: &CreateTypeStatement) -> (String, Values);

	/// Build ALTER TYPE statement
	///
	/// Generates SQL and parameter values for an ALTER TYPE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The ALTER TYPE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_alter_type(&self, stmt: &AlterTypeStatement) -> (String, Values);

	/// Build DROP TYPE statement
	///
	/// Generates SQL and parameter values for a DROP TYPE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The DROP TYPE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_drop_type(&self, stmt: &DropTypeStatement) -> (String, Values);

	/// Build VACUUM statement
	///
	/// Generates SQL and parameter values for a VACUUM statement.
	/// **PostgreSQL, SQLite, CockroachDB only**: MySQL will panic with a helpful message.
	///
	/// # Arguments
	///
	/// * `stmt` - The VACUUM statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_vacuum(&self, stmt: &VacuumStatement) -> (String, Values);

	/// Build ANALYZE statement
	///
	/// Generates SQL and parameter values for an ANALYZE statement.
	///
	/// # Arguments
	///
	/// * `stmt` - The ANALYZE statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_analyze(&self, stmt: &AnalyzeStatement) -> (String, Values);

	/// Build CREATE MATERIALIZED VIEW statement
	///
	/// Generates SQL and parameter values for a CREATE MATERIALIZED VIEW statement.
	/// **PostgreSQL, CockroachDB only**: MySQL and SQLite will panic with a helpful message.
	///
	/// # Arguments
	///
	/// * `stmt` - The CREATE MATERIALIZED VIEW statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_create_materialized_view(
		&self,
		stmt: &CreateMaterializedViewStatement,
	) -> (String, Values);

	/// Build ALTER MATERIALIZED VIEW statement
	///
	/// Generates SQL and parameter values for an ALTER MATERIALIZED VIEW statement.
	/// **PostgreSQL, CockroachDB only**: MySQL and SQLite will panic with a helpful message.
	///
	/// # Arguments
	///
	/// * `stmt` - The ALTER MATERIALIZED VIEW statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_alter_materialized_view(
		&self,
		stmt: &AlterMaterializedViewStatement,
	) -> (String, Values);

	/// Build DROP MATERIALIZED VIEW statement
	///
	/// Generates SQL and parameter values for a DROP MATERIALIZED VIEW statement.
	/// **PostgreSQL, CockroachDB only**: MySQL and SQLite will panic with a helpful message.
	///
	/// # Arguments
	///
	/// * `stmt` - The DROP MATERIALIZED VIEW statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_drop_materialized_view(
		&self,
		stmt: &DropMaterializedViewStatement,
	) -> (String, Values);

	/// Build REFRESH MATERIALIZED VIEW statement
	///
	/// Generates SQL and parameter values for a REFRESH MATERIALIZED VIEW statement.
	/// **PostgreSQL, CockroachDB only**: MySQL and SQLite will panic with a helpful message.
	///
	/// # Arguments
	///
	/// * `stmt` - The REFRESH MATERIALIZED VIEW statement to build
	///
	/// # Returns
	///
	/// A tuple of (SQL string, parameter values)
	fn build_refresh_materialized_view(
		&self,
		stmt: &RefreshMaterializedViewStatement,
	) -> (String, Values);
}
