#!/bin/bash
# Run only in a disposable Apple Silicon macOS account with its own writable Homebrew.
set -euo pipefail
fail() { printf 'Homebrew qualification: %s\n' "$*" >&2; exit 1; }
absent() { [[ ! -e "$1" && ! -L "$1" ]]; }
[[ $# == 2 && $1 == --disposable-account ]] ||
    fail 'usage: bash scripts/check-homebrew.sh --disposable-account BIN_DIR'
[[ $(id -u) != 0 && $(uname -s) == Darwin && $(uname -m) == arm64 ]] ||
    fail 'requires a non-root Apple Silicon macOS account'
case "$(sw_vers -productVersion)" in 26.*|27.*) ;; *) fail 'requires macOS 26 or 27';; esac
for tool in brew git python3 node xcrun xcode-select pkgutil shasum pgrep; do
    command -v "$tool" >/dev/null || fail "missing $tool"
done
root=$(cd "$(dirname "$0")/.." && pwd -P)
bins=$(cd "$2" && pwd -P)
[[ -x "$bins/accord" && -x "$bins/accordd" ]] || fail 'missing input binaries'
xcode-select -p >/dev/null || fail 'working developer tools required'
xcrun --find clang >/dev/null || fail 'working compiler required'
pkgutil --pkg-info com.apple.pkg.CLTools_Executables >/dev/null || fail 'Command Line Tools required'
export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_ANALYTICS=1 HOMEBREW_NO_AUTOREMOVE=1
export HOMEBREW_NO_INSTALL_CLEANUP=1 HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK=1
brew doctor check_clt_minimum_version check_clt_up_to_date || fail 'Homebrew requires current Command Line Tools'

