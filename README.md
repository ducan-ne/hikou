# hikou

**Your shell deserves a better editor.**

Hikou brings code editor features to your Bash prompt. Complete a script name, expand a selection from one word to a whole pipeline, or accept an AI edit halfway through a command.

One Rust builtin, no plugin manager. Keep your terminal and your Bash completions. [Coming from zsh?](#coming-from-zsh)

![Hikou demo](examples/demo_overview.gif)

> [!WARNING]
> **AI predictions are on by default.** When a provider is available, hikou can send your command line, edits, working directory, file names, shell history, exit status and cached help text. Suggestions can reveal this information on screen.
>
> **Clipboard sharing is off by default** (since v0.2.1). Turn it on with `hikou suggestions --ai-clipboard true`. v0.2.0 shares clipboard history whenever predictions are on, so upgrade by re-running the install command. Text you paste into a command is still part of that command. [Clipboard settings and cache location](docs/configuration.md#clipboard-privacy)

## Install

On macOS, install a recent Bash with `brew install bash` first. Run the following in Bash.

```bash
curl -fsSL https://raw.githubusercontent.com/ducan-ne/hikou/master/install.sh | bash
```

Open a new Bash session and run `hikou run-tutorial`. To install and activate in the current Bash session in one step, use this instead.

```bash
source <(curl -fsSL https://raw.githubusercontent.com/ducan-ne/hikou/master/install.sh)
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

5. Explain the [privacy warning](#hikou). Leave clipboard sharing off unless the user asks for it. To turn AI prediction off, add `hikou suggestions --ai-suggest false` below the loader in `~/.bashrc`.

To uninstall, remove the `# >>> hikou >>>` block from `~/.bashrc`.

## Features

### Complete commands as you type

![Flags, files and metadata as you type](examples/demo_completion.gif)

- Type `bun run ` to browse scripts from `package.json` with Bun’s Bash completion loaded, or `cat src/` to explore files and directories.
- **No completion script?** Hikou reads `--help` and suggests subcommands, flags and flag values with their descriptions. It runs only the subcommand you typed, caches the result, and sandboxes the run on macOS (and on Linux with bubblewrap).
- Fuzzy search in the list and in paths.
- File icons, `LS_COLORS`, modification times for files, branches, tags and stashes.
- Glob and `extglob` preview and expansion.
- Aliases expand before completion, and completion works inside `$( )` and `<( )`.

### Predict your next edit

![hikou spots the typo in `fetaure-x` and fixes it in place](examples/demo_prediction.gif)

- Edits anywhere in the line, not only at the cursor: typos, renames, wrong flags. Shown as an inline diff, accepted with `Tab`.
- Appends show as ghost text, accepted with `Right` or `End`.
- Works with the sign-in you already have. `auto` picks the first it finds: Cursor, Antigravity, Codex (including `OPENAI_API_KEY`), then the `claude` CLI. Requests use your account and its quota or billing.
- Choose one with `hikou suggestions --ai-provider <name>`, or turn prediction off with `--ai-suggest false`.

These integrations use your account. Check your provider’s terms before enabling them.

### Edit like a code editor

- Press `Option+Shift+=` to grow a selection from a word to a quoted string, a flag and its value, or a whole pipeline. Shrink it with `Option+Shift+-`.
- Edit multiple lines with syntax highlighting, paired quotes and brackets, undo and redo.
- Remap keys or set up leader keys.
- By default your terminal handles mouse selection outside menus. Press `Esc` with no menu or suggestion open to give hikou the mouse, or use `hikou mouse --mode smart`. Then click to move the cursor, click a prompt directory to enter it, or right-click to copy its path.

### Find past commands

![Type `crgo`, find every cargo command](examples/demo_history.gif)

- Inline suggestions as you type. Accept all of it, or one word at a time.
- `Ctrl+R` fuzzy search, full screen. `Up` walks prefix matches.
- `Alt+R` brings back commands you abandoned with `Ctrl+C`.
- Optional JSONL backend: sync across open shells, record directory, exit status and duration, and prefer commands run in the current directory.

### Ask your agent

![Ask in plain English, get the command](examples/demo_agent.gif)

- Write plain English, press `Alt+Enter`, pick a command from your agent's answers.
- `Alt+Enter` on an empty prompt asks it to fix the command that just failed.
- Agent mode uses a separate command configured with `hikou set-agent-mode`. The `--ai-provider` setting only controls predictions. See [agent examples](examples/agent_mode.sh).

### Customize your prompt

- Keep your `PS1` or configure zsh-style `RPS1`, transient prompts, rulers and a fill line.
- Async widgets (for slow things like git status), command duration, clickable elements.
- Animations and an animated cursor.

### Keyboard shortcuts

| Key | What it does |
|---|---|
| `Tab` | Accept the AI edit or ghost text. In a menu, move to the next item |
| `Shift+Tab` | Previous menu item. With no menu, generate a completion script for the command |
| `Esc` | Dismiss a suggestion or menu. With nothing open, give the mouse to hikou |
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
