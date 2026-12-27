#!/bin/sh
# POSIX wrapper executed inside WSL2 by `WindowsWslEnvironment`.
# Places the target command into its own session/process group via `setsid`,
# records the guest PGID in `<pgid_file>`, and execs the command so KyoIDE
# can cleanly terminate the entire guest process tree (`kill -TERM -<pgid>`).
set -eu

if [ "$#" -lt 2 ]; then
    echo "usage: wsl-exec-wrapper.sh <pgid_file> <command> [args...]" >&2
    exit 64
fi

PGID_FILE="$1"
shift

mkdir -p "$(dirname "$PGID_FILE")"
printf '%s\n' "$$" > "$PGID_FILE"

cleanup() {
    rm -f "$PGID_FILE"
}
trap cleanup EXIT

if command -v setsid >/dev/null 2>&1; then
    exec setsid "$@"
else
    exec "$@"
fi
