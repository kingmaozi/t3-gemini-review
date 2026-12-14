# Rust starter task entry. Run `just` to list recipes, `just check` for the full gate.
default:
    @just --list

# Full gate: format check + clippy + nextest + doc tests.
check: fmt-check lint test doc-test

fmt:
    cargo fmt --all

[private]
fmt-check:
    cargo fmt --all -- --check

lint:
    cargo clippy --all-targets -- -D warnings

test:
    cargo nextest run

doc-test:
    cargo test --doc

audit:
    cargo deny check

unused:
    cargo machete

linux-x64:
    cargo build --target x86_64-unknown-linux-musl --release

clean-old:
    cargo clean
