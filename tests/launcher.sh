#!/bin/sh
# Checks the plugin's launcher against a made-up release. Usage: tests/launcher.sh <heralds program>
set -eu
built=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp -R "$(dirname "$0")/../plugin/scripts" "$work/scripts"
unset HERALDS_BIN
export XDG_DATA_HOME="$work/data" LOCALAPPDATA="$work/data"
case "$(uname -s)" in
    Linux) system=linux ;;
    Darwin) system=macos ;;
    *) system=windows ;;
esac
machine=$(uname -m | sed 's/arm64/aarch64/')
file=heralds-9.9.9-$system-$machine
url=file://$work/releases
if [ $system = windows ]; then
    file=$file.exe
    LOCALAPPDATA=$(cygpath -w "$work/data")
    url=file:///$(cygpath -m "$work/releases")
fi
export HERALDS_RELEASES="$url"
mkdir -p "$work/releases/v9.9.9"
cp "$built" "$work/releases/v9.9.9/$file"
sum=$( (sha256sum "$built" 2>/dev/null || shasum -a 256 "$built") | cut -c1-64)

fail() { echo "FAILED: $1"; exit 1; }

check() {
    launcher=$1
    rm -rf "$work/data"
    echo "$sum  $file" > "$work/scripts/release.txt"
    said=$(echo '{}' | "$launcher" hook 2>&1) || fail "a hook must not fail: $said"
    [ -z "$said" ] && [ ! -e "$work/data/heralds" ] || fail "a hook must not download or complain: $said"
    "$launcher" --version | grep -q '^heralds ' || fail "must download and run"
    mv "$work/releases" "$work/offline"
    "$launcher" --version | grep -q '^heralds ' || fail "must not download twice"
    rm -rf "$work/data"
    ! "$launcher" --version 2>/dev/null || fail "must fail without a download"
    mv "$work/offline" "$work/releases"
    echo "$(echo "$sum" | tr 0-9a-f 1-9a-f0)  $file" > "$work/scripts/release.txt"
    ! "$launcher" --version >/dev/null 2>"$work/error" || fail "must refuse a wrong checksum"
    grep -q 'checksum is wrong' "$work/error" || fail "must say why"
    [ -z "$(ls "$work/data/heralds")" ] || fail "must not keep a refused program"
    echo "ok: $(basename "$launcher")"
}

check "$work/scripts/heralds"
[ $system != windows ] || check "$work/scripts/heralds.cmd"
