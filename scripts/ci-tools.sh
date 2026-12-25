#!/usr/bin/env bash
# For GitHub Actions: download the named tools, check them, put them on PATH.
#
#   scripts/ci-tools.sh cargo-deny wasm-bindgen
#
# To upgrade one, change its version and its SHA-256, which GitHub shows beside
# the file on the release page.
set -euo pipefail

gh=https://github.com
bin=$RUNNER_TEMP/ci-tools
mkdir -p "$bin"

for tool in "$@"; do
  case $tool in
    cargo-deny)
      url=$gh/EmbarkStudios/cargo-deny/releases/download/0.22.3/cargo-deny-0.22.3-x86_64-unknown-linux-musl.tar.gz
      sha=f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c ;;
    cargo-fuzz)
      url=$gh/rust-fuzz/cargo-fuzz/releases/download/0.13.1/cargo-fuzz-0.13.1-x86_64-unknown-linux-musl.tar.gz
      sha=86edc9b8f20c29ff07c3e5fcd67bc3f0784b3b960a5428635060f20d50555461 ;;
    wasm-bindgen) # the version in Cargo.lock
      url=$gh/wasm-bindgen/wasm-bindgen/releases/download/0.2.130/wasm-bindgen-0.2.130-x86_64-unknown-linux-musl.tar.gz
      sha=9687f3bb551b9f66f37ed32a40d7913a00f7962db653054e56857bc306c3227f ;;
    *) echo "unknown tool: $tool" >&2; exit 1 ;;
  esac
  tmp=$(mktemp -d)
  curl -fsSL --retry 3 -o "$tmp/archive" "$url"
  echo "$sha  $tmp/archive" | sha256sum --check --quiet
  mkdir "$tmp/files"
  tar xzf "$tmp/archive" -C "$tmp/files"
  # Some archives have a top folder, some don't.
  find "$tmp/files" -type f -perm -u+x -exec mv -t "$bin" {} +
  rm -r "$tmp"
done

echo "$bin" >> "$GITHUB_PATH"
ls "$bin"
