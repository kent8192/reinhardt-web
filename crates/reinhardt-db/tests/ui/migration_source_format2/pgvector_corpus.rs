// reinhardt-migration-source: 2
use reinhardt_db::migrations::prelude::*;

pub fn migration() -> Migration {
	Migration::new("0001_frozen_format2_pgvector", "embeddings")
		.add_operation(Operation::create_table("documents").with_columns(vec![
				ColumnDefinition::new("id", FieldType::BigInteger)
					.with_not_null(true)
					.with_primary_key(true),
				ColumnDefinition::new("embedding", FieldType::vector(1536)).with_not_null(true),
				ColumnDefinition::new("normalized_embedding", FieldType::vector(3)).with_generated(
					GeneratedColumnDefinition::typed(
						SchemaExpr::col("embedding").cast(ColumnType::vector(3)),
						GeneratedStorage::Stored,
					),
				),
			]))
		.add_operation(
			Operation::create_index("documents")
				.with_columns(vec!["embedding"])
				.with_index_type(IndexType::hnsw().with_m(16).with_ef_construction(64))
				.with_operator_class("vector_cosine_ops"),
		)
		.add_operation(
			Operation::create_named_index("documents", "documents_embedding_hnsw_default_idx")
				.with_columns(vec!["embedding"])
				.with_index_type(IndexType::hnsw()),
		)
		.add_operation(
			Operation::create_named_index("documents", "documents_embedding_ivfflat_idx")
				.with_columns(vec!["embedding"])
				.with_index_type(IndexType::ivfflat().with_lists(100))
				.with_operator_class("vector_l2_ops"),
		)
		.add_operation(
			Operation::create_named_index("documents", "documents_embedding_ivfflat_default_idx")
				.with_columns(vec!["embedding"])
				.with_index_type(IndexType::ivfflat()),
		)
}

fn main() {
	let _ = migration();
}
