#!/bin/sh
# Builds the program for a download, on the same kind of computer as it's for. The world has to be built before this.
#
#     download/build.sh <where to put it>
#
# On Linux, a program only runs on systems that are at least as new as the one it was built on. So that happens in a
# container with an old one, which gets Rust and the crates from outside and can't reach the internet.
set -eu

[ $# = 1 ] || { echo "Where should it go?" >&2; exit 1; }
mkdir -p "$(dirname "$1")"
result=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
cd "$(dirname "$0")/.."
[ -f world/dist/index.html ] || { echo "The world isn't built yet." >&2; exit 1; }

# Its own folder, because the container can't use what was built outside of it.
place=engine/target/download/build
case $(uname -s) in
    Linux)
        # Both have glibc 2.28, from 2018. The newest ones are at https://quay.io/organization/pypa.
        case $(uname -m) in
            x86_64) image=manylinux_2_28_x86_64@sha256:277f0f39fe27975b3e40beaab66f459089f574bd0429b84baa319052a9fada8a ;;
            aarch64) image=manylinux_2_28_aarch64@sha256:26d6f1dc5123defd732bff3c3684b6b641176f73f1fedd14bf232193169de671 ;;
            *) echo "There's no old Linux for $(uname -m) here." >&2; exit 1 ;;
        esac
        crates=${CARGO_HOME:-$HOME/.cargo}
        cargo fetch --locked --manifest-path engine/Cargo.toml
        mkdir -p "$place"
        # shellcheck disable=SC2016
        docker run --rm --network none --user "$(id -u):$(id -g)" --workdir /gremlin/engine \
            --volume "$PWD:/gremlin" --volume "$crates:/cargo" --volume "${RUSTUP_HOME:-$HOME/.rustup}:/rustup" \
            --env CARGO_HOME=/cargo --env RUSTUP_HOME=/rustup --env CARGO_TARGET_DIR="/gremlin/$place" \
            "quay.io/pypa/$image" sh -c 'PATH=$PATH:/cargo/bin cargo build --release --locked --offline'
        ;;
    Darwin)
        # The first one that ran on both kinds of processors.
        export MACOSX_DEPLOYMENT_TARGET=11.0
        CARGO_TARGET_DIR=$PWD/$place cargo build --release --locked --manifest-path engine/Cargo.toml
        # Nobody else has what Homebrew put on this one.
        if otool -L "$place/release/gremlin" | tail -n +2 | grep -vE '^[[:space:]]+(/usr/lib|/System)/'; then
            echo "The program needs something that isn't on every Mac." >&2
            exit 1
        fi
        ;;
    *)
        echo "There are only downloads for Linux and macOS." >&2
        exit 1
        ;;
esac
cp "$place/release/gremlin" "$result"
echo "Ready: $1"
