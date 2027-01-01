#!/bin/sh
# Builds one release asset: dist/kd-<target>.tar.gz and its .sha256.
#
#   package.sh <rust target>
set -eu
cd "$(dirname -- "$0")/.."

target=${1:?usage: package.sh <rust target>}
name=kd-$target.tar.gz

cargo build --release --locked --target "$target" --target-dir target

rm -rf "dist/$target"
mkdir -p "dist/$target"
cp "target/$target/release/kd" LICENSE THIRD_PARTY.md "dist/$target/"
tar -czf "dist/$name" -C "dist/$target" kd LICENSE THIRD_PARTY.md
rm -rf "dist/$target"

cd dist
if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$name" >"$name.sha256"
else
    shasum -a 256 "$name" >"$name.sha256"
fi
cat "$name.sha256"
