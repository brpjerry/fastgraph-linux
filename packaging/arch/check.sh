#!/usr/bin/env bash
set -euo pipefail

version_output="$(env -u WAYLAND_DISPLAY -u DISPLAY fastgraph --version)"
printf '%s\n' "$version_output"
if [[ ! "$version_output" =~ ^fastgraph\ [0-9] ]]; then
    echo "Unexpected fastgraph --version output: ${version_output}" >&2
    exit 1
fi

manifest=/usr/share/licenses/fastgraph/dependencies/manifest.json
test -s "$manifest" || {
    echo "Missing or empty dependency license manifest: ${manifest}" >&2
    exit 1
}
grep -q '"name"' "$manifest" || {
    echo "Unexpected manifest.json content in ${manifest}" >&2
    exit 1
}
