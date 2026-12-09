#!/usr/bin/env bash
set -euo pipefail

bin_dir=$(dirname "${RUSTC_WRAPPER:?set by containerEnv in devcontainer.json}")
runtime_dir=${KACHE_RUNTIME_DIR:?set by containerEnv in devcontainer.json}
cache_dir=${KACHE_CACHE_DIR:?set by containerEnv in devcontainer.json}

version=2.5.1
arch=$(uname -m)
case "$arch" in
  aarch64) sha256=183f6c69006fe37741bd0c2deb56747815349f7760695262dbca71b1bb83de93 ;;
  x86_64) sha256=af8c4f205bde66cf650efd35d9d912f9d631e3a19cbe410850600186cb9d00f1 ;;
  *)
    echo "install-kache: no kache release for $arch" >&2
    exit 1
    ;;
esac

archive="kache-$arch-unknown-linux-musl.tar.gz"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

curl -fsSL --retry 3 -o "$work/$archive" "https://github.com/kunobi-ninja/kache/releases/download/v$version/$archive"
echo "$sha256  $work/$archive" | sha256sum --check --quiet -

mkdir -p "$bin_dir"
tar -xzf "$work/$archive" -C "$bin_dir" kache kache-engine

# The kache daemon refuses a runtime directory other users can write, and builds then run without it.
install -d -m 700 "$runtime_dir"
mkdir -p "$cache_dir"
