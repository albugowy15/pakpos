#!/bin/sh

set -eu

repository="albugowy15/pakpos"
asset="pakpos-linux-x86_64.tar.gz"
version="${PAKPOS_VERSION:-latest}"
install_dir_arg=""
data_home_arg=""
quiet=0
no_color=0
version_from_arg=0

# --- Terminal capabilities (color, Unicode, progress bar) -------------------

use_color=0
use_unicode=0
show_progress=0

init_terminal() {
    if [ "$quiet" -eq 1 ]; then
        use_color=0
        show_progress=0
    else
        if [ "$no_color" -eq 0 ] \
            && [ -z "${NO_COLOR:-}" ] \
            && [ "${TERM:-}" != "dumb" ]; then
            if [ -n "${FORCE_COLOR:-}" ] && [ "${FORCE_COLOR:-}" != "0" ]; then
                use_color=1
            elif [ -n "${CLICOLOR_FORCE:-}" ] && [ "${CLICOLOR_FORCE:-}" != "0" ]; then
                use_color=1
            elif [ -t 1 ]; then
                use_color=1
            fi
        fi

        if [ -t 2 ] && [ "${TERM:-}" != "dumb" ]; then
            show_progress=1
        fi
    fi

    case "${LC_ALL:-${LC_CTYPE:-${LANG:-}}}" in
        *[Uu][Tt][Ff]-8* | *[Uu][Tt][Ff]8*) use_unicode=1 ;;
        *) use_unicode=0 ;;
    esac

    if [ "$use_color" -eq 1 ]; then
        _esc=$(printf '\033')
        C_RESET="${_esc}[0m"
        C_BOLD="${_esc}[1m"
        C_DIM="${_esc}[2m"
        C_RED="${_esc}[31m"
        C_GREEN="${_esc}[32m"
        C_YELLOW="${_esc}[33m"
        C_BLUE="${_esc}[34m"
        C_CYAN="${_esc}[36m"
    else
        C_RESET=""
        C_BOLD=""
        C_DIM=""
        C_RED=""
        C_GREEN=""
        C_YELLOW=""
        C_BLUE=""
        C_CYAN=""
    fi

    if [ "$use_unicode" -eq 1 ]; then
        SYM_OK="✓"
        SYM_ARROW="▸"
        SYM_WARN="!"
        SYM_ERR="✗"
        SYM_ELLIPSIS="…"
    else
        SYM_OK="[ok]"
        SYM_ARROW="->"
        SYM_WARN="[warn]"
        SYM_ERR="[err]"
        SYM_ELLIPSIS="..."
    fi
}

# --- Output helpers ---------------------------------------------------------

log_line() {
    [ "$quiet" -eq 1 ] && return 0
    printf '%s\n' "$*"
}

log_blank() {
    [ "$quiet" -eq 1 ] && return 0
    printf '\n'
}

log_kv() {
    [ "$quiet" -eq 1 ] && return 0
    printf '  %s%-12s%s %s\n' "$C_DIM" "$1" "$C_RESET" "$2"
}

log_step() {
    [ "$quiet" -eq 1 ] && return 0
    printf '\n  %s[%s/%s]%s %s%s%s\n' \
        "$C_BOLD$C_BLUE" "$1" "$2" "$C_RESET" \
        "$C_BOLD" "$3" "$C_RESET"
}

log_info() {
    [ "$quiet" -eq 1 ] && return 0
    printf '    %s%s%s %s\n' "$C_CYAN" "$SYM_ARROW" "$C_RESET" "$*"
}

log_ok() {
    [ "$quiet" -eq 1 ] && return 0
    printf '    %s%s%s %s\n' "$C_GREEN" "$SYM_OK" "$C_RESET" "$*"
}

log_ok_kv() {
    [ "$quiet" -eq 1 ] && return 0
    printf '    %s%s%s %s%-11s%s %s\n' \
        "$C_GREEN" "$SYM_OK" "$C_RESET" \
        "$C_DIM" "$1" "$C_RESET" "$2"
}

