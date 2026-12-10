#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "$0")/.."
if [[ $(uname -s) != Linux || $(uname -m) != x86_64 ]]; then
  echo 'Run this script on Linux x64.' >&2
  exit 2
fi

cargo build --release --locked --target-dir target -p larp-online-server -p larp-online-net
output=target/larp-online-server-linux-x64.tar.gz
staging=$(mktemp -d "$PWD/target/linux-server.XXXXXXXX")
trap 'rm -rf -- "$staging"' EXIT
bundle="$staging/larp-online-server-linux-x64"
mkdir -- "$bundle"
install -m 0755 target/release/larp-online-server target/release/larp-online-relay \
  target/release/larp-online-list-check target/release/larp-online-bot "$bundle"
cp -R -- README.md LICENSE PLAYTEST.md docs hosting server-directory "$bundle"
tar -C "$staging" -czf "$staging/server.tar.gz" larp-online-server-linux-x64
mv -f -- "$staging/server.tar.gz" "$output"
printf '%s\n' "$output"
