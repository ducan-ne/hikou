# Installing and upgrading hikou

## Installation

Install the latest release with:

```bash
curl -fsSL https://raw.githubusercontent.com/ducan-ne/hikou/master/install.sh | bash
```

To activate hikou immediately in the current interactive Bash session:

```bash
source <(curl -fsSL https://raw.githubusercontent.com/ducan-ne/hikou/master/install.sh)
```

On macOS, install a modern Bash first:

```bash
brew install bash
```

## What the installer does

1. Detects your operating system, architecture, and libc variant.
2. Downloads the matching release archive and checksum from GitHub Releases.
3. Verifies the checksum before extracting anything.
4. Installs `libhikou` user-locally, normally under `~/.local/lib`.
5. Detects Flyline configuration in `~/.bashrc` and migrates it to hikou unless `HIKOU_MIGRATE_FLYLINE=0` is set.
6. Copies `~/.local/share/flyline` to `~/.local/share/hikou` when possible, leaving the original data in place.
7. Backs up `~/.bashrc` before modifying it.
8. Adds or updates a managed loader block when the Bash configuration does not already load hikou:

   ```bash
   # >>> hikou >>>
   # Managed by hikou. Edit ~/.bashrc outside this block, or remove the block to disable hikou.
   if [[ $- == *i* ]] && [[ -z "${HIKOU_DISABLE:-}" ]]; then
       enable hikou 2>/dev/null || enable -f '/path/to/libhikou.so' hikou
   fi
   # <<< hikou <<<
   ```

If an existing Flyline configuration already loads hikou after migration, the installer leaves that loader in place rather than adding a duplicate.

## Upgrading

Re-run the same install command. Existing shell sessions continue to use the version already loaded in memory, so open a new shell to use the upgrade.

To reload manually in the current shell:

```bash
enable -d hikou
enable -f "$HIKOU_LOAD_DIR/libhikou.so" hikou
```

On macOS the library suffix is `.dylib` rather than `.so`.

## Configuration variables

| Environment variable | Description | Default |
|---|---|---|
| `HIKOU_INSTALL_DIR` | Directory where the shared library is installed. | existing Flyline/Hikou load directory, otherwise `~/.local/lib` |
| `HIKOU_INSTALL_VERSION` | Install a specific release tag instead of the latest release. | latest release |
| `HIKOU_MIGRATE_FLYLINE` | Set to `0` to disable Flyline migration. | `1` |
| `HIKOU_DISABLE` | Set in the shell environment to skip loading hikou from the managed block. | unset |

Legacy `FLYLINE_LOAD_DIR` is also respected when migrating an active Flyline installation.

## Custom installation example

```bash
export HIKOU_INSTALL_DIR="$HOME/apps/lib"
export HIKOU_INSTALL_VERSION="v1.10.0"
curl -fsSL https://raw.githubusercontent.com/ducan-ne/hikou/master/install.sh | bash
```