log_warn() {
    [ "$quiet" -eq 1 ] && return 0
    printf '  %s%s%s %s\n' "$C_BOLD$C_YELLOW" "$SYM_WARN" "$C_RESET" "$*"
}

fail() {
    printf '%s' "$C_RESET" >&2
    printf '\n  %s%s Error:%s %s\n' "$C_BOLD$C_RED" "$SYM_ERR" "$C_RESET" "$1" >&2
    if [ "${2:-}" != "" ]; then
        printf '    %s%s%s\n' "$C_DIM" "$2" "$C_RESET" >&2
    fi
    exit 1
}

format_bytes() {
    _bytes="$1"
    if [ "$_bytes" -ge 1048576 ]; then
        _whole=$((_bytes / 1048576))
        _frac=$(((_bytes % 1048576) * 10 / 1048576))
        printf '%s.%s MiB' "$_whole" "$_frac"
    elif [ "$_bytes" -ge 1024 ]; then
        _whole=$((_bytes / 1024))
        _frac=$(((_bytes % 1024) * 10 / 1024))
        printf '%s.%s KiB' "$_whole" "$_frac"
    else
        printf '%s B' "$_bytes"
    fi
}

print_usage() {
    init_terminal
    printf '%sPakpos Installer%s %s— Native Linux Wayland HTTP client%s\n\n' \
        "$C_BOLD$C_CYAN" "$C_RESET" "$C_DIM" "$C_RESET"
    printf '%sUSAGE%s\n' "$C_BOLD" "$C_RESET"
    printf '  install.sh [OPTIONS] [VERSION]\n\n'
    printf '%sARGUMENTS%s\n' "$C_BOLD" "$C_RESET"
    printf '  %sVERSION%s              Release tag to install (default: latest; e.g. v0.4.3)\n\n' \
        "$C_BOLD" "$C_RESET"
    printf '%sOPTIONS%s\n' "$C_BOLD" "$C_RESET"
    printf '  %s--version <VER>%s      Version or tag to install (e.g. v0.4.3 or 0.4.3)\n' "$C_BOLD" "$C_RESET"
    printf '  %s--install-dir <DIR>%s  Directory for the pakpos binary\n' "$C_BOLD" "$C_RESET"
    printf '  %s--data-home <DIR>%s    Directory for desktop launcher & icon\n' "$C_BOLD" "$C_RESET"
    printf '  %s--no-color%s           Disable colored output\n' "$C_BOLD" "$C_RESET"
    printf '  %s-q, --quiet%s          Suppress progress and informational output\n' "$C_BOLD" "$C_RESET"
    printf '  %s-h, --help%s           Show this help message and exit\n\n' "$C_BOLD" "$C_RESET"
    printf '%sENVIRONMENT%s\n' "$C_BOLD" "$C_RESET"
    printf '  %sPAKPOS_VERSION%s       Default release tag (overridden by argument)\n' "$C_BOLD" "$C_RESET"
    printf '  %sPAKPOS_INSTALL_DIR%s   Default binary directory (fallback: $XDG_BIN_HOME or ~/.local/bin)\n' "$C_BOLD" "$C_RESET"
    printf '  %sPAKPOS_DATA_HOME%s     Default data directory (fallback: $XDG_DATA_HOME or ~/.local/share)\n' "$C_BOLD" "$C_RESET"
    printf '  %sNO_COLOR%s             Disable ANSI colors when set\n\n' "$C_BOLD" "$C_RESET"
    printf '%sEXAMPLES%s\n' "$C_BOLD" "$C_RESET"
    printf '  %s# Install the latest stable release%s\n' "$C_DIM" "$C_RESET"
    printf '  curl --proto '\''=https'\'' --tlsv1.2 -sSf \\\n'
    printf '    https://raw.githubusercontent.com/%s/main/install.sh | sh\n\n' "$repository"
    printf '  %s# Install a specific version%s\n' "$C_DIM" "$C_RESET"
    printf '  curl --proto '\''=https'\'' --tlsv1.2 -sSf \\\n'
    printf '    https://raw.githubusercontent.com/%s/main/install.sh | sh -s -- v0.4.3\n' "$repository"
}

