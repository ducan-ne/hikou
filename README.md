# hikou

**The predictive input layer for the agentic terminal.**

Hikou is a fast, AI-native input layer for Bash. It replaces the readline input surface with a modern terminal UI while remaining Bash-compatible: same shell, same history, same completions, same muscle memory.

![Hikou demo](examples/demo_overview.gif)

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/ducan-ne/hikou/master/install.sh | bash
```

To activate Hikou immediately in the current Bash session:

```bash
source <(curl -fsSL https://raw.githubusercontent.com/ducan-ne/hikou/master/install.sh)
```

Then open a new shell or run:

```bash
hikou run-tutorial
```

On macOS, install a modern Bash first:

```bash
brew install bash
```

The installer:

- downloads the correct `libhikou` build for your OS, architecture, and libc
- verifies the release checksum
- installs user-locally; no `sudo` required
- detects an existing Flyline setup and migrates supported configuration forward
- backs up `~/.bashrc` before modifying it
- adds a small managed loader block when needed

Set `HIKOU_MIGRATE_FLYLINE=0` before running the installer to opt out of Flyline migration.

## Features

### Predictive input

AI ghost text and next-edit predictions appear directly in the command line. Accept with `Tab`, `Right`, or `End` when the cursor is at the end of the buffer.

Hikou currently uses a locally authenticated AI backend for predictions. Disable them with:

```bash
hikou suggestions --ai-suggest false
```

### Smart completion

Automatic tab-completion suggestions, inline completion ghost text, Nerd Font icons, Git reference metadata, and synthesized completions for commands that do not ship useful Bash completions.

### Command history

Inline history suggestions as you type, plus fuzzy full-screen history search when you want to explore older commands.

### Rich prompts

Dynamic left prompts, right prompts, transient prompts, rulers, asynchronous widgets, animations, and clickable prompt elements. Hikou works with normal Bash prompt variables instead of replacing Bash itself.

### Modern editing

Syntax highlighting, bracket and quote closing, editor-like text selection, multi-line editing, undo/redo, smart word movement, and configurable keybindings.

### Mouse support

Click to move the cursor, select text, interact with completion menus, and use clickable prompt widgets. Mouse capture is designed to stay out of normal terminal text selection.

### Bash-native

Hikou is a Bash loadable builtin written in Rust. It runs in the same process as Bash rather than wrapping your shell in another shell or requiring a terminal-specific integration.

## Opinionated by default

Hikou is designed to be useful before you configure anything. The default experience enables predictive input, smart completion, inline history, animations, and editor-quality interactions.

Advanced configuration is still available through the `hikou` builtin:

```bash
hikou settings
hikou key list
hikou editor --show-inline-history false
hikou mouse --mode disabled
```

See [examples](examples/) and [docs/configuration.md](docs/configuration.md) for the full configuration reference.

## Migrating from Flyline

The installer scans `~/.bashrc` for Flyline-related configuration, translates Flyline references to Hikou, and copies `~/.local/share/flyline` to `~/.local/share/hikou` when possible. It does not execute arbitrary shell configuration while scanning.

Before making changes, the installer writes a backup named like:

```text
~/.bashrc.hikou-backup-20261209-201500
```

Migration is additive and non-destructive: the original Flyline data directory is left in place.

## Requirements

- Bash 4.4 or newer recommended
- macOS users generally need Homebrew Bash because the system Bash is too old
- A terminal with modern color and keyboard support is recommended
- Nerd Font recommended for completion icons

## Acknowledgements

Hikou began as a friendly fork of [Flyline](https://github.com/HalFrgrd/flyline) by HalFrgrd. Thanks to the original author and contributors for building the foundation this project is based on.

The Bash lexer implementation is derived from [flash](https://github.com/raphamorim/flash) by Raphael Amorim, licensed under GPL-3.0.

## License

Source code is available under the MIT license. Distributed binaries and combined works loaded into GNU Bash are available under GPLv3. See [LICENSE-MIT](LICENSE-MIT) and [LICENSE-GPLv3](LICENSE-GPLv3).
