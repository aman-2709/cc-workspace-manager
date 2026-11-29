#!/bin/sh
# Remove ccwm (CC Workspace Manager, unofficial) for the current user: stop and remove the
# systemd user unit (`ccwm service uninstall`) and ~/.local/bin/ccwm.
# Your ccwm data (configuration, database, state) is KEPT unless you pass --purge, which asks
# for confirmation first. Your projects and Claude Code sessions are never touched.
# Idempotent. Needs no root and runs no privileged command.
#
# Usage: scripts/uninstall.sh [--purge]   (scripts/uninstall.sh --help for details)
set -eu

usage() {
    cat <<'EOF'
Usage: scripts/uninstall.sh [--purge]
       scripts/uninstall.sh -h | --help

Remove ccwm for the current user, without root: stop and remove the systemd user service
ccwm.service, then ~/.local/bin/ccwm. It uses that installed binary (`ccwm service uninstall`).

  --purge     also delete ccwm's data (configuration, database, runtime files): it lists the
              folders first and deletes them only after you type 'yes'
  -h, --help  show this help and exit

Your data, kept unless --purge: ~/.config/ccwm, ~/.local/share/ccwm, $XDG_RUNTIME_DIR/ccwm
(and ~/.local/state/ccwm if an older version created it), or the $XDG_* equivalents. Your
projects and Claude Code sessions are never touched.
EOF
}

die() {
    echo "uninstall.sh: $*" >&2
    exit 1
}

# Usage errors exit 2 with the usage on stderr.
usage_error() {
    echo "uninstall.sh: $*" >&2
    usage >&2
    exit 2
}

purge=
case "${1:-}" in
"") ;;
-h | --help)
    [ "$#" -eq 1 ] || usage_error "--help takes no other argument"
    usage
    exit 0
    ;;
--purge) purge=--purge ;;
-*) usage_error "unknown option '$1'" ;;
*) usage_error "unexpected argument '$1'" ;;
esac
[ "$#" -le 1 ] || usage_error "too many arguments"
[ "$(id -u)" -ne 0 ] || die "run this as your normal user, not as root"
[ -n "${HOME:-}" ] || die "HOME is not set"

dest="$HOME/.local/bin/ccwm"
if [ -x "$dest" ]; then
    # shellcheck disable=SC2086 # $purge is empty or one word
    "$dest" service uninstall $purge
    rm -f "$dest"
    echo "Removed $dest"
else
    echo "$dest is not installed; nothing to remove"
    if [ -n "$purge" ]; then
        die "--purge needs the ccwm binary to locate its data; delete ~/.config/ccwm, ~/.local/share/ccwm and ~/.local/state/ccwm yourself (or the \$XDG_* equivalents)"
    fi
fi