prefix=$(brew --prefix)
cellar=$(brew --cellar)
[[ "$prefix" == /* && "$cellar" == /* && -w "$prefix" && -w "$cellar" ]] ||
    fail 'a writable Homebrew prefix and Cellar are required'
for kind in formula cask; do
    installed=$(brew list "--$kind" --full-name)
    if grep -Eq '(^|/)accord(@[^/]+)?$' <<<"$installed"; then fail "existing Accord $kind"; fi
done
receipts=$(pkgutil --pkgs)
if grep -Fxq com.accord.tools <<<"$receipts"; then fail 'existing Accord installer receipt'; fi
for name in accord accordd; do
    if command -v "$name" >/dev/null; then fail "existing $name on PATH"; fi
    for bindir in "$prefix/bin" /opt/homebrew/bin /usr/local/bin; do
        absent "$bindir/$name" || fail "existing $bindir/$name"
    done
done
for path in "$cellar/accord" "$prefix/opt/accord" "$prefix/Caskroom/accord" /usr/local/libexec/accord \
    "$HOME/Library/Application Support/Accord" "$HOME/Library/LaunchAgents/com.accord.accordd.plist"; do
    absent "$path" || fail "existing $path"
done
[[ -z ${ACCORD_HOME:-} ]] || fail 'use a fresh account with ACCORD_HOME unset'
if pgrep -u "$(id -u)" -x accordd >/dev/null; then
    fail 'accordd already running'
else
    [[ $? == 1 ]] || fail 'cannot check for a running daemon'
fi

umask 077
work=$(mktemp -d /private/tmp/accord-brew-qa.XXXXXXXX)
suffix=$(basename "$work" | tr '[:upper:]' '[:lower:]')
tap="local/accord-qa-${suffix##*.}"
formula="$tap/accord"
remote="file://$work/source"
tap_dir=
tap_attempted=0
install_attempted=0
owns_tap() {
    [[ -n "$tap_dir" && -d "$tap_dir/.git" && ! -L "$tap_dir" ]] &&
        [[ $(git -C "$tap_dir" config --local --get remote.origin.url) == "$remote" ]]
}
owns_kegs() {
    python3 - "$cellar/accord" "$tap" <<'PY'
import json, sys
from pathlib import Path
rack = Path(sys.argv[1])
if not rack.is_dir() or rack.is_symlink():
    sys.exit(1)
kegs = list(rack.iterdir())
for keg in kegs:
    receipt = keg / 'INSTALL_RECEIPT.json'
    if not keg.is_dir() or keg.is_symlink() or not receipt.is_file() or receipt.is_symlink():
        sys.exit(1)
    if json.loads(receipt.read_text()).get('source', {}).get('tap') != sys.argv[2]:
        sys.exit(1)
sys.exit(0 if kegs else 1)
PY
}
uninstall_pair() {
    # Both revisions may still be present with automatic cleanup disabled.
    owns_tap && owns_kegs && brew uninstall --formula --force "$formula"
}
cleanup() {
    local status=$?
    trap - EXIT HUP INT TERM
    set +e
    local clean=1
    if (( install_attempted )) && ! absent "$cellar/accord"; then
        uninstall_pair || clean=0
    fi
    if (( tap_attempted )) && ! absent "$tap_dir"; then
        if (( clean )) && owns_tap && absent "$cellar/accord"; then
            if ! brew untap "$tap" </dev/null || ! absent "$tap_dir"; then clean=0; fi
        else
            clean=0
        fi
    fi
    if (( clean )); then
        rm -rf -- "$work" || status=1
    else
        printf 'Cleanup needs inspection. Preserved %s and tap %s.\n' "$work" "$tap" >&2
        status=1
    fi
    if (( status == 0 )); then
        printf 'Homebrew install, upgrade, recovery, uninstall and data preservation passed.\n'
    fi
    exit "$status"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
# Newer brew writes its per-formula trust receipt under XDG_CONFIG_HOME.
# Continue reading the account's brew.env and system policy during this run.
user_brew_env="$HOME/.homebrew/brew.env"
if [[ -n ${XDG_CONFIG_HOME:-${HOMEBREW_XDG_CONFIG_HOME:-}} ]]; then
    user_brew_env="${XDG_CONFIG_HOME:-$HOMEBREW_XDG_CONFIG_HOME}/homebrew/brew.env"
fi
# brew.env is loaded after the process environment. Refuse configurations
# that would let Homebrew alter unrelated packages during this rehearsal.
for env_file in /etc/homebrew/brew.env "$prefix/etc/homebrew/brew.env" "$user_brew_env"; do
    if [[ -f "$env_file" ]] && grep -Eiq '^HOMEBREW_NO_(AUTO_UPDATE|AUTOREMOVE|INSTALL_CLEANUP|INSTALLED_DEPENDENTS_CHECK)=(false|no|off|nil|0)?$' "$env_file"; then
        fail 'Homebrew configuration conflicts with scoped package management'
    fi
done
export XDG_CONFIG_HOME="$work/config"
mkdir -p "$XDG_CONFIG_HOME/homebrew"
if [[ -f "$user_brew_env" ]]; then ln -s "$user_brew_env" "$XDG_CONFIG_HOME/homebrew/brew.env"; fi
tap_dir=$(brew --repo "$tap")
absent "$tap_dir" || fail 'temporary tap name already exists'
export ACCORD_HOME="$work/data"
unset ACCORD_URL ACCORD_TOKEN
mkdir "$work/home" "$work/source" "$work/source/Formula"
for rev in 0 1; do
    HOME="$work/home" python3 -B "$root/packaging/homebrew.py" --bin-dir "$bins" \
        --revision "$rev" --out "$work/r$rev"
done
commit_formula() {
    git -C "$1" add Formula/accord.rb
    git -C "$1" -c user.email=qa@accord.invalid -c user.name=Accord-QA \
        -c core.hooksPath=/dev/null -c commit.gpgsign=false commit -qm 'Local formula fixture'
}
cp "$work/r0/Formula/accord.rb" "$work/source/Formula/"
git -c init.templateDir= init -q "$work/source"
commit_formula "$work/source"
tap_attempted=1
GIT_ALLOW_PROTOCOL="file" brew tap "$tap" "$remote"
owns_tap || fail 'unexpected temporary tap origin'
version=$(HOME="$work/home" "$bins/accord" --version)
version=${version#accord }
check_pair() {
    local keg="$cellar/accord/$1" name want got
    owns_kegs || fail 'unexpected keg ownership'
    for name in accord accordd; do
        [[ -f "$keg/libexec/$name" && "$prefix/bin/$name" -ef "$keg/libexec/$name" ]] ||
            fail "wrong installed path for $name"
        want=$(shasum -a 256 "$bins/$name")
        got=$(shasum -a 256 "$keg/libexec/$name")
        [[ ${got%% *} == "${want%% *}" ]] || fail "installed SHA-256 differs for $name"
        [[ $(HOME="$work/home" "$prefix/bin/$name" --version) == "$name $version" ]] ||
            fail "wrong installed version for $name"
    done
    brew test "$formula"
}
install_attempted=1
brew install --formula "$formula"
check_pair "$version"
git -c init.templateDir= init -q "$work/repo"
HOME="$work/home" "$prefix/bin/accord" trust grant "$work/repo" >/dev/null
shasum -a 256 "$ACCORD_HOME"/trust/*.json > "$work/grant.sha256"
cp "$work/r1/Formula/accord.rb" "$tap_dir/Formula/accord.rb"
commit_formula "$tap_dir"
brew upgrade --formula "$formula"
check_pair "${version}_1"
shasum -a 256 -c "$work/grant.sha256"
TMPDIR="$work" node "$root/scripts/check-recovery.mjs" --bin-dir "$prefix/bin"
uninstall_pair || fail 'failed to remove owned kegs'
for path in "$cellar/accord" "$prefix/opt/accord" "$prefix/bin/accord" "$prefix/bin/accordd"; do
    absent "$path" || fail "uninstall left $path"
done
shasum -a 256 -c "$work/grant.sha256"
