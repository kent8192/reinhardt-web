#!/usr/bin/env bash
# Build outside the workspace so no other test can enable extra features.
set -euo pipefail
cd "$(dirname "$0")"
for feature in database db-postgres db-mysql db-sqlite db-cockroachdb db-pgvector; do
	args=(--manifest-path probe/Cargo.toml --no-default-features --features "$feature")
	cargo check "${args[@]}"
	echo "$feature cargo check passed"
	tree=$(cargo tree "${args[@]}" --edges normal --prefix none)
	if grep -E '^(reinhardt-(http|server|rest|views|di|auth|pages)|reqwest|hyper-util) v' <<<"$tree"; then
		echo "Unexpected dependency for $feature" >&2
		exit 1
	fi
	echo "$feature cargo tree passed, no forbidden dependencies"
done
cargo run --manifest-path linked/Cargo.toml
