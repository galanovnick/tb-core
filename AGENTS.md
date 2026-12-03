# AGENTS.md

Guidelines for AI coding agents and contributors working on Rust projects.

## Core Principles
- **Clarity first, then performance:** Prioritize readable, maintainable code over cleverness. Avoid obvious performance footguns (unnecessary `.clone()`, quadratic loops on large inputs, heap allocations in hot paths); only introduce SIMD or parallelism (`rayon`) when profiling or workload scale justifies it.
- **Minimal footprint:** Write only the code needed to solve the task. If a small, well-maintained crate replaces nontrivial custom logic without heavy overhead, prefer the crate.
- **Audience calibration:** Assume the user is a Python expert and a Rust novice. Add concise comments explaining non-obvious Rust idioms (lifetimes, ownership, trait bounds), but never add tautological comments or leak instructions/prompts into comments.
- **No emoji or pseudo-emoji Unicode** (e.g., `✓`, `✗`) in code, logs, or docs, except in tests specifically exercising multibyte characters.

## Rust Conventions & Guardrails
- **Error handling:** Use `thiserror` for library errors and `anyhow` (with `.context()`) in binaries. Never use `.unwrap()` in non-test code; use `.expect("invariant reason")` only when failure is logically impossible.
- **Safety & types:** Avoid `unsafe` unless strictly required, and document invariants with a `// SAFETY:` comment. Prefer borrowing (`&T`, `&mut T`, `&str`, `Cow<'_, str>`) over owned types, newtypes over primitive obsession, and exhaustive `match` over catch-all `_`.
- **API & structure:** Keep functions focused (5 or fewer parameters; use a config struct beyond that) and struct fields private by default. Avoid wildcard imports (`use foo::*`) except preludes and `use super::*` in `#[cfg(test)]`.
- **Logging & secrets:** Use `tracing::error!` or `log::error!` instead of `println!` for errors. Never commit `dbg!`, debug `println!`, commented-out code, or secrets. Load secrets from `.env` (gitignored) via `dotenvy`/`std::env`, wrap sensitive values with `secrecy`, and never log PII or tokens.
- **Documentation:** Document all `pub` items (arguments, returns, `# Errors`, and runnable `# Examples`). Ensure doc-tests compile and pass (`cargo test --doc`):

```rust
/// Calculate total cost including tax.
///
/// # Errors
/// Returns `CalculationError::EmptyItems` if `items` is empty, or
/// `CalculationError::InvalidTaxRate` if `tax_rate` is negative.
///
/// # Examples
/// ```
/// # use my_crate::{calculate_total, CalculationError, Item};
/// # fn main() -> Result<(), CalculationError> {
/// let items = [Item { price: 10.0 }, Item { price: 20.0 }];
/// assert_eq!(calculate_total(&items, 0.08)?, 32.40);
/// # Ok(())
/// # }
/// ```
pub fn calculate_total(items: &[Item], tax_rate: f64) -> Result<f64, CalculationError>
```

## Preferred Crates & Stack Rules
Apply only the sections relevant to the current project:

- **General:** `serde` + `serde_json` for JSON; `indicatif` (with context-sensitive messages) for long-running progress; `tokio` for async I/O; `rayon` for CPU-bound parallelism.
- **TUI (`ratatui` + `crossterm`):** Include intuitive mouse controls and always account for scroll offsets when mapping click coordinates.
- **Web API (`axum` + `tower`):** Keep handlers `async` returning `Result<Response, AppError>`, use extractors and shared state instead of globals, add `tower` middleware (timeouts, tracing, compression), and offload CPU-bound work to `tokio::task::spawn_blocking`.
- **Web Frontend (WASM / `dioxus`):**
  - Run all heavy computation in Rust (WASM/Dioxus), never in JavaScript.
  - Use Pico CSS + vanilla JS (no React, jQuery, or component frameworks). Customize styling in a separate CSS/SCSS file with modern typography (Google Fonts allowed), HIG-aligned UX, and adaptive light/dark themes with a manual toggle.
  - Always rebuild the WASM bundle after editing Rust code that affects it.
- **Data Processing (`polars`):** Always use `polars` for dataframes. Never inspect more than 10 rows at a time to protect context, and do not separately print row counts or schemas when printing a dataframe.
- **Python Bindings (PyO3 / `maturin`):**
  - **Never** run `cargo build --features python` (it fails); always rebuild with `maturin` after Rust edits.
  - Use `uv` to manage dependencies and create a gitignored `.venv` (never use system Python). Install `ipykernel` and `ipywidgets` in `.venv` for Jupyter compatibility without adding them to package dependencies.
  - Python code must use full type hints (`T | None`), pass `mypy` with zero errors, avoid `Any` and mutable default arguments, and keep functions to 5 or fewer parameters.

## Benchmarking
- Never run benchmarks in parallel or with `RUSTFLAGS` (including `target-cpu=native`).
- Never game benchmarks to hit targets. Ensure cross-library comparisons are apples-to-apples and disable caching or shared state between benchmark runs.

## Tooling & Workflow
- Do not read or search `Cargo.lock` unless actively debugging dependency resolution.
- When generating images (PNG/WEBP), inspect the rendered output to verify it meets requirements.
- Enforce zero warnings via CI/CLI flags (`-D warnings`), not `#![deny(warnings)]` in source files.

## Pre-Commit Checklist
Run and verify before reporting a task complete:
1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace` (including doc tests; mock external APIs/DBs/filesystems in unit tests)
4. If PyO3 project and Rust changed: `source .venv/bin/activate && maturin develop --release --features python`
5. If WASM project and Rust changed: `wasm-pack build --target web --out-dir web/pkg`
