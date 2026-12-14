#!/bin/sh
# Run as root inside a fresh disposable Debian 12 Docker container with --network none.
set -eu
fail() { echo "Accord rehearsal: $*" >&2; exit 1; }
[ "$#" -ge 2 ] && [ "$#" -le 3 ] && [ "$1" = --disposable-container ] ||
    fail 'usage: rehearse-debian.sh --disposable-container PREVIEW.deb [NEW_OUTPUT_DIR]'
[ -f /.dockerenv ] && [ "$(id -u)" = 0 ] || fail 'requires root in a disposable Docker container'
# shellcheck disable=SC1091
. /etc/os-release
[ "$ID/$VERSION_ID" = debian/12 ] || fail 'requires Debian 12'
# Docker Desktop can expose the kernel's inactive tunl0 even with no network.
for device in /sys/class/net/*; do
    case "${device##*/}" in
        lo) ;;
        tunl0) [ "$(cat "$device/operstate")" = down ] || fail 'active tunnel' ;;
        *) fail 'run with --network none' ;;
    esac
done
preview=$(realpath "$2")
out=${3:-}
[ -z "$out" ] || { [ ! -e "$out" ] && [ ! -L "$out" ]; } || fail 'output must be a new directory'
if dpkg-query -W accord >/dev/null 2>&1; then fail 'container already has an Accord package record'; fi
for path in /usr/lib/accord /usr/bin/accord /usr/bin/accordd; do
    [ ! -e "$path" ] && [ ! -L "$path" ] || fail "pre-existing $path"
done
arch=$(dpkg --print-architecture)
case "$arch" in arm64) target=aarch64-unknown-linux-gnu;; amd64) target=x86_64-unknown-linux-gnu;; *) fail 'unsupported CPU';; esac
[ "$(dpkg-deb -f "$preview" Package)" = accord ] && [ "$(dpkg-deb -f "$preview" Architecture)" = "$arch" ] || fail 'wrong package or architecture'
local_ver=$(dpkg-deb -f "$preview" Version)
case "$local_ver" in *'~local1-1') version=${local_ver%~local1-1};; *) fail 'expected an Accord local-mode preview';; esac
recipe=$(dirname "$(realpath "$0")")/package.py
umask 077
tmp=$(mktemp -d /tmp/accord-debian-rehearsal.XXXXXXXX)
export HOME="$tmp/home" GNUPGHOME="$tmp/gnupg" SOURCE_DATE_EPOCH=1700000000
mkdir "$HOME" "$GNUPGHOME"
cleanup() { gpgconf --kill all || true; rm -rf -- "$tmp"; }
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
dpkg-deb -e "$preview" "$tmp/control"
[ "$(ls -A "$tmp/control")" = control ] || fail 'unexpected package control files'
dpkg-deb -x "$preview" "$tmp/preview"

gpg --batch --pinentry-mode loopback --passphrase '' --quick-gen-key \
    'Accord disposable package test <test@accord.invalid>' ed25519 sign 1d
fingerprint=$(gpg --batch --with-colons --list-secret-keys | awk -F: '$1=="fpr" {print $10; exit}')
release="$tmp/test-signed"
python3 "$recipe" build --release --bin-dir "$tmp/preview/usr/lib/accord" --target "$target" \
    --gpg-key "$fingerprint" --maintainer 'Accord disposable test <test@accord.invalid>' --out "$release"
gpg --batch --export "$fingerprint" > "$release/test-public.gpg"
gpgv --keyring "$release/test-public.gpg" "$release/manifest.json.asc" "$release/manifest.json"
release_deb="$release/accord_${version}-1_${arch}.deb"
python3 - "$release/manifest.json" "$release_deb" <<'PY'
import hashlib, json, sys
from pathlib import Path
manifest, deb = map(Path, sys.argv[1:])
if json.loads(manifest.read_text())['package']['sha256'] != hashlib.sha256(deb.read_bytes()).hexdigest():
    sys.exit('Signed manifest digest differs from package')
PY

check_pair() {
    [ "$(dpkg-query -W -f='${Version}' accord)" = "$1" ] || fail 'unexpected installed package version'
    for name in accord accordd; do
        [ "$(readlink "/usr/bin/$name")" = "/usr/lib/accord/$name" ] &&
            [ "$("/usr/bin/$name" --version)" = "$name $version" ] || fail "wrong installed $name"
    done
}
dpkg -i "$preview"
check_pair "$local_ver"
git init -q "$tmp/repo"
/usr/bin/accord --home "$HOME/accord" trust grant "$tmp/repo"
sha256sum "$HOME"/accord/trust/* > "$tmp/data.sha256"
dpkg -i "$release_deb"
check_pair "$version-1"
sha256sum --check "$tmp/data.sha256"
dpkg --force-downgrade -i "$preview"
check_pair "$local_ver"
sha256sum --check "$tmp/data.sha256"
dpkg --remove accord
for path in /usr/lib/accord/accord /usr/lib/accord/accordd /usr/bin/accord /usr/bin/accordd; do
    [ ! -e "$path" ] && [ ! -L "$path" ] || fail "uninstall left $path"
done
sha256sum --check "$tmp/data.sha256"
if [ -n "$out" ]; then mkdir "$out"; cp "$release"/* "$out/"; fi
echo "Disposable $arch Debian signing, upgrade, rollback and uninstall rehearsal passed."
