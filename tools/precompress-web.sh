#!/usr/bin/env bash
set -euo pipefail

dist=${1:?Usage: bash tools/precompress-web.sh path/to/web-dist}
shopt -s nullglob
wasm=("$dist"/vershion-web-*_bg.wasm)
if (( ${#wasm[@]} == 0 )); then
    printf 'No D.A.D. WebAssembly bundle found in %s\n' "$dist" >&2
    exit 1
fi

temporary=
trap 'if [[ -n "$temporary" ]]; then rm -f -- "$temporary"; fi' EXIT
for asset in "${wasm[@]}" "$dist"/dad-pdf*_bg.wasm "$dist"/fonts/*.ttf "$dist"/pdf-fonts/*.pfb; do
    temporary=$(mktemp -- "$asset.br.XXXXXX")
    brotli -q 11 -f -o "$temporary" -- "$asset"
    brotli -d -c -- "$temporary" | cmp -- "$asset" -
    chmod 0644 "$temporary"
    mv -f -- "$temporary" "$asset.br"
    temporary=
done
