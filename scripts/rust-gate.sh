#!/usr/bin/env bash
# Zero-trust Rust gate.
# Exit codes: 0 = pass, 1 = gate failure, 2 = DEGRADED (required tool missing).
set -euo pipefail

cd "$(dirname "$0")/.."

missing=0
for tool in cargo rustfmt cargo-clippy cargo-nextest; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "[gate] DEGRADED: required tool not found in PATH: $tool" >&2
        missing=1
    fi
done
if ! cargo fmt --version >/dev/null 2>&1; then
    echo "[gate] DEGRADED: cargo-fmt component missing (run: rustup component add rustfmt clippy)" >&2
    missing=1
fi
if ! cargo clippy --version >/dev/null 2>&1; then
    echo "[gate] DEGRADED: cargo-clippy component missing (run: rustup component add rustfmt clippy)" >&2
    missing=1
fi
if ! cargo nextest --version >/dev/null 2>&1; then
    echo "[gate] DEGRADED: cargo-nextest missing (run: cargo binstall cargo-nextest)" >&2
    missing=1
fi
if [ "$missing" -ne 0 ]; then
    exit 2
fi

# Anti-cheat scan (only inside a git work tree): block edits to the gate
# config files, and any newly added #[allow(...)] without a same-line reason.
if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    config_diff="$(git diff HEAD -- Cargo.toml clippy.toml rust-toolchain.toml 2>/dev/null || true)"
    if [ -n "$config_diff" ]; then
        echo "[gate] BLOCKED: gate config changed (Cargo.toml / clippy.toml / rust-toolchain.toml):" >&2
        printf '%s\n' "$config_diff" >&2
        exit 1
    fi
    added_allow="$(git diff HEAD -U0 2>/dev/null | grep -E '^\+' | grep -Ev '^\+\+\+' | grep -E '#\[allow\(' | grep -vE 'reason[[:space:]]*=' || true)"
    if [ -n "$added_allow" ]; then
        echo "[gate] BLOCKED: new #[allow(...)] without reason= :" >&2
        printf '%s\n' "$added_allow" >&2
        exit 1
    fi
    untracked_rs="$(git ls-files --others --exclude-standard -- '*.rs' 2>/dev/null || true)"
    if [ -n "$untracked_rs" ]; then
        while IFS= read -r f; do
            hits="$(grep -En '#\[allow\(' "$f" 2>/dev/null | grep -vE 'reason[[:space:]]*=' || true)"
            if [ -n "$hits" ]; then
                echo "[gate] BLOCKED: #[allow(...)] without reason= in new file $f:" >&2
                printf '%s\n' "$hits" >&2
                exit 1
            fi
        done <<< "$untracked_rs"
    fi
fi

echo "[gate] cargo fmt --check"
cargo fmt --all -- --check

echo "[gate] cargo clippy --all-targets -- -D warnings"
cargo clippy --all-targets -- -D warnings

echo "[gate] cargo nextest run"
cargo nextest run

echo "[gate] cargo test --doc"
cargo test --doc

echo "[gate] PASS"
