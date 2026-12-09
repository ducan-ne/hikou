# AI Agent Developer Guide: `hikou`

This document provides a simplified developer guide for [hikou](.), a Bash plugin replacing standard GNU readline with a modern, Rust-based line editor.

## Key Files
- **[src/bash_builtin.rs](src/bash_builtin.rs)**: C FFI bindings loaded directly into the host Bash process (e.g. `hikou_get_char`).
- **[src/app/mod.rs](src/app/mod.rs)**: The main TUI application loop, redraw coordination, and frame rendering.
- **[src/app/actions.rs](src/app/actions.rs)**: Handles keystrokes, keybindings, modes, and command actions.
- **[src/shell/bash/funcs.rs](src/shell/bash/funcs.rs)**: Bridges Rust code with the host Bash shell (variable retrieval, path resolution, and calling Bash functions/hooks).
- **[src/shell/bash/symbols.rs](src/shell/bash/symbols.rs)**: C-compatible definitions of GNU Bash internal types, structures, and global variables.
- **[src/prompt_manager.rs](src/prompt_manager.rs)**: Asynchronous shell prompt widgets, PS1 configurations, and terminal animations.
- **[crates/flybuffer](crates/flybuffer)**: Text state management, cursor movements, and undo/redo stacks.
- **[crates/flycomp](crates/flycomp)**: Vendored `--help` and man page parser (from HalFrgrd/flycomp). Help texts for its tests live in `crates/flycomp/tests/help_texts/`.
- **[src/completions/help_comp.rs](src/completions/help_comp.rs)**: Lazy completions from `--help` for commands without a compspec, cached per subcommand path. Also gives the help context for Cursor Tab.
- **[src/cursor_tab.rs](src/cursor_tab.rs)**: Cursor Tab next-edit predictions (Cursor `StreamCpp` over curl): the request file with context comment sections, the edit diff history, the debounce per edit kind, the accept/reject feedback that filters predictions, and the predicted command line. The app shows appends as ghost text and other edits as an inline diff (`write_buffer_with_edit_prediction` in `src/app/ui.rs`).
- **[src/clipboard_history.rs](src/clipboard_history.rs)**: Background clipboard reader and the filtered clipboard history used as Cursor Tab context.

## Useful Commands
```bash
# Build the loadable builtin library (target/debug/libhikou.so)
cargo build

# Load the plugin in the current Bash session
enable -f target/debug/libhikou.so hikou

# Unload the plugin and restore default readline
enable -d hikou

# Run unit tests only (avoids slow different-bash-version integration tests)
cargo test --lib

# To run flycomp unit tests specifically
cargo test -p flycomp

# Format the codebase after making changes
cargo fmt

# Run Code Quality CI checks locally
cargo fmt --all -- --check
cargo clippy --workspace --all-features -- -D warnings
cargo doc --workspace --no-deps --document-private-items
```

> [!TIP]
> Avoid running the full `cargo test` suite locally. The integration tests (`tests/docker_integration_tests.rs`) spawn Docker containers testing multiple versions of Bash, which is extremely slow. Prefer running `cargo test --lib` or testing specific packages. Before pushing, verify code quality with `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features -- -D warnings`, and `cargo doc --workspace --no-deps --document-private-items`.

## Guidelines
1. **Safety & Stability**: `hikou` runs inside the active shell process. Avoid unwinding panics across the C FFI boundary; wrap entry points in `catch_unwind_safe` to prevent shell crashes. Never create an `App` instance in library unit tests, as `App` depends on global FFI symbols (like `history_list` or `current_readline_prompt`) that are only resolved dynamically when loaded inside Bash, causing linker failures in library test targets.
2. **Terminal Rendering**: Uses `ratatui` to draw suggestions, widgets, and tooltips. Ensure components handle narrow or resizing terminal viewports gracefully.
3. **Interactive UI via Tagged Cells**: To map terminal mouse coordinates to actions, `hikou` uses `TaggedCell` ([crates/flycontent/src/builder.rs](crates/flycontent/src/builder.rs#L193)) in its rendering buffer `Contents` ([crates/flycontent/src/builder.rs](crates/flycontent/src/builder.rs#L214)).
   * Each cell associates a `ratatui::buffer::Cell` with a `Tag` enum (e.g., `Tag::Command`, `Tag::Suggestion`, `Tag::TutorialNext`).
   * Use `get_tagged_cell` in [src/app/mod.rs](src/app/mod.rs#L355) to map mouse events (`column`, `row`) to interactive components.
   * When drawing clickable elements or widgets, ensure they are written using tagged methods (like `write_tagged_span` or `write_tagged_line`).

