#!/usr/bin/env bash
# Hikou installer
# Usage: source <(curl -sSfL https://raw.githubusercontent.com/ducan-ne/hikou/master/install.sh)
#   or:  curl -sSfL https://raw.githubusercontent.com/ducan-ne/hikou/master/install.sh | bash
#
# NOTE FOR MAINTAINERS:
# Both `source <(curl ...)` and traditional `curl ... | sh` (or `curl ... | bash`) MUST work
# and continue to be supported for posterity.
# - Sourcing via `source <(...)` automatically activates Hikou immediately in the current interactive session.
# - Running via `curl ... | sh` / `curl ... | bash` performs the installation and prints activation instructions.
# - Non-Bash environments (like `dash`) are safely caught by `verify_bash_environment()`.

if [ -n "${BASH_SOURCE:-}" ] && [ -n "${BASH_SOURCE[0]:-}" ] && [ "${BASH_SOURCE[0]}" != "$0" ]; then
    _HIKOU_IS_SOURCED=true
    _HIKOU_SAVED_OPTS="$(set +o)"
    _HIKOU_SAVED_TRAP="$(trap -p EXIT || true)"
else
    _HIKOU_IS_SOURCED=false
fi

set -eu

expand_path() {
    case "$1" in
        '~/'*) echo "${HOME}/${1#~/}" ;;
        '~')   echo "${HOME}" ;;
        *)     echo "$1" ;;
    esac
}

REPO="ducan-ne/hikou"
BASHRC="${HOME}/.bashrc"

if [ -n "${HIKOU_INSTALL_DIR:-}" ]; then
    INSTALL_DIR="$(expand_path "$HIKOU_INSTALL_DIR")"
elif [ -n "${HIKOU_LOAD_DIR:-${FLYLINE_LOAD_DIR:-}}" ]; then
    INSTALL_DIR="$(expand_path "${HIKOU_LOAD_DIR:-${FLYLINE_LOAD_DIR:-}}")"
else
    existing_flyline_lib=""
    if [ -f "$BASHRC" ]; then
        existing_flyline_lib="$(sed -nE "s/.*-f[[:space:]]+['\"]?([^'\"[:space:]]*libflyline\.(so|dylib))['\"]?.*/\1/p" "$BASHRC" | head -1)"
    fi
    if [ -n "$existing_flyline_lib" ]; then
        INSTALL_DIR="$(dirname "$(expand_path "$existing_flyline_lib")")"
    else
        INSTALL_DIR="${HOME}/.local/lib"
    fi
fi

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

is_sourced() {
    [ "${_HIKOU_IS_SOURCED:-false}" = "true" ]
}

is_interactive() {
    case "$-" in
        *i*) return 0 ;;
        *)   return 1 ;;
    esac
}

cleanup_hikou_install() {
    if [ -n "${TMP_DIR:-}" ] && [ -d "$TMP_DIR" ]; then
        rm -rf "$TMP_DIR"
    fi
    if [ "${_HIKOU_IS_SOURCED:-false}" = "true" ]; then
        if [ -n "${_HIKOU_SAVED_OPTS:-}" ]; then
            eval "$_HIKOU_SAVED_OPTS" 2>/dev/null || true
        fi
        if [ -n "${_HIKOU_SAVED_TRAP:-}" ]; then
            eval "$_HIKOU_SAVED_TRAP" 2>/dev/null || true
        else
            trap - EXIT 2>/dev/null || true
        fi
        unset -f expand_path say warn err err_no_exit need_cmd download get_latest_version detect_os detect_arch detect_libc detect_bash_version_parts is_bash_version_4_4_or_later is_system_bash_pre_4_4 find_homebrew_bash verify_bash_environment verify_sha256 backup_bashrc migrate_flyline_bashrc bashrc_has_hikou_loader bashrc_has_hikou_block shell_quote upsert_hikou_block cleanup_hikou_install is_sourced is_interactive main 2>/dev/null || true
        unset REPO INSTALL_DIR BASHRC BASHRC_BACKUP OS ARCH TARGET LIB_NAME VERSION LIB_PATH ENABLE_CMD TMP_DIR _HIKOU_IS_SOURCED _HIKOU_SAVED_OPTS _HIKOU_SAVED_TRAP 2>/dev/null || true
    fi
}

