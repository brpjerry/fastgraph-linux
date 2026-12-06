#!/usr/bin/env bash
set -euo pipefail

version_output="$(env -u WAYLAND_DISPLAY -u DISPLAY fastgraph --version)"
printf '%s\n' "$version_output"
installed="$(pacman -Q fastgraph)"
reported="$(sed -E 's/-(alpha|beta|rc)\.?([0-9]*)$/\1\2/' <<< "$version_output")"
if [[ "$reported" != "${installed%-*}" ]]; then
    echo "Installed ${installed}, but --version reported ${version_output}" >&2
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
