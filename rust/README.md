# rust

Rust workspace members live here.

- `wheels`: public `no_std` crate
- `wheels-macros`: proc-macro implementation crate
- [The resize rent program test](program-test/resize-rent/test_resize_rent.py) exercises account growth and refunds in LiteSVM.

## Running the tests

Run `cargo test --locked` from the repository root. It runs the Rust tests and
doctests, builds the resize rent program for Solana, and runs its eight LiteSVM
cases against that build. To run just the LiteSVM suite, use
`cargo test --locked -p resize-rent-test`.

The program test needs `cargo-build-sbf` and `uv` on your `PATH`. CI uses
`cargo-build-sbf` 4.1.0 and `uv` 0.13.9. Install the SBF builder with
`cargo +stable install --locked --version 4.1.0 --bin cargo-build-sbf cargo-build-sbf`.
The [uv installation guide](https://docs.astral.sh/uv/getting-started/installation/)
covers installation on each platform.

The first run downloads Solana's platform tools and the script's pinned
`solders` dependency. Later runs reuse the tools and compiled program and
execute all eight cases again.