say() { printf '\033[1;34m==> \033[0m%s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
err_no_exit() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; }
err() {
    printf '\033[1;31merror:\033[0m %s\n' "$*" >&2
    cleanup_hikou_install
    if is_sourced; then
        return 1 2>/dev/null || exit 1
    else
        exit 1
    fi
}

need_cmd() {
    command -v "$1" >/dev/null 2>&1 || err "Required command not found: $1"
}

download() {
    url="$1"
    dest="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -sSfL -o "$dest" "$url"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$dest" "$url"
    else
        err "Neither curl nor wget is available. Please install one and retry."
    fi
}

get_latest_version() {
    url="https://github.com/${REPO}/releases/latest"
    if command -v curl >/dev/null 2>&1; then
        final_url="$(curl -sSfIL -o /dev/null -w '%{url_effective}' "$url" 2>/dev/null || true)"
    elif command -v wget >/dev/null 2>&1; then
        final_url="$(wget --max-redirect=0 --server-response -O /dev/null "$url" 2>&1 | grep -i 'location:' | head -1 || true)"
    else
        err "Neither curl nor wget is available. Please install one and retry."
    fi
    version="$(printf '%s' "$final_url" | sed 's|.*/||' | cut -d' ' -f1 | tr -d '\r\n')"
    [ -n "$version" ] || err "Could not determine latest version from GitHub Release redirect."
    echo "$version"
}

# ---------------------------------------------------------------------------
# Platform & Environment detection
# ---------------------------------------------------------------------------

detect_os() {
    if [ -n "${TERMUX_VERSION:-}" ] || [ -d "/data/data/com.termux" ] || (uname -o 2>/dev/null | grep -qi android) || (uname -a 2>/dev/null | grep -qi android); then
        echo "android"
        return
    fi
    os="$(uname -s)"
    case "$os" in
        Linux) echo "linux" ;;
        Darwin) echo "darwin" ;;
        FreeBSD) echo "freebsd" ;;
        *) err "Unsupported OS: $os" ;;
    esac
}

detect_arch() {
    arch="$(uname -m)"
    case "$arch" in
        x86_64 | amd64) echo "x86_64" ;;
        aarch64 | arm64) echo "aarch64" ;;
        armv7* | armhf) echo "armv7" ;;
        i386 | i486 | i586 | i686) echo "i686" ;;
        riscv64) echo "riscv64gc" ;;
        ppc64le | powerpc64le) echo "powerpc64le" ;;
        *) err "Unsupported architecture: $arch" ;;
    esac
}

detect_libc() {
    # 1. Inspect the interpreter of the running shell executable — most reliable.
    shell_exe="/proc/$$/exe"
    if [ ! -e "$shell_exe" ]; then
        shell_exe="$(command -v sh || true)"
    fi
    if [ -n "$shell_exe" ] && command -v readelf >/dev/null 2>&1; then
        interp="$(readelf -l "$shell_exe" 2>/dev/null | grep 'interpreter' | grep -o '\[.*\]' | tr -d '[]')" || true
        case "$interp" in
            *musl*) echo "musl"; return ;;
            *) echo "gnu"; return ;;
        esac
    fi

    # 2. Ask ldd directly — musl's ldd prints "musl libc" on --version.
    if ldd --version 2>&1 | grep -qi musl; then
        echo "musl"
        return
    fi

    # 3. Look for the musl dynamic linker on disk.
    if ls /lib/ld-musl-* >/dev/null 2>&1; then
        echo "musl"
        return
    fi

    # 4. Fall back to GNU libc.
    echo "gnu"
}

# Detect the version of the active/system bash as "major minor" integers.
detect_bash_version_parts() {
    if [ -n "${BASH_VERSINFO:-}" ]; then
        echo "${BASH_VERSINFO[0]} ${BASH_VERSINFO[1]}"
        return
    fi
    bash_bin="$(command -v bash 2>/dev/null || true)"
    [ -n "$bash_bin" ] || { echo "0 0"; return; }
    "$bash_bin" -c 'echo "${BASH_VERSINFO[0]} ${BASH_VERSINFO[1]}"' 2>/dev/null || echo "0 0"
}

