#!/bin/sh
# Installs Pipe Gremlin on Linux or a Mac:
#
#     curl -fsSL https://github.com/henrikbernard/pipe-gremlin/releases/latest/download/install.sh | sh
#
# It puts one program in ~/.local/bin and changes nothing else. Run it again for the newest version, and delete that
# program to get rid of it. You can put these settings right before the "sh":
#
#     GREMLIN_TO=/some/folder      puts it somewhere else
#     GREMLIN_VERSION=0.1.0        takes this version instead of the newest one
#     GREMLIN_FROM=/some/folder    takes it from there and not from GitHub. That can also be an address
set -eu

releases=https://github.com/henrikbernard/pipe-gremlin/releases

say() {
    printf '%s\n' "$*"
}

stop() {
    printf '%s\n' "$*" >&2
    exit 1
}

has() {
    command -v "$1" >/dev/null 2>&1
}

# Finds out which download is for this computer.
choose() {
    system=$(uname -s)
    processor=$(uname -m)
    case $system in
        Linux)
            system=linux
            check_linux
            ;;
        Darwin)
            system=mac
            # In a terminal that runs in Rosetta, a new Mac says that it's an old one.
            if [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
                processor=arm64
            fi
            ;;
        MINGW* | MSYS* | CYGWIN*) stop "There's no Gremlin for Windows yet. The one for Linux may work in WSL, but nobody has tried that so far." ;;
        *) stop "There's only a Gremlin for Linux and macOS, and this is $system." ;;
    esac
    case $processor in
        x86_64 | amd64) processor=x64 ;;
        arm64 | aarch64) processor=arm64 ;;
        *) stop "There's only a Gremlin for x86-64 and ARM64, and this computer has $processor." ;;
    esac
    file=gremlin-$system-$processor.tar.gz
}

# A program needs the C library that it was built with, or a newer one.
check_linux() {
    if [ "$(getconf LONG_BIT 2>/dev/null || true)" = 32 ]; then
        stop "Gremlin needs a 64-bit Linux, and this is a 32-bit one."
    fi
    library=$(getconf GNU_LIBC_VERSION 2>/dev/null || ldd --version 2>&1 | head -n 1) || true
    case $library in
        *musl*) stop "Gremlin needs a Linux with glibc, such as Debian, Ubuntu, Fedora or Arch. This one has musl, like Alpine." ;;
        "glibc 2."*)
            minor=${library#glibc 2.}
            minor=${minor%%[!0-9]*}
            if [ "${minor:-28}" -lt 28 ]; then
                stop "Gremlin needs glibc 2.28 or newer, as in Debian 10, Ubuntu 20.04 and RHEL 8. This Linux has ${library#glibc }."
            fi
            ;;
    esac
}

# Gets one of the files of the release.
fetch() {
    name=$1
    case $from in
        https://*) set -- --proto =https --proto-redir =https ;;
        http://*) set -- --proto =http,https ;;
        *)
            cp "$from/$name" "$temp/$name"
            return
            ;;
    esac
    if has curl; then
        if [ -t 2 ] && [ "$name" = "$file" ]; then
            set -- "$@" --progress-bar
        else
            set -- "$@" -sS
        fi
        curl -fL --retry 3 "$@" -o "$temp/$name" "$from/$name"
    else
        wget -q -O "$temp/$name" "$from/$name"
    fi
}

checksum() {
    if has sha256sum; then
        sha256sum
    elif has shasum; then
        shasum -a 256
    else
        openssl dgst -sha256 -r
    fi <"$1" | cut -d ' ' -f 1
}

# Stops when there's something else with this name already. Only Gremlin has this sentence in it.
check_place() {
    if [ -e "$to/gremlin" ] || [ -L "$to/gremlin" ]; then
        if [ ! -f "$to/gremlin" ] || ! LC_ALL=C tr '\000' '\n' <"$to/gremlin" | grep -q 'Walk around inside your data pipeline'; then
            stop "There's something else called gremlin in $to, so nothing was installed. Move it, or put this one somewhere else with GREMLIN_TO=/some/folder."
        fi
    fi
}