# --- Argument parsing -------------------------------------------------------

while [ "$#" -gt 0 ]; do
    case "$1" in
        -h | --help)
            print_usage
            exit 0
            ;;
        -q | --quiet)
            quiet=1
            ;;
        --no-color)
            no_color=1
            ;;
        --version)
            [ "$#" -ge 2 ] || { init_terminal; fail "missing value for --version"; }
            version="$2"
            version_from_arg=1
            shift
            ;;
        --version=*)
            version="${1#*=}"
            version_from_arg=1
            ;;
        --install-dir)
            [ "$#" -ge 2 ] || { init_terminal; fail "missing value for --install-dir"; }
            install_dir_arg="$2"
            shift
            ;;
        --install-dir=*)
            install_dir_arg="${1#*=}"
            ;;
        --data-home)
            [ "$#" -ge 2 ] || { init_terminal; fail "missing value for --data-home"; }
            data_home_arg="$2"
            shift
            ;;
        --data-home=*)
            data_home_arg="${1#*=}"
            ;;
        --)
            shift
            if [ "$#" -gt 0 ]; then
                if [ "$version_from_arg" -eq 1 ] || [ "$#" -gt 1 ]; then
                    init_terminal
                    fail "unexpected extra arguments" "Run with --help for usage."
                fi
                version="$1"
                version_from_arg=1
            fi
            break
            ;;
        -*)
            init_terminal
            fail "unknown option '$1'" "Run with --help for usage."
            ;;
        *)
            if [ "$version_from_arg" -eq 1 ]; then
                init_terminal
                fail "unexpected argument '$1'" "Only one version argument may be supplied."
            fi
            version="$1"
            version_from_arg=1
            ;;
    esac
    shift
done

init_terminal

# --- Platform, version, and path validation ---------------------------------

os_name=$(uname -s)
arch_name=$(uname -m)

case "$os_name" in
    Linux) ;;
    *) fail "only Linux is currently supported (detected: ${os_name})" ;;
esac

case "$arch_name" in
    x86_64 | amd64) ;;
    *) fail "only x86_64 is currently supported (detected: ${arch_name})" ;;
esac

require_command() {
    command -v "$1" >/dev/null 2>&1 || fail \
        "required command not found: $1" \
        "Install '$1' using your distribution's package manager and try again."
}

if [ "$version" = "latest" ]; then
    release_url="https://github.com/${repository}/releases/latest/download"
else
    if ! printf '%s\n' "$version" | grep -Eq '^v?[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$'; then
        fail \
            "invalid version '${version}'" \
            "Expected 'latest', 'vX.Y.Z', or 'X.Y.Z' (for example: v0.4.3)."
    fi
    case "$version" in
        v*) ;;
        *) version="v${version}" ;;
    esac
    release_url="https://github.com/${repository}/releases/download/${version}"
fi

if [ -n "$install_dir_arg" ]; then
    install_dir="$install_dir_arg"
elif [ -n "${PAKPOS_INSTALL_DIR:-}" ]; then
    install_dir="$PAKPOS_INSTALL_DIR"
elif [ -n "${XDG_BIN_HOME:-}" ]; then
    install_dir="$XDG_BIN_HOME"
elif [ -n "${HOME:-}" ]; then
    install_dir="$HOME/.local/bin"
else
    fail "HOME is not set" "Provide --install-dir or set PAKPOS_INSTALL_DIR."
fi

if [ -n "$data_home_arg" ]; then
    data_home="$data_home_arg"
elif [ -n "${PAKPOS_DATA_HOME:-}" ]; then
    data_home="$PAKPOS_DATA_HOME"
elif [ -n "${XDG_DATA_HOME:-}" ]; then
    data_home="$XDG_DATA_HOME"
elif [ -n "${HOME:-}" ]; then
    data_home="$HOME/.local/share"
else
    fail "HOME is not set" "Provide --data-home or set PAKPOS_DATA_HOME."
