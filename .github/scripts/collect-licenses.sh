#!/usr/bin/env bash
# Collects the license notices that belong in the archives of a release:
#
#     .github/scripts/collect-licenses.sh <new folder>
#
# Needs jq and cargo-about: cargo install --locked --features cli cargo-about@0.9.3
set -euo pipefail

mkdir "$1"
out=$(cd "$1" && pwd)
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

cargo fetch --locked

# Offline, because the result must not depend on whether a web service answers.
# Fails if a library has a license that about.toml does not accept.
cargo about generate --offline --locked --fail \
    --manifest-path crates/portside/Cargo.toml --config about.toml \
    --output-file "$out/third-party-licenses.html" about.hbs

# Name, version and folder of every library in Cargo.lock.
libraries=$(cargo metadata --offline --locked --format-version 1 |
    jq -r '.packages[] | select(.source) | [.name, .version, (.manifest_path | rtrimstr("/Cargo.toml"))] | @tsv')

# Some libraries have further notices next to their license.
while IFS=$'\t' read -r name version folder; do
    for file in "$folder"/{NOTICE,THIRD,COPYRIGHT,AUTHORS}*; do
        if [[ -f $file ]]; then
            mkdir -p "$out/notices"
            cp "$file" "$out/notices/$name-$version-$(basename "$file")"
        fi
    done
done <<<"$libraries"

folder_of() {
    awk -F '\t' -v name="$1" '$1 == name { print $3 }' <<<"$libraries"
}

# What cargo-about does not see: code and files from others inside the libraries.
cp "$(folder_of libgit2-sys)/libgit2/COPYING" "$out/libgit2.txt"
cp "$(folder_of libz-sys)/src/zlib/LICENSE" "$out/zlib.txt"
cp "$(folder_of gpui-kit-assets)/LICENSE-LUCIDE" "$out/lucide-icons.txt"
cp crates/portside/assets/fonts/Inter-OFL.txt "$out/inter-font.txt"
cp crates/portside/assets/fonts/JetBrainsMono-OFL.txt "$out/jetbrains-mono-font.txt"
