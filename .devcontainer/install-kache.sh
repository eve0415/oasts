#!/usr/bin/env bash
set -euo pipefail

bin_dir=$(dirname "${RUSTC_WRAPPER:?set by containerEnv in devcontainer.json}")
runtime_dir=${KACHE_RUNTIME_DIR:?set by containerEnv in devcontainer.json}
cache_dir=${KACHE_CACHE_DIR:?set by containerEnv in devcontainer.json}

version=2.4.0
case "$(uname -m)" in
  aarch64) arch=aarch64 sha256=061e02232ba1b5f64a0bb3b8e1cdb97cd2dff12932a1522666e32671f8182aae ;;
  x86_64) arch=x86_64 sha256=6dc5feb2fdcc982538869bc0d0f63ad0da2c8f1a2c22649e7707ff4eb4dbaab7 ;;
  *)
    echo "install-kache: no kache release for $(uname -m)" >&2
    exit 1
    ;;
esac

archive="kache-$arch-unknown-linux-musl.tar.gz"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

curl -fsSL -o "$work/$archive" "https://github.com/kunobi-ninja/kache/releases/download/v$version/$archive"
echo "$sha256  $work/$archive" | sha256sum --check --quiet -

mkdir -p "$bin_dir"
tar -xzf "$work/$archive" -C "$bin_dir" kache kache-engine

# The kache daemon refuses a runtime directory other users can write, and builds then run without it.
install -d -m 700 "$runtime_dir"
mkdir -p "$cache_dir"