fi

applications_dir="${data_home}/applications"
icons_dir="${data_home}/icons/hicolor/scalable/apps"

# --- Cleanup & signal handling ----------------------------------------------

temporary_dir=""
staged_binary=""
staged_desktop=""
staged_icon=""

cleanup() {
    if [ "$use_color" -eq 1 ]; then
        printf '%s' "$C_RESET" >&2
    fi
    if [ -n "$staged_binary" ] && [ -e "$staged_binary" ]; then
        rm -f -- "$staged_binary"
    fi
    if [ -n "$staged_desktop" ] && [ -e "$staged_desktop" ]; then
        rm -f -- "$staged_desktop"
    fi
    if [ -n "$staged_icon" ] && [ -e "$staged_icon" ]; then
        rm -f -- "$staged_icon"
    fi
    if [ -n "$temporary_dir" ] && [ -d "$temporary_dir" ]; then
        rm -rf -- "$temporary_dir"
    fi
}

on_interrupt() {
    trap - EXIT
    cleanup
    printf '\n  %s%s Cancelled.%s Installation aborted by user.\n' \
        "$C_BOLD$C_YELLOW" "$SYM_WARN" "$C_RESET" >&2
    exit 130
}

trap cleanup EXIT
trap on_interrupt HUP INT TERM

# --- Banner -----------------------------------------------------------------

log_blank
if [ "$quiet" -eq 0 ]; then
    printf '  %sPakpos Installer%s  %sNative Linux Wayland HTTP client%s\n' \
        "$C_BOLD$C_CYAN" "$C_RESET" "$C_DIM" "$C_RESET"
fi
log_blank
log_kv "Platform" "Linux (${arch_name})"
log_kv "Version" "${version}"
log_kv "Install dir" "${install_dir}"
log_kv "Data dir" "${data_home}"

# --- Step 1: Environment check ----------------------------------------------

log_step 1 4 "Checking environment"

for _cmd in curl chmod grep install mktemp mv rm sha256sum sed tar uname; do
    require_command "$_cmd"
done

existing_install=0
if [ -x "${install_dir}/pakpos" ]; then
    existing_install=1
fi

if [ "$existing_install" -eq 1 ]; then
    log_ok "Environment ready ${C_DIM}(updating existing installation)${C_RESET}"
else
    log_ok "Environment ready"
fi

# --- Step 2: Download release & checksum ------------------------------------

log_step 2 4 "Downloading release"

temporary_dir=$(mktemp -d)
resolved_version="$version"
checksum_url="${release_url}/${asset}.sha256"

log_info "Fetching checksum metadata${SYM_ELLIPSIS}"

if ! effective_url=$(curl --proto '=https' --tlsv1.2 --fail --location --silent --show-error \
    --write-out '%{url_effective}' \
    "$checksum_url" \
    --output "${temporary_dir}/${asset}.sha256"); then
    fail \
        "failed to download release checksum from ${checksum_url}" \
        "Verify your network connection and confirm the release exists at https://github.com/${repository}/releases"
fi

if [ "$version" = "latest" ]; then
    resolved_tag=$(printf '%s\n' "$effective_url" | sed -n 's|.*/releases/download/\([^/]*\)/.*|\1|p')
    if [ -n "$resolved_tag" ] \
        && printf '%s\n' "$resolved_tag" | grep -Eq '^v?[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$'; then
        resolved_version="$resolved_tag"
        release_url="https://github.com/${repository}/releases/download/${resolved_version}"
        log_ok "Resolved latest release: ${C_BOLD}${resolved_version}${C_RESET}"
    fi
fi

archive_url="${release_url}/${asset}"
log_info "Downloading ${C_BOLD}${asset}${C_RESET} (${resolved_version})${SYM_ELLIPSIS}"

