#!/bin/sh
# Assemble the release archive and SHA256SUMS (REQUIREMENTS.md §17). Used locally and by release.yml.
#
#   scripts/package-release.sh <stripped ccwm binary> <version> <THIRD_PARTY_LICENSES file> <output dir>
#
# Produces <output dir>/ccwm-<version>-x86_64-unknown-linux-musl.tar.gz and <output dir>/SHA256SUMS.
# The other packaged files are taken from the checkout that contains this script: the files below,
# and every file Git tracks under docs/ (so the README's links resolve inside the extracted archive;
# an untracked file there never ships) except docs/plans/ and docs/design/ (development plans and design
# records, not for users).
# Needs a Git checkout.
#
# Deterministic: sorted file list, owner/group 0, fixed modes, every mtime set to SOURCE_DATE_EPOCH
# (default: the last commit's time), gzip without name or timestamp. Needs GNU tar (--sort=name).
set -eu

TARGET=x86_64-unknown-linux-musl
# Files copied from the checkout, relative to its root. Keep in sync with the release notes.
# CONTRIBUTING.md, REQUIREMENTS.md and ARCHITECTURE.md are there because README.md links to them.
DOCS="LICENSE README.md SECURITY.md CHANGELOG.md CONTRIBUTING.md REQUIREMENTS.md ARCHITECTURE.md"
SCRIPTS="scripts/install.sh scripts/uninstall.sh"

die() {
    printf 'package-release: %s\n' "$*" >&2
    exit 1
}

[ "$#" -eq 4 ] || die "usage: $0 <binary> <version> <THIRD_PARTY_LICENSES> <output dir>"
bin=$1
version=$2
licenses=$3
out=$4

root=$(cd "$(dirname "$0")/.." && pwd)

case $version in
    '' | *[!0-9A-Za-z.+-]* | [!0-9]*) die "invalid version '$version' (expected e.g. 0.1.0)" ;;
esac

# Check every input first and report all missing files at once.
missing=""
if [ ! -f "$bin" ] || [ ! -x "$bin" ]; then
    missing="$missing $bin(executable)"
fi
if [ ! -s "$licenses" ]; then
    missing="$missing $licenses(non-empty)"
fi
for f in $DOCS $SCRIPTS; do
    [ -f "$root/$f" ] || missing="$missing $f"
done
# docs/: what Git tracks there, without docs/plans/ and docs/design/. Names are plain (letters, digits, ". _ / -"):
# anything else, or a tracked symbolic link, is refused rather than packaged.
docs_tree=$(git -C "$root" ls-files -- docs ':(exclude)docs/plans' ':(exclude)docs/design') ||
    die "cannot list docs/ with Git (not a Git checkout?)"
[ -n "$docs_tree" ] || die "no file under docs/ is tracked by Git"
for f in $docs_tree; do
    case $f in
        *[!A-Za-z0-9._/-]*) die "unexpected file name under docs/: '$f'" ;;
    esac
    if [ -L "$root/$f" ] || [ ! -f "$root/$f" ]; then
        missing="$missing $f(regular file)"
    fi
done
[ -z "$missing" ] || die "missing input file(s):$missing"

# The binary must be the version being packaged.
reported=$("$bin" --version)
[ "$reported" = "ccwm $version" ] || die "binary reports '$reported', expected 'ccwm $version'"

epoch=${SOURCE_DATE_EPOCH:-$(git -C "$root" log -1 --format=%ct 2>/dev/null || true)}
case $epoch in
    '' | *[!0-9]*) die "set SOURCE_DATE_EPOCH (no Git commit time available: '$epoch')" ;;
esac

name="ccwm-$version-$TARGET"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
dir="$stage/$name"
mkdir -p "$dir/scripts"

install -m 0755 "$bin" "$dir/ccwm"
install -m 0644 "$licenses" "$dir/THIRD_PARTY_LICENSES"
for f in $DOCS $docs_tree; do
    mkdir -p "$dir/$(dirname "$f")"
    install -m 0644 "$root/$f" "$dir/$f"
done
for f in $SCRIPTS; do
    install -m 0755 "$root/$f" "$dir/$f"
done
find "$dir" -type d -exec chmod 0755 {} +

mkdir -p "$out"
archive="$out/$name.tar.gz"
LC_ALL=C tar -C "$stage" --sort=name --format=ustar \
    --owner=0 --group=0 --numeric-owner --mtime="@$epoch" \
    -cf - "$name" | gzip -9 -n > "$archive"

(cd "$out" && sha256sum "$name.tar.gz" > SHA256SUMS)

printf 'package-release: wrote %s\n' "$archive"
cat "$out/SHA256SUMS"