# Returns 0 (true) if the given major.minor version is >= 4.4, 1 (false) otherwise.
is_bash_version_4_4_or_later() {
    major="$1"; minor="$2"
    [ "${major:-0}" -gt 4 ] || { [ "${major:-0}" -eq 4 ] && [ "${minor:-0}" -ge 4 ]; }
}

# Returns 0 (true) if the system bash is older than 4.4, 1 (false) otherwise.
is_system_bash_pre_4_4() {
    version_str="$(detect_bash_version_parts)"
    major="${version_str%% *}"
    minor="${version_str##* }"
    ! is_bash_version_4_4_or_later "$major" "$minor"
}

# Returns the path to a Homebrew-installed bash >= 4.4, or an empty string.
find_homebrew_bash() {
    for candidate in "/opt/homebrew/bin/bash" "/usr/local/bin/bash"; do
        if [ -x "$candidate" ]; then
            v="$("$candidate" -c 'echo "${BASH_VERSINFO[0]} ${BASH_VERSINFO[1]}"' 2>/dev/null || echo "0 0")"
            major="${v%% *}"; minor="${v##* }"
            if is_bash_version_4_4_or_later "$major" "$minor"; then
                echo "$candidate"
                return
            fi
        fi
    done
    echo ""
}

verify_bash_environment() {
    # 1. Ensure running inside Bash
    if [ -z "${BASH_VERSION:-}" ]; then
        err_no_exit "The hikou installer must be run from Bash."
        err "Please run the installer using Bash."
    fi

    # 2. Check required dependencies
    need_cmd tar
    if ! command -v curl >/dev/null 2>&1 && ! command -v wget >/dev/null 2>&1; then
        err "Neither curl nor wget is available. Please install one and retry."
    fi
}

# ---------------------------------------------------------------------------
# Helpers for portability
# ---------------------------------------------------------------------------

verify_sha256() {
    sha256_file="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum -c "$sha256_file"
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 -c "$sha256_file"
    else
        err "No checksum tool found (sha256sum or shasum). Cannot verify download."
    fi
}

backup_bashrc() {
    [ -f "$BASHRC" ] || return 0
    if [ -z "${BASHRC_BACKUP:-}" ]; then
        BASHRC_BACKUP="${BASHRC}.hikou-backup-$(date +%Y%m%d-%H%M%S)"
        cp "$BASHRC" "$BASHRC_BACKUP" || err "Failed to back up ${BASHRC}."
        say "Backed up ${BASHRC} to ${BASHRC_BACKUP}"
    fi
}

migrate_flyline_bashrc() {
    [ "${HIKOU_MIGRATE_FLYLINE:-1}" != "0" ] || return 0
    [ -f "$BASHRC" ] || return 0

    if ! grep -Eq '(^|[[:space:];|&])flyline([[:space:];|&]|$)|libflyline|FLYLINE_' "$BASHRC"; then
        return 0
    fi

    say "Detected Flyline configuration in ${BASHRC}; migrating it to Hikou..."
    backup_bashrc

    migrated_bashrc="${TMP_DIR}/bashrc.migrated"
    sed \
        -e 's/FLYLINE/HIKOU/g' \
        -e 's/Flyline/Hikou/g' \
        -e 's/flyline/hikou/g' \
        "$BASHRC" > "$migrated_bashrc"
    cat "$migrated_bashrc" > "$BASHRC"
    say "Migrated Flyline references in ${BASHRC}."

    old_data_dir="${HOME}/.local/share/flyline"
    new_data_dir="${HOME}/.local/share/hikou"
    if [ -d "$old_data_dir" ] && [ ! -e "$new_data_dir" ]; then
        mkdir -p "$(dirname "$new_data_dir")"
        cp -R "$old_data_dir" "$new_data_dir" \
            && say "Copied Flyline data to ${new_data_dir}." \
            || warn "Failed to copy Flyline data to ${new_data_dir}."
    elif [ -d "$old_data_dir" ] && [ -e "$new_data_dir" ]; then
        warn "Both ${old_data_dir} and ${new_data_dir} exist; leaving data unchanged."
    fi
}

