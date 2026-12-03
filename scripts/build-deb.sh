#!/usr/bin/env bash

set -euo pipefail

repo_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
if (( $# > 1 )); then
    printf 'usage: %s [OUTPUT_DIRECTORY]\n' "$0" >&2
    exit 2
fi
output_dir=${1:-"$repo_dir/target/debian"}
build_dir=$(mktemp -d)
trap 'rm -rf -- "$build_dir"' EXIT

command -v cargo >/dev/null
command -v dpkg >/dev/null
command -v dpkg-deb >/dev/null
command -v dpkg-shlibdeps >/dev/null
command -v jq >/dev/null

metadata=$(cargo metadata --manifest-path "$repo_dir/Cargo.toml" --no-deps --format-version 1)
package_name=$(jq -er '.packages[0].name' <<<"$metadata")
package_version=$(jq -er '.packages[0].version' <<<"$metadata")
target_dir=$(jq -er '.target_directory' <<<"$metadata")
architecture=$(dpkg --print-architecture)

cargo build --manifest-path "$repo_dir/Cargo.toml" --release --locked

package_root="$build_dir/debian/$package_name"
install -Dm755 "$target_dir/release/remote-input" "$package_root/usr/bin/remote-input"
install -Dm644 "$repo_dir/packaging/90-remote-input.hwdb" "$package_root/usr/lib/udev/hwdb.d/90-remote-input.hwdb"
install -Dm644 "$repo_dir/packaging/remote-input.service" "$package_root/usr/lib/systemd/user/remote-input.service"
for file in README.md packaging/config.toml; do
    install -Dm644 "$repo_dir/$file" "$package_root/usr/share/doc/remote-input/${file##*/}"
done

mkdir -p "$build_dir/debian"
cat >"$build_dir/debian/control" <<EOF
Source: $package_name
Section: utils
Priority: optional
Maintainer: remote-input contributors <4n9le-bot@users.noreply.github.com>
Standards-Version: 4.7.0

Package: $package_name
Architecture: $architecture
Description: Bluetooth remote voice and button input
EOF

shlib_output=$(
    cd "$build_dir"
    dpkg-shlibdeps -O \
        -e"debian/$package_name/usr/bin/remote-input"
)
dependencies="${shlib_output#shlibs:Depends=}, bluez, udev, ca-certificates"
installed_size=$(du -sk "$package_root" | cut -f1)

mkdir -p "$package_root/DEBIAN"
install -m755 "$repo_dir/packaging/postinst" "$package_root/DEBIAN/postinst"
install -m755 "$repo_dir/packaging/postrm" "$package_root/DEBIAN/postrm"
cat >"$package_root/DEBIAN/control" <<EOF
Package: $package_name
Version: $package_version
Section: utils
Priority: optional
Architecture: $architecture
Maintainer: remote-input contributors <4n9le-bot@users.noreply.github.com>
Installed-Size: $installed_size
Depends: $dependencies
Conflicts: atvv-bridge
Replaces: atvv-bridge
Homepage: https://github.com/4n9le-bot/mi-remote-control-for-linux
Description: Bluetooth remote voice and button input
 Transcribes remote microphone audio with Alibaba Cloud and delivers text to Fcitx 5.
EOF

mkdir -p -- "$output_dir"
package_path="$output_dir/${package_name}_${package_version}_${architecture}.deb"
dpkg-deb --build --root-owner-group "$package_root" "$package_path"
printf '%s\n' "$package_path"
