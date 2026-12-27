#!/usr/bin/env bash
set -euo pipefail

# Installs Bazel (darwin-x86_64) into ~/.local/bin/bazel inside the Anathema macOS VM.
# No sudo required. Defaults match KyoGram/versions.json (Bazel 9.2.0).

BAZEL_VERSION="${BAZEL_VERSION:-9.2.0}"
BAZEL_ARCH="${BAZEL_ARCH:-darwin-x86_64}"
BAZEL_SHA256="${BAZEL_SHA256:-14c9bcb01303b38192e0e2895051c1bcf19bf89d7e416f5aeeeb48b6b624cfbf}"
BAZEL_URL="https://github.com/bazelbuild/bazel/releases/download/${BAZEL_VERSION}/bazel-${BAZEL_VERSION}-${BAZEL_ARCH}"

BIN_DIR="${HOME}/.local/bin"
TMP_FILE="${BIN_DIR}/bazel.tmp.$$"
DEST_FILE="${BIN_DIR}/bazel"

mkdir -p "${BIN_DIR}"
trap 'rm -f "${TMP_FILE}"' EXIT

echo "Downloading Bazel ${BAZEL_VERSION} (${BAZEL_ARCH})..."
curl -fL --retry 3 --connect-timeout 20 -o "${TMP_FILE}" "${BAZEL_URL}"

if [[ -n "${BAZEL_SHA256}" ]]; then
  echo "Verifying SHA-256..."
  ACTUAL_SHA="$(shasum -a 256 "${TMP_FILE}" | awk '{print $1}')"
  if [[ "${ACTUAL_SHA}" != "${BAZEL_SHA256}" ]]; then
    echo "SHA-256 mismatch: expected ${BAZEL_SHA256}, got ${ACTUAL_SHA}" >&2
    exit 1
  fi
fi

chmod +x "${TMP_FILE}"
mv -f "${TMP_FILE}" "${DEST_FILE}"

# Ensure ~/.local/bin is on PATH for future zsh sessions.
PATH_LINE='export PATH="$HOME/.local/bin:$PATH"'
for RC in "${HOME}/.zprofile" "${HOME}/.zshrc"; do
  touch "${RC}"
  if ! grep -qF '.local/bin' "${RC}"; then
    printf '\n%s\n' "${PATH_LINE}" >> "${RC}"
  fi
done

"${DEST_FILE}" --version
