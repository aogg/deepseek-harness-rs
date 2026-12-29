# zsui vendor patches

This directory is a vendored copy of the upstream `zsui` crate. To keep the
`deepseek-harness-rs` repository free of tracked JavaScript files, the
upstream comparison demo frontend was removed from this copy:

- `comparisons/tauri_notepad/frontend/app.js`
- `comparisons/tauri_notepad/frontend/invoice.js`

Nothing in these two files participates in `cargo build` / `cargo test -p zsui`
(only `src/` and `examples/*.rs` are compiled). The archived copies live in
`deepseek-harness-rs-js/archive/zsui-demo/`.

When syncing a new upstream `zsui` snapshot, delete these two files again (or
re-apply this note) so they do not flow back into the Rust repository.
