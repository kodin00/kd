#!/bin/sh
# Installs kd (KerjainDong).
#
#   curl -fsSL https://raw.githubusercontent.com/kodin00/kd/master/install.sh | sh
#
# It downloads a pinned release, checks its SHA-256 and puts one file in place. It never uses
# sudo and never edits your shell config. With no release for this machine it builds from source.
#
#   KD_VERSION       release to install, like v0.1.0
#   KD_INSTALL_DIR   where the binary goes, ~/.local/bin by default
#   NO_COLOR         plain output
#
# Mirrors and tests: KD_RELEASE_BASE, KD_REPO_URL.
#
# Everything sits in functions and the last line starts it, so half a download does nothing.

set -eu

DEFAULT_VERSION=v0.1.0
DEFAULT_RELEASE_BASE=https://github.com/kodin00/kd/releases/download
DEFAULT_REPO_URL=https://github.com/kodin00/kd.git

tmp=
staged=

setup_colors() {
    bold='' dim='' red='' green='' yellow='' reset=''
    if [ -t 1 ] && [ -z "${NO_COLOR:-}" ] && [ "${TERM:-dumb}" != dumb ]; then
        bold=$(printf '\033[1m')
        dim=$(printf '\033[2m')
        red=$(printf '\033[31m')
        green=$(printf '\033[32m')
        yellow=$(printf '\033[33m')
        reset=$(printf '\033[0m')
    fi
}

say() { printf '%s\n' "$*"; }
step() { printf '%s>%s %s\n' "$yellow" "$reset" "$*"; }
die() {
    printf '%serror:%s %s\n' "$red" "$reset" "$1" >&2
    shift
    for hint in "$@"; do
        printf '       %s\n' "$hint" >&2
    done
    exit 1
}
has() { command -v "$1" >/dev/null 2>&1; }

cleanup() {
    [ -z "$staged" ] || rm -f "$staged"
    [ -z "$tmp" ] || rm -rf "$tmp"
}

banner() {
    say "${yellow}${bold}   _       _ ${reset}"
    say "${yellow}${bold}  | | ____| |${reset}   ${bold}KerjainDong${reset}"
    say "${yellow}${bold}  | |/ / _\` |${reset}   one terminal, a whole crew"
    say "${yellow}${bold}  |   < (_| |${reset}"
    say "${yellow}${bold}  |_|\\_\\__,_|${reset}   ${dim}Kerjain dong!${reset}"
    say ""
}

valid_version() {
    case $1 in
        v*) ;;
        *) return 1 ;;
    esac
    # No newline, no other character, then exactly three numbers.
    case ${1#v} in
        *[!0-9.]* | *..* | .* | *. | *.*.*.*) return 1 ;;
        *.*.*) return 0 ;;
        *) return 1 ;;
    esac
}

detect_target() {
    os=$(uname -s)
    arch=$(uname -m)

    case $arch in
        x86_64 | amd64) arch=x86_64 ;;
        aarch64 | arm64) arch=aarch64 ;;
        *) die "kd has no build for the $arch processor yet" "It runs on x64 and arm64." ;;
    esac

    case $os in
        Linux) target=$arch-unknown-linux-musl ;;
        Darwin)
            # A shell under Rosetta says x86_64 on Apple silicon.
            if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
                arch=aarch64
            fi
            target=$arch-apple-darwin
            ;;
        MINGW* | MSYS* | CYGWIN* | Windows*)
            die "kd does not run on Windows yet" "It works in WSL: open a Linux shell and run this again."
            ;;
        *) die "kd does not run on $os yet" "It runs on Linux and macOS." ;;
    esac
}

# fetch <url> <file>: leaves 200 or 404 in $status. Anything else ends the script.
fetch() {
    case $1 in
        https://*) proto='=https' ;;
        http://127.0.0.1:* | http://localhost:*) proto='=http' ;;
        *) die "refusing to download over anything but https" "$1" ;;
    esac
    status=$(curl --proto "$proto" --tlsv1.2 --silent --show-error --location --retry 2 \
        --connect-timeout 20 --output "$2" --write-out '%{http_code}' "$1" </dev/null) ||
        die "the download failed" "$1" "Check your connection and run this again."
    case $status in
        200 | 404) ;;
        *) die "the server answered $status" "$1" "Try again in a moment." ;;
    esac
}

sha256_of() {
    if has sha256sum; then
        sum=$(sha256sum "$1")
    elif has shasum; then
        sum=$(shasum -a 256 "$1")
    else
        die "no sha256sum or shasum here, so the download cannot be checked"
    fi
    printf '%s\n' "${sum%% *}"
}

# Leaves the checked binary at $binary, or nothing there when the release does not exist.
from_release() {
    archive=kd-$target.tar.gz
    url=$release_base/$version/$archive

    step "Fetching kd $version for $target"
    fetch "$url" "$tmp/$archive"
    [ "$status" != 404 ] || return 0
    fetch "$url.sha256" "$tmp/$archive.sha256"
    [ "$status" != 404 ] ||
        die "the release has no checksum for $archive, so it will not be installed"

    expected=
    read -r expected _ <"$tmp/$archive.sha256" || true # no newline at the end is fine
    actual=$(sha256_of "$tmp/$archive")
    case $expected in
        *[!0-9a-f]* | '') die "the checksum file for $archive is not readable" ;;
    esac
    if [ "$expected" != "$actual" ]; then
        die "checksum mismatch, nothing was installed" \
            "expected $expected" \
            "got      $actual" \
            "Run this again. If it keeps happening, report it: https://github.com/kodin00/kd/security"
    fi
    step "Checksum matches"

    mkdir "$tmp/out"
    tar -xzf "$tmp/$archive" -C "$tmp/out" kd || die "the archive does not hold a kd binary"
    binary=$tmp/out/kd
}