# Writes a path so that you can paste it into a terminal.
pasted() {
    case $1 in
        *[!A-Za-z0-9/._-]*) printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")" ;;
        *) printf '%s' "$1" ;;
    esac
}

# How to make the shell look in this folder. Nothing does that by itself, because those files belong to whoever wrote them.
explain_path() {
    say ''
    case $to in
        *[\'\"\$\`\\:]*)
            say "Your shell doesn't look in that folder yet. It does when you add it to your PATH."
            return
            ;;
    esac
    say "Your shell doesn't look in that folder yet. This changes it for every terminal that you open from now on:"
    say ''
    case ${SHELL:-} in
        */fish)
            say "    fish_add_path '$to'"
            return
            ;;
        */zsh) settings=.zshrc ;;
        */bash) if [ "$system" = mac ]; then settings=.bash_profile; else settings=.bashrc; fi ;;
        *) settings=.profile ;;
    esac
    say "    echo 'export PATH=\"$to:\$PATH\"' >> ~/$settings"
}

main() {
    choose
    to=${GREMLIN_TO:-$HOME/.local/bin}
    if [ -n "${GREMLIN_FROM:-}" ]; then
        from=${GREMLIN_FROM%/}
    elif [ -n "${GREMLIN_VERSION:-}" ]; then
        from=$releases/download/v${GREMLIN_VERSION#v}
    else
        from=$releases/latest/download
    fi
    # The wget of BusyBox doesn't check who it's talking to.
    if ! has curl && ! wget --version 2>/dev/null | grep -q '^GNU Wget' && [ "${from#http}" != "$from" ]; then
        stop "This needs curl or GNU Wget."
    fi
    has sha256sum || has shasum || has openssl || stop "This needs sha256sum, shasum or openssl, to check what it gets."
    if ! has tar || ! has gzip; then
        stop "This needs tar and gzip."
    fi

    mkdir -p "$to"
    # With this setting, cd can go somewhere else and also says where.
    unset CDPATH
    to=$(cd "$to" && pwd)
    check_place
    # In the same folder, because then the old program is replaced at once or not at all.
    temp=$(mktemp -d "$to/.gremlin.XXXXXX")
    trap 'rm -rf "$temp"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM HUP

    say "Getting $from/$file"
    if ! fetch SHA256SUMS || ! fetch "$file"; then
        stop "That didn't work, so nothing was installed."
    fi
    wanted=$(sed -n "s/^\([0-9a-f]\{64\}\)  $file\$/\1/p" "$temp/SHA256SUMS")
    if [ -z "$wanted" ] || [ "$(checksum "$temp/$file")" != "$wanted" ]; then
        stop "The checksum of $file is wrong, so it's damaged or not the real one. Nothing was installed."
    fi
    tar -xzf "$temp/$file" -C "$temp"
    fresh=$temp/gremlin/gremlin
    chmod 755 "$fresh"
    if ! version=$("$fresh" --version 2>&1 </dev/null); then
        stop "Gremlin doesn't run on this computer, so nothing was installed. This is what happened: $version"
    fi
    # Getting it can take a while, so something else could be there by now.
    check_place
    mv -f "$fresh" "$to/gremlin"
    say "$version is in $to now."

    name=gremlin
    found=$(command -v gremlin || true)
    if [ -z "$found" ]; then
        explain_path
    elif [ "$(cd "$(dirname "$found")" && pwd -P)" != "$(cd "$to" && pwd -P)" ]; then
        name=$(pasted "$to/gremlin")
        say ''
        say "Your shell finds another program with this name first: $found. So use the whole path for this one."
    fi
    say ''
    say "To try it on a small project with a mistake in its data:"
    say ''
    say "    $name example"
    say ''
    say "To open your own:"
    say ''
    say "    $name open /path/to/your/project"
}

# On the last line, so that half a download does nothing at all.
main
