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
- adds a small managed loader block to `~/.bashrc` — remove it to uninstall

## Set up with your AI agent

Paste this into Claude Code, Codex, Cursor or any agent that can run commands:

```text
Install hikou from github.com/ducan-ne/hikou by following the Agent setup steps in its README.
```

### Agent setup

1. Check the Bash version with `bash --version`. On macOS the system Bash is too old: run `brew install bash` and use `"$(brew --prefix)/bin/bash"` in the steps below.
2. Install (no `sudo`; adds a managed block to `~/.bashrc`):

   ```bash
   curl -fsSL https://raw.githubusercontent.com/ducan-ne/hikou/master/install.sh | bash
   ```

3. On macOS, make sure `~/.bash_profile` sources `~/.bashrc`. The installer warns when it does not.
4. Verify in an interactive shell, because hikou does not load in non-interactive ones:

   ```bash
   bash -ic 'hikou --version'
   ```

5. Configure by adding `hikou` commands to `~/.bashrc`, below the managed block:

   ```bash
   hikou suggestions --ai-provider claude   # auto, cursor, antigravity, codex, claude
   hikou suggestions --ai-suggest false     # turn AI prediction off
   ```

To uninstall, remove the `# >>> hikou >>>` block from `~/.bashrc`.

## Features

One builtin, no plugin manager, no config needed. Everything is on by default unless it says otherwise.

### AI next-edit prediction

![hikou spots the typo in `fetaure-x` and fixes it in place](examples/demo_prediction.gif)

- Edits anywhere in the line, not only at the cursor: typos, renames, wrong flags. Shown as an inline diff, accepted with `Tab`.
- Appends show as ghost text, accepted with `Right` or `End`.
- Works with the sign-in you already have. `auto` picks the first it finds: Cursor, Antigravity, Codex (including `OPENAI_API_KEY`), then the `claude` CLI. Requests use your account and its quota or billing.
- Choose one with `hikou suggestions --ai-provider <name>`, or turn prediction off with `--ai-suggest false`.

> [!IMPORTANT]
> To predict, hikou sends context to the provider: the command line, working directory, file names, shell history, clipboard history and `--help` output. A prediction can show that text on screen, so turn AI off before screen sharing. Text that looks like a secret is never kept in the clipboard history. These are not official integrations of the providers, so check that your provider's terms allow this use.

### Completion as you type

![Flags, files and metadata as you type](examples/demo_completion.gif)

- A popup and ghost text appear while you type, from your existing Bash completions: subcommands, flags, `package.json` scripts, branches.
- **No completion script? hikou reads `--help`** and suggests subcommands, flags and flag values with their descriptions. It runs only the subcommand you typed, caches the result, and sandboxes the run on macOS (and on Linux with bubblewrap).
- Fuzzy search in the list and in paths.
- File icons, `LS_COLORS`, modification times for files, branches, tags and stashes.
- Glob and `extglob` preview and expansion.
- Aliases expand before completion, and completion works inside `$( )` and `<( )`.

### History

![Type `crgo`, find every cargo command](examples/demo_history.gif)

- Inline suggestions as you type. Accept all of it, or one word at a time.
- `Ctrl+R` fuzzy search, full screen. `Up` walks prefix matches.
- `Alt+R` brings back commands you abandoned with `Ctrl+C`.
- Optional JSONL backend: sync across open shells, record directory, exit status and duration, and prefer commands run in the current directory.

### Ask your agent

![Ask in plain English, get the command](examples/demo_agent.gif)

- Write plain English, press `Alt+Enter`, pick a command from your agent's answers.
- `Alt+Enter` on an empty prompt asks it to fix the command that just failed.
- Works with `claude` or any command you configure.

### Editing like a code editor

- Syntax highlighting, auto-closing quotes and brackets, multi-line editing, undo and redo.
- Configurable keybindings, key remaps and leader keys.

### Mouse

- Your terminal keeps the mouse, so selecting text works as usual. hikou takes it only while one of its menus is open.
- For click-to-move-cursor at any time, use `hikou mouse --mode smart`.
- Click a directory in the prompt to `cd` there. Right-click to copy its path.

### Prompt

- Uses your normal `PS1`, plus zsh-style `RPS1`, transient prompts, rulers and a fill line.
- Async widgets (for slow things like git status), command duration, clickable elements.
- Animations and an animated cursor.

### Bash-native

A loadable builtin written in Rust. It runs inside Bash, not as a wrapper shell, and needs no particular terminal. Your history, completions, `fzf` and Atuin keep working.

### And more

| Key | What it does |
|---|---|
| `Tab` | Accept the AI edit or ghost text; in a menu, move to the next item |
| `Shift+Tab` | Previous menu item; with no menu, generate a completion script for the command |
| `Esc` | Dismiss a suggestion or menu; with nothing open, give the mouse to hikou |
| `Option+Shift+=` / `Option+Shift+-` | Smart select: expand or shrink (word, quotes, flag and value, pipeline, line) |
| `Ctrl+A` / `Cmd+A` | Select the whole line (`Home` goes to the start) |
| `Shift`+arrows | Select text |
| `Ctrl+Right` / `Alt+Right` | Accept one word, or one word part, of ghost text |
| `Ctrl+R` / `Alt+R` | Search history, or commands you abandoned |
| `Alt+Enter` | Ask your agent, or fix the last failed command |
| `Left` at line start, then `Ctrl+C` | Pick a directory in the prompt and copy its path |

On Linux, `Option` is `Alt`. `Cmd` shortcuts need a terminal that passes them through. `hikou key list` shows every binding.

## Coming from zsh?

| You use | In hikou |
|---|---|
| zsh-autosuggestions | Built in, plus AI edits |
| zsh-syntax-highlighting | Built in |
| Completion menu, fzf-tab | Built in, with fuzzy search |
| `Ctrl+R` with fzf | Built in; fzf and Atuin can be bound instead |
| `RPROMPT`, transient prompt | `RPS1`, `PS1_FINAL` |

Bring your history: `hikou history --backend hikou`, then `hikou history import ~/.zsh_history`. Your zsh plugins, functions and `.zshrc` do not carry over, because hikou runs in Bash.

## Configure

```bash
hikou settings      # what differs from the defaults
hikou key list
hikou run-tutorial
```

Type `hikou ` and browse the suggestions. Put the commands you want to keep in `~/.bashrc`. See [examples](examples/) and [docs/configuration.md](docs/configuration.md).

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