bashrc_has_hikou_loader() {
    [ -f "$BASHRC" ] \
        && grep -Eq '(^|[;&|[:space:]])enable[[:space:]].*(libhikou|[[:space:]]hikou([[:space:]]|$))' "$BASHRC"
}

bashrc_has_hikou_block() {
    [ -f "$BASHRC" ] && grep -qF '# >>> hikou >>>' "$BASHRC"
}

shell_quote() {
    printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\''/g")"
}

upsert_hikou_block() {
    touch "$BASHRC" || err "Failed to create or update ${BASHRC}."
    backup_bashrc

    block_file="${TMP_DIR}/hikou-block"
    quoted_lib_path="$(shell_quote "$LIB_PATH")"
    cat > "$block_file" <<EOF
# >>> hikou >>>
# Managed by hikou. Edit ~/.bashrc outside this block, or remove the block to disable hikou.
if [[ \$- == *i* ]] && [[ -z "\${HIKOU_DISABLE:-}" ]]; then
    enable hikou 2>/dev/null || enable -f ${quoted_lib_path} hikou
fi
# <<< hikou <<<
EOF

    updated_bashrc="${TMP_DIR}/bashrc.with-hikou"
    awk -v block_file="$block_file" '
        BEGIN {
            while ((getline block_line < block_file) > 0) {
                block = block block_line "\n"
            }
            close(block_file)
        }
        /^# >>> hikou >>>$/ {
            if (!inserted) {
                printf "%s", block
                inserted = 1
            }
            in_hikou_block = 1
            next
        }
        /^# <<< hikou <<<$/ {
            if (in_hikou_block) {
                in_hikou_block = 0
            }
            next
        }
        {
            if (!in_hikou_block) {
                print
            }
        }
        END {
            if (!inserted) {
                if (NR > 0) {
                    print ""
                }
                printf "%s", block
            }
        }
    ' "$BASHRC" > "$updated_bashrc"
    cat "$updated_bashrc" > "$BASHRC"
}

# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