if [ "$show_progress" -eq 1 ]; then
    printf '%s' "$C_CYAN" >&2
    if ! curl --proto '=https' --tlsv1.2 --fail --location --progress-bar \
        "$archive_url" \
        --output "${temporary_dir}/${asset}"; then
        printf '%s' "$C_RESET" >&2
        fail \
            "failed to download ${asset} from ${archive_url}" \
            "Verify your network connection and confirm ${resolved_version} is available."
    fi
    printf '%s' "$C_RESET" >&2
else
    if ! curl --proto '=https' --tlsv1.2 --fail --location --silent --show-error \
        "$archive_url" \
        --output "${temporary_dir}/${asset}"; then
        fail \
            "failed to download ${asset} from ${archive_url}" \
            "Verify your network connection and confirm ${resolved_version} is available."
    fi
fi

size_label=""
if command -v wc >/dev/null 2>&1; then
    archive_bytes=$(wc -c < "${temporary_dir}/${asset}")
    archive_bytes=$((archive_bytes + 0))
    size_label=" ${C_DIM}($(format_bytes "$archive_bytes"))${C_RESET}"
fi
log_ok "Downloaded ${asset}${size_label}"

# --- Step 3: Verify SHA-256 & extract ---------------------------------------

log_step 3 4 "Verifying integrity & extracting"

if ! checksum_output=$( (cd "$temporary_dir" && sha256sum --check "${asset}.sha256") 2>&1 ); then
    fail \
        "SHA-256 checksum verification failed for ${asset}" \
        "$checksum_output"
fi

short_sha=$(sed -n '1s/^\([0-9a-fA-F]\{12\}\).*/\1/p' "${temporary_dir}/${asset}.sha256")
if [ -n "$short_sha" ]; then
    log_ok "SHA-256 verified ${C_DIM}(${short_sha}${SYM_ELLIPSIS})${C_RESET}"
else
    log_ok "SHA-256 verified"
fi

if ! tar_output=$( (cd "$temporary_dir" && tar -xzf "$asset") 2>&1 ); then
    fail "failed to extract ${asset}" "$tar_output"
fi

[ -f "${temporary_dir}/pakpos" ] || fail "release archive does not contain pakpos"
log_ok "Extracted release archive"

# --- Step 4: Install binary & desktop files ---------------------------------

log_step 4 4 "Installing Pakpos"

