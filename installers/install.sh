#!/usr/bin/env sh
set -eu

REPO="${AMADEUS_REPO:-AeternaGate/AMADEUS}"
VERSION="${AMADEUS_VERSION:-latest}"
HOME_DIR="${AMADEUS_HOME:-$HOME/amadeus-home}"
BIN_DIR="$HOME_DIR/bin"
CONFIG_POINTER_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/amadeus"

need_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "error: required command '$1' not found" >&2
        exit 1
    fi
}

compute_sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        echo "error: sha256sum or shasum is required for checksum verification" >&2
        exit 1
    fi
}

need_cmd curl
need_cmd tar
need_cmd mktemp

ARCH="$(uname -m)"
OS="$(uname -s)"
case "${OS}:${ARCH}" in
    Linux:x86_64|Linux:amd64)
        TARGET="x86_64-unknown-linux-gnu"
        ;;
    *)
        echo "error: unsupported platform ${OS}/${ARCH}" >&2
        exit 1
        ;;
esac

ARCHIVE="amadeus-${TARGET}.tar.gz"
if [ "$VERSION" = "latest" ]; then
    BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
    BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

echo "Downloading AMADEUS (${TARGET}) from ${BASE_URL}..."
curl -fsSL "${BASE_URL}/${ARCHIVE}" -o "${TMP_DIR}/${ARCHIVE}"
curl -fsSL "${BASE_URL}/${ARCHIVE}.sha256" -o "${TMP_DIR}/${ARCHIVE}.sha256"

EXPECTED_SHA="$(awk '{print $1}' "${TMP_DIR}/${ARCHIVE}.sha256" | tr '[:upper:]' '[:lower:]')"
ACTUAL_SHA="$(compute_sha256 "${TMP_DIR}/${ARCHIVE}" | tr '[:upper:]' '[:lower:]')"
if [ "$EXPECTED_SHA" != "$ACTUAL_SHA" ]; then
    echo "error: SHA-256 mismatch (expected ${EXPECTED_SHA}, got ${ACTUAL_SHA})" >&2
    exit 1
fi
echo "Verified SHA-256: ${ACTUAL_SHA}"

mkdir -p "$BIN_DIR" "$CONFIG_POINTER_DIR" "${TMP_DIR}/extract"
tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "${TMP_DIR}/extract"

install -m 0755 "${TMP_DIR}/extract/amadeus" "${BIN_DIR}/amadeus"
install -m 0755 "${TMP_DIR}/extract/amadeus-daemon" "${BIN_DIR}/amadeus-daemon"

if [ ! -f "${CONFIG_POINTER_DIR}/home.path" ]; then
    printf '%s\n' "$HOME_DIR" > "${CONFIG_POINTER_DIR}/home.path"
fi

PATH_EXPORT="export PATH=\"${BIN_DIR}:\$PATH\""
for rc in "$HOME/.profile" "$HOME/.bashrc" "$HOME/.zshrc"; do
    if [ -f "$rc" ] && ! grep -F "$BIN_DIR" "$rc" >/dev/null 2>&1; then
        printf '\n%s\n' "$PATH_EXPORT" >> "$rc"
    fi
done

echo "AMADEUS installed to ${BIN_DIR}."
echo "Ensure ${BIN_DIR} is in your PATH, then run: amadeus"
