#!/usr/bin/env bash
set -euo pipefail

# Host helper: runs scripts/install-bazel-macos.sh inside the Anathema macOS VM over SSH.
# Usage: scripts/install-bazel-ssh.sh [ssh_user] [ssh_port] [ssh_key_path]

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_SCRIPT="${SCRIPT_DIR}/install-bazel-macos.sh"

SSH_USER="${1:-${USER}}"
SSH_PORT="${2:-2222}"
SSH_KEY="${3:-${HOME}/.config/kyoide/vm/id_ed25519}"
KNOWN_HOSTS="${HOME}/.config/kyoide/openssh_known_hosts"

mkdir -p "$(dirname "${KNOWN_HOSTS}")"

exec ssh \
  -o BatchMode=yes \
  -o ConnectTimeout=10 \
  -o StrictHostKeyChecking=accept-new \
  -o IdentitiesOnly=yes \
  -o "UserKnownHostsFile=${KNOWN_HOSTS}" \
  -i "${SSH_KEY}" \
  -p "${SSH_PORT}" \
  "${SSH_USER}@127.0.0.1" \
  "BAZEL_VERSION=${BAZEL_VERSION:-9.2.0} BAZEL_SHA256=${BAZEL_SHA256:-14c9bcb01303b38192e0e2895051c1bcf19bf89d7e416f5aeeeb48b6b624cfbf} bash -s" \
  < "${INSTALL_SCRIPT}"
