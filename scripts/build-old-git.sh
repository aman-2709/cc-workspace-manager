#!/usr/bin/env bash
# Build an older upstream Git into <prefix> for the Git tests' safe-mode runs (REQUIREMENTS.md §6,
# v0.2.2): `CCWM_TEST_GIT=<prefix>/bin/git cargo test --test git`. Never touches the system Git.
#
#   scripts/build-old-git.sh <version> <prefix>
#
# Only the versions listed below can be built: each tarball is checked against the SHA-256 from
# kernel.org's signed sha256sums.asc before it is unpacked. The build leaves out everything the
# tests do not use (HTTP transports, Tcl/Tk, Perl, Python, gettext, OpenSSL, expat); zlib and a C
# compiler are required. RUNTIME_PREFIX makes the install relocatable: Git finds its helpers
# (libexec/git-core) next to its binary, so test 5 can copy the install where the daemon's
# sandbox lets it run, and a lazy `fetch` child would still be found (and caught).
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "usage: $0 <version> <prefix>" >&2
  exit 2
fi
version=$1
prefix=$2

case "$version" in
  2.26.0) sha256=9ece0dcb07a5e0d7366a92b613b201cca11ae368ab7687041364b3e756e495d6 ;;
  2.34.1) sha256=3a0755dd1cfab71a24dd96df3498c29cd0acd13b04f3d08bf933e81286db802c ;;
  2.40.1) sha256=4893b8b98eefc9fdc4b0e7ca249e340004faa7804a433d17429e311e1fef21d2 ;;
  # Not old: the first release that honors GIT_NO_LAZY_FETCH silently (as every later one does).
  2.45.0) sha256=0aac200bd06476e7df1ff026eb123c6827bc10fe69d2823b4bf2ebebe5953429 ;;
  *)
    echo "no pinned checksum for Git $version" >&2
    exit 2
    ;;
esac

flags=(prefix="$prefix" RUNTIME_PREFIX=YesPlease NO_CURL=1 NO_EXPAT=1 NO_TCLTK=1 NO_PERL=1 NO_PYTHON=1 NO_GETTEXT=1 NO_OPENSSL=1)
# The version and flags of the build in $prefix: an install made with other flags is rebuilt (and
# installed over), never reused.
marker="$prefix/.ccwm-build"
want="$version ${flags[*]:1}"
if [[ -x "$prefix/bin/git" && -f "$marker" && "$(cat "$marker")" == "$want" ]]; then
  echo "Git $version is already in $prefix"
  exit 0
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/ccwm-git-build.XXXXXX")
trap 'rm -rf "$work"' EXIT
archive="$work/git-$version.tar.xz"
curl -sSfL -o "$archive" "https://mirrors.edge.kernel.org/pub/software/scm/git/git-$version.tar.xz"
echo "$sha256  $archive" | sha256sum -c - >/dev/null
tar -xJf "$archive" -C "$work"

make -C "$work/git-$version" -j"$(nproc)" "${flags[@]}" all >"$work/build.log" 2>&1 \
  || { tail -40 "$work/build.log" >&2; exit 1; }
make -C "$work/git-$version" "${flags[@]}" install >>"$work/build.log" 2>&1 \
  || { tail -40 "$work/build.log" >&2; exit 1; }
printf '%s\n' "$want" >"$marker"
"$prefix/bin/git" --version
