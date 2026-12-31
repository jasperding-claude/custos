#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
profile=$1
dest=$2
plugins=(netdiag mysql)

packages=(-p custosd)
for name in "${plugins[@]}"; do
    packages+=(-p "custos-$name")
done
if [[ $profile == release ]]; then
    cargo build --locked --release "${packages[@]}"
else
    cargo build --locked "${packages[@]}"
fi

built="${CARGO_TARGET_DIR:-target}/$profile"
rm -rf "${dest:?}"
mkdir -p "$dest"
cp "$built/custosd" "$dest/"
for name in "${plugins[@]}"; do
    manifest="plugins/$name/plugin.toml"
    id=$(sed -n '1s/^id = "\(.*\)"/\1/p' "$manifest")
    version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$manifest")
    plugin="$dest/plugins/${id:?}/${version:?}"
    mkdir -p "$plugin/bin"
    cp -R "$manifest" "plugins/$name/schemas" "$plugin/"
    cp "$built/custos-$name" "$plugin/bin/"
done