install -d "$install_dir"
case "$install_dir" in
    /*) ;;
    *) install_dir=$(CDPATH= cd "./${install_dir}" && pwd -P) ;;
esac

staged_binary="${install_dir}/.pakpos.install.$$"
install -m 0755 "${temporary_dir}/pakpos" "$staged_binary"
mv -f -- "$staged_binary" "${install_dir}/pakpos"
staged_binary=""
log_ok_kv "Executable" "${install_dir}/pakpos"

desktop_source="${temporary_dir}/share/applications/com.bughowi.Pakpos.desktop"
icon_source="${temporary_dir}/share/icons/hicolor/scalable/apps/com.bughowi.Pakpos.svg"
used_fallback_desktop=0

# Releases older than the desktop integration contain only the executable. Keep
# those versions installable and give them a launcher with the system's generic
# development icon.
if [ ! -f "$desktop_source" ]; then
    used_fallback_desktop=1
    desktop_source="${temporary_dir}/com.bughowi.Pakpos.desktop"
    printf '%s\n' \
        '[Desktop Entry]' \
        'Type=Application' \
        'Name=Pakpos' \
        'GenericName=HTTP Client' \
        'Comment=Test HTTP APIs with a native desktop client' \
        'Exec=pakpos' \
        'Icon=applications-development' \
        'Terminal=false' \
        'Categories=Development;' \
        'Keywords=HTTP;HTTPS;API;REST;cURL;' \
        'StartupNotify=true' > "$desktop_source"
fi

install -d "$applications_dir"

# Desktop entries do not inherit an interactive shell's PATH consistently.
# Quote and escape the installed executable's absolute path per the Desktop
# Entry Specification so launching works from graphical menus on every distro.
case "${install_dir}/pakpos" in
    *'
'*) fail "the install path must not contain a newline" ;;
esac
desktop_exec=$(printf '%s' "${install_dir}/pakpos" \
    | sed 's/\\/\\\\/g; s/"/\\"/g; s/`/\\`/g; s/\$/\\$/g; s/%/%%/g')
staged_desktop="${applications_dir}/.com.bughowi.Pakpos.desktop.install.$$"
while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in
        Exec=pakpos) printf 'Exec="%s"\n' "$desktop_exec" ;;
        *) printf '%s\n' "$line" ;;
    esac
done < "$desktop_source" > "$staged_desktop"
chmod 0644 "$staged_desktop"
mv -f -- "$staged_desktop" "${applications_dir}/com.bughowi.Pakpos.desktop"
staged_desktop=""

if [ "$used_fallback_desktop" -eq 1 ]; then
    log_ok_kv "Launcher" "${applications_dir}/com.bughowi.Pakpos.desktop ${C_DIM}(generated)${C_RESET}"
else
    log_ok_kv "Launcher" "${applications_dir}/com.bughowi.Pakpos.desktop"
fi

if [ -f "$icon_source" ]; then
    install -d "$icons_dir"
    staged_icon="${icons_dir}/.com.bughowi.Pakpos.svg.install.$$"
    install -m 0644 "$icon_source" "$staged_icon"
    mv -f -- "$staged_icon" "${icons_dir}/com.bughowi.Pakpos.svg"
    staged_icon=""
    log_ok_kv "Icon" "${icons_dir}/com.bughowi.Pakpos.svg"

    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache --quiet --ignore-theme-index "${data_home}/icons/hicolor" \
            >/dev/null 2>&1 || :
    fi
fi

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$applications_dir" >/dev/null 2>&1 || :
fi

# --- Summary & runtime advisories -------------------------------------------

log_blank
if [ "$quiet" -eq 0 ]; then
    printf '  %s%s Pakpos %s installed successfully!%s\n' \
        "$C_BOLD$C_GREEN" "$SYM_OK" "$resolved_version" "$C_RESET"
fi

# Check whether install_dir is already on PATH
in_path=0
case ":${PATH:-}:" in
    *:"${install_dir}":*) in_path=1 ;;
esac

if [ "$in_path" -eq 0 ]; then
    log_blank
    log_warn "${C_BOLD}${install_dir}${C_RESET} is not in your PATH."
    log_line "    Add it to your shell profile, then reload your shell:"
    log_line "      ${C_CYAN}export PATH=\"${install_dir}:\$PATH\"${C_RESET}"
fi

# Non-fatal advisory check for required native Linux Wayland libraries
missing_libs=""
if command -v ldconfig >/dev/null 2>&1; then
    ld_cache=$(ldconfig -p 2>/dev/null || true)
    if [ -n "$ld_cache" ]; then
        for _lib in libwayland-client.so libxkbcommon.so libfontconfig.so libfreetype.so; do
            case "$ld_cache" in
                *"$_lib"*) ;;
                *)
                    if [ -z "$missing_libs" ]; then
                        missing_libs="$_lib"
                    else
                        missing_libs="${missing_libs}, ${_lib}"
                    fi
                    ;;
            esac
        done
    fi
fi

if [ -n "$missing_libs" ]; then
    log_blank
    log_warn "Some runtime libraries were not found in ldconfig cache: ${C_BOLD}${missing_libs}${C_RESET}"
    log_line "    ${C_DIM}Pakpos requires Wayland, Vulkan, libxkbcommon, fontconfig, freetype, and xdg-desktop-portal.${C_RESET}"
else
    log_blank
    log_line "  ${C_DIM}Requires a Wayland compositor, Vulkan driver, and xdg-desktop-portal at runtime.${C_RESET}"
fi

log_blank
if [ "$in_path" -eq 1 ]; then
    log_line "  Launch Pakpos from your application menu or run ${C_BOLD}${C_CYAN}pakpos${C_RESET}."
else
    log_line "  Launch Pakpos from your application menu or run ${C_BOLD}${C_CYAN}${install_dir}/pakpos${C_RESET}."
fi
log_blank