main() {
    verify_bash_environment

    OS="$(detect_os)"
    ARCH="$(detect_arch)"

    if is_system_bash_pre_4_4; then
        use_bash_pre_4_4=true
    else
        use_bash_pre_4_4=false
    fi

    if [ "$OS" = "darwin" ]; then
        TARGET="${ARCH}-apple-darwin"
        LIB_NAME="libhikou.dylib"

        # Hikou can run on the 3.2.57 version of Bash.
        # However, the Bash binary on macOS is often compiled without linkable symbols required to load the Hikou plugin.
        if $use_bash_pre_4_4; then
            BREW_BASH="$(find_homebrew_bash)"
            if [ -n "$BREW_BASH" ]; then
                warn "Your system Bash is older than 4.4. This version won't have been compiled with custom plugin support."
                warn "Ensure that you use $BREW_BASH for hikou."
                use_bash_pre_4_4=false
            else
                err_no_exit "Your system Bash is older than 4.4 and lacks custom loadable plugin support."
                err_no_exit "To use hikou on macOS, please install a modern Bash using Homebrew:"
                err_no_exit "    brew install bash"
                err "Then re-run the installer using Homebrew Bash."
            fi
        fi
    elif [ "$OS" = "freebsd" ]; then
        if [ "$ARCH" != "x86_64" ]; then
            err "Unsupported FreeBSD architecture: $ARCH. Only x86_64 is supported."
        fi
        TARGET="x86_64-unknown-freebsd"
        LIB_NAME="libhikou.so"
    elif [ "$OS" = "android" ]; then
        case "$ARCH" in
            aarch64)
                TARGET="aarch64-linux-android"
                ;;
            x86_64)
                TARGET="x86_64-linux-android"
                ;;
            armv7)
                TARGET="armv7-linux-androideabi"
                ;;
            i686)
                TARGET="i686-linux-android"
                ;;
            *)
                err "Unsupported Android architecture: $ARCH"
                ;;
        esac
        LIB_NAME="libhikou.so"
    else
        LIBC="$(detect_libc)"
        case "$ARCH" in
            armv7)
                if [ "$LIBC" = "gnu" ]; then
                    TARGET="armv7-unknown-linux-gnueabihf"
                else
                    err "Unsupported libc ($LIBC) for armv7. Only gnu (gnueabihf) is supported."
                fi
                ;;
            *)
                TARGET="${ARCH}-unknown-linux-${LIBC}"
                ;;
        esac
        LIB_NAME="libhikou.so"
    fi

    say "Detected target: ${TARGET}"

    if [ -n "${HIKOU_INSTALL_VERSION:-}" ]; then
        say "Using specified release version: ${HIKOU_INSTALL_VERSION}"
        VERSION="${HIKOU_INSTALL_VERSION}"
    else
        say "Fetching latest release information..."
        VERSION="$(get_latest_version)"
        say "Latest version: ${VERSION}"
    fi

    ARCHIVE_STEM="libhikou-${VERSION}-${TARGET}"

    if $use_bash_pre_4_4; then
        say "Detected Bash < 4.4, using pre-bash-4.4 build..."
        ARCHIVE="${ARCHIVE_STEM}_pre_bash_4_4.tar.gz"
        ARCHIVE_SHA256="${ARCHIVE}.sha256"
    else
        ARCHIVE="${ARCHIVE_STEM}.tar.gz"
        ARCHIVE_SHA256="${ARCHIVE}.sha256"
    fi

    DOWNLOAD_URL="https://github.com/${REPO}/releases/download/${VERSION}/${ARCHIVE}"
    SHA256_URL="https://github.com/${REPO}/releases/download/${VERSION}/${ARCHIVE_SHA256}"

    TMP_DIR="$(mktemp -d)"
    if ! is_sourced; then
        # shellcheck disable=SC2064
        trap "rm -rf '$TMP_DIR'" EXIT
    fi

    say "Downloading ${ARCHIVE} from
    ${DOWNLOAD_URL}..."
    download "$DOWNLOAD_URL" "${TMP_DIR}/${ARCHIVE}"

    if [ -n "$SHA256_URL" ]; then
        say "Downloading checksum from ${SHA256_URL}..."
        download "$SHA256_URL" "${TMP_DIR}/${ARCHIVE_SHA256}"

        say "Verifying checksum..."
        # Run from TMP_DIR so the relative path in the checksum file resolves.
        (cd "$TMP_DIR" && verify_sha256 "$ARCHIVE_SHA256") \
            || err "Checksum verification failed for ${ARCHIVE}."
    fi

    mkdir -p "$INSTALL_DIR"

    tar xzf "${TMP_DIR}/${ARCHIVE}" -C "$INSTALL_DIR"

    VERSION_NO_V="${VERSION#v}"
    LIB_VERSIONED="${LIB_NAME}.${VERSION_NO_V}"

    if [ -f "${INSTALL_DIR}/${LIB_VERSIONED}" ]; then
        say "Creating symlink ${LIB_NAME} -> ${LIB_VERSIONED}..."
        rm -f "${INSTALL_DIR}/${LIB_NAME}"
        (cd "$INSTALL_DIR" && ln -s "$LIB_VERSIONED" "$LIB_NAME")
    else
        if [ -f "${INSTALL_DIR}/${LIB_NAME}" ]; then
            warn "Expected to find versioned library ${LIB_VERSIONED}, but found ${LIB_NAME} instead."
        else
            err "Failed to find the installed library file in ${INSTALL_DIR}."
        fi
    fi

    LIB_PATH="${INSTALL_DIR}/${LIB_NAME}"
    say "Installed: ${LIB_PATH}"

    # Verify that the library can be loaded by the Bash running this installer before updating ~/.bashrc
    test_bash="${BASH:-}"
    if [ "$OS" = "darwin" ] && [ -n "${BREW_BASH:-}" ]; then
        test_bash="$BREW_BASH"
    fi
    if [ -n "$test_bash" ] && [ -x "$test_bash" ]; then
        load_test="$("$test_bash" -c "enable -f '$LIB_PATH' hikou" 2>&1 || true)"
        if echo "$load_test" | grep -Eq "cannot open shared object|dlopen"; then
            warn "Failed to load ${LIB_PATH} with the current Bash."
            warn "Skipping automatic modification of ${BASHRC}."
            warn "You can try loading it manually with:"
            warn "    enable hikou 2>/dev/null || enable -f \"${LIB_PATH}\" hikou"
            cleanup_hikou_install
            return 0
        fi
    fi

    migrate_flyline_bashrc

    if bashrc_has_hikou_block; then
        upsert_hikou_block
        say "Updated the managed hikou block in ${BASHRC}"
    elif bashrc_has_hikou_loader; then
        say "Found an existing hikou loader in ${BASHRC}; leaving it unchanged."
    else
        upsert_hikou_block
        say "Added hikou to ${BASHRC}"
    fi

    # On macOS, login shells read ~/.bash_profile (not ~/.bashrc).
    # Warn the user if ~/.bash_profile does not appear to source ~/.bashrc.
    if [ "$OS" = "darwin" ]; then
        BASH_PROFILE="${HOME}/.bash_profile"
        if [ -f "$BASH_PROFILE" ]; then
            if ! grep -qE '(source|\.)[[:space:]]+(~|\$\{?HOME\}?)/\.bashrc([[:space:]]|$)' "$BASH_PROFILE"; then
                warn "Your ${BASH_PROFILE} does not appear to source ~/.bashrc."
                warn "On macOS, login shells read ~/.bash_profile, so hikou may not load in new terminals."
                warn "Consider adding the following to ${BASH_PROFILE}:"
                warn '    if [ -f ~/.bashrc ]; then . ~/.bashrc; fi'
            fi
        else
            warn "${BASH_PROFILE} does not exist."
            warn "On macOS, login shells read ~/.bash_profile, so hikou may not load in new terminals."
            warn "Consider creating ${BASH_PROFILE} with the following content:"
            warn '    if [ -f ~/.bashrc ]; then . ~/.bashrc; fi'
        fi
    fi

    say ""
    if [ -n "${HIKOU_VERSION:-${FLYLINE_VERSION:-}}" ]; then
        if [ -n "${FLYLINE_VERSION:-}" ] && [ -z "${HIKOU_VERSION:-}" ]; then
            say "Migrating from Flyline ${FLYLINE_VERSION} to Hikou ${VERSION}."
            if is_sourced && is_interactive; then
                say "Activating hikou in your current shell session..."
                enable -d flyline 2>/dev/null || true
                enable hikou 2>/dev/null || enable -f "${LIB_PATH}" hikou
                say "Hikou is now active!"
            else
                say "To activate the migration, open a new shell."
            fi
        else
            say "Upgrade from ${HIKOU_VERSION} -> ${VERSION}, run \`hikou changelog\` to see what's changed."
            say "To activate the upgrade, open a new shell."
        fi
        if [ -n "${HIKOU_LOAD_DIR:-${FLYLINE_LOAD_DIR:-}}" ]; then
            resolved_load_dir="$(expand_path "${HIKOU_LOAD_DIR:-${FLYLINE_LOAD_DIR:-}}")"
            if [ "$resolved_load_dir" != "$INSTALL_DIR" ]; then
                warn "The upgrade installation directory ($INSTALL_DIR) is different from the currently running load directory ($resolved_load_dir)."
                warn "Please make sure to update your ~/.bashrc or other startup scripts to point to the new libhikou."
            fi
        fi
    else
        say "Installation complete!"
        if is_sourced && is_interactive; then
            say "Activating hikou in your current shell session..."
            enable -d flyline 2>/dev/null || true
            enable hikou 2>/dev/null || enable -f "${LIB_PATH}" hikou
            say "Hikou is now active!"
        else
            say '    To activate in the current shell:'
            say "        enable hikou 2>/dev/null || enable -f \"${LIB_PATH}\" hikou"
            say '    Or open a new terminal and run the tutorial:'
            say "        hikou run-tutorial"
        fi
    fi

    # Detect if ble.sh is running
    if [ -n "${BLE_SESSION_ID:-}" ] || [ -n "${_ble_version:-}" ]; then
        say ""
        warn "ble.sh (Bash Line Editor) is detected."
        warn "Please turn it off/disable it before starting hikou to avoid conflicts."
    fi

    cleanup_hikou_install
}

main "$@"
