#!/bin/sh
# Serves dist/ like a release and runs the installer against it. Fails if that builds anything.
set -eu
cd "$(dirname -- "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
port=${PORT:-8765}
work=$(mktemp -d)
server=
cleanup() {
    [ -z "$server" ] || kill "$server" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT

mkdir -p "$work/site/v$version"
cp dist/kd-*.tar.gz dist/kd-*.sha256 "$work/site/v$version/"
python3 -m http.server "$port" --bind 127.0.0.1 --directory "$work/site" >"$work/server.log" 2>&1 &
server=$!
curl --silent --show-error --fail --retry 20 --retry-connrefused --retry-delay 1 \
    --output /dev/null "http://127.0.0.1:$port/"

KD_RELEASE_BASE=http://127.0.0.1:$port KD_INSTALL_DIR=$work/bin sh ./install.sh | tee "$work/install.log"
grep -q "Checksum matches" "$work/install.log"
[ "$("$work/bin/kd" --version)" = "kd $version" ]
echo "ok: installed without building"