need_build_tools() {
    missing=
    has git || missing=git
    if has cargo && has rustup; then
        builder=cargo
    elif has mise; then
        builder=mise
    elif has cargo; then
        builder=cargo
    else
        missing="${missing:+$missing and }cargo"
    fi
    [ -z "$missing" ] || die "building from source needs $missing" \
        "Get Rust from https://rustup.rs or mise from https://mise.jdx.dev," \
        "git from your package manager, and run this again."
}

# Leaves the built binary at $binary.
from_source() {
    step "No prebuilt kd $version for $target, building it from source"
    need_build_tools
    GIT_TERMINAL_PROMPT=0
    export GIT_TERMINAL_PROMPT

    found=0
    git ls-remote --exit-code --tags -- "$repo_url" "refs/tags/$version" \
        </dev/null >/dev/null 2>"$tmp/git.log" || found=$?
    case $found in
        0) ref=$version ;;
        2)
            # Someone who asked for a version gets that version or nothing.
            [ "$version_asked" -eq 0 ] || die "there is no kd $version" \
                "See https://github.com/kodin00/kd/releases for the ones that exist."
            ref=master
            step "$version is not tagged yet, so this is ${bold}master${reset}, the development branch"
            ;;
        *) die "cannot reach $repo_url" "$(cat "$tmp/git.log")" ;;
    esac

    git -c advice.detachedHead=false clone --quiet --depth 1 --branch "$ref" -- \
        "$repo_url" "$tmp/src" </dev/null || die "cannot clone $repo_url"

    step "Building with $builder, this takes a few minutes. Ngopi dulu."
    if [ "$builder" = mise ]; then
        # From outside the checkout, so its mise.toml needs no trust and only Rust is installed.
        rust=$(sed -n 's/^channel = "\([0-9.]*\)"$/\1/p' "$tmp/src/rust-toolchain.toml")
        [ -n "$rust" ] || die "the source does not say which Rust it needs"
        (cd "$tmp" && mise exec "rust@$rust" -- cargo build --release --locked \
            --manifest-path "$tmp/src/Cargo.toml" --target-dir "$tmp/target" </dev/null) ||
            die "the build failed"
    else
        # From inside the checkout, so rustup picks the pinned toolchain.
        (cd "$tmp/src" && cargo build --release --locked --target-dir "$tmp/target" </dev/null) ||
            die "the build failed" "kd needs the Rust in rust-toolchain.toml. rustup installs it by itself."
    fi
    binary=$tmp/target/release/kd
}

put_in_place() {
    if [ ! -f "$binary" ] || [ -L "$binary" ]; then
        die "there is no kd binary to install"
    fi
    mkdir -p "$install_dir" || die "cannot create $install_dir" "Pick another place with KD_INSTALL_DIR."
    [ ! -d "$install_dir/kd" ] || die "$install_dir/kd is a directory" "Move it away and run this again."

    # Written next to its final place, then renamed: a running kd never sees half a file.
    staged=$(mktemp "$install_dir/.kd.XXXXXX") ||
        die "cannot write to $install_dir" "Pick another place with KD_INSTALL_DIR."
    cp "$binary" "$staged"
    chmod 755 "$staged"
    installed=$("$staged" --version </dev/null 2>/dev/null) || die "the kd binary does not run on this machine"
    mv -f "$staged" "$install_dir/kd"
    staged=
}

path_advice() {
    case ":$PATH:" in
        *":$install_dir:"*) return 0 ;;
    esac
    say ""
    say "${bold}$install_dir is not on your PATH.${reset} Add it, then open a new terminal:"
    shell=${SHELL:-sh}
    line="export PATH=\"$install_dir:\$PATH\""
    case ${shell##*/} in
        fish) say "  fish_add_path \"$install_dir\"" ;;
        zsh) say "  echo '$line' >> ~/.zshrc" ;;
        bash)
            if [ "$os" = Darwin ]; then
                say "  echo '$line' >> ~/.bash_profile"
            else
                say "  echo '$line' >> ~/.bashrc"
            fi
            ;;
        *) say "  $line" ;;
    esac
}

next_steps() {
    say ""
    say "${green}Beres!${reset} ${installed:-kd} is in $install_dir/kd"
    path_advice
    say ""
    say "Next:"
    say "  ${bold}kd login claude${reset}   ${dim}# or antigravity, kiro, codex${reset}"
    say "  ${bold}kd${reset}                ${dim}# meet the crew${reset}"
}

main() {
    setup_colors
    banner

    version=${KD_VERSION:-$DEFAULT_VERSION}
    version_asked=0
    [ -z "${KD_VERSION:-}" ] || version_asked=1
    valid_version "$version" || die "KD_VERSION is not a version" "It looks like $DEFAULT_VERSION."

    if [ -n "${KD_INSTALL_DIR:-}" ]; then
        install_dir=$KD_INSTALL_DIR
    else
        [ -n "${HOME:-}" ] || die "HOME is not set" "Say where kd goes with KD_INSTALL_DIR."
        install_dir=$HOME/.local/bin
    fi
    case $install_dir in
        /*) ;;
        *) die "KD_INSTALL_DIR has to be an absolute path" ;;
    esac

    release_base=${KD_RELEASE_BASE:-$DEFAULT_RELEASE_BASE}
    repo_url=${KD_REPO_URL:-$DEFAULT_REPO_URL}

    detect_target
    has curl || die "this needs curl"
    has tar || die "this needs tar"

    trap cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM HUP
    tmp=$(mktemp -d "${TMPDIR:-/tmp}/kd-install.XXXXXX")

    binary=
    from_release
    [ -n "$binary" ] || from_source
    put_in_place
    next_steps
}

main "$@"
