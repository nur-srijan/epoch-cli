#!/bin/sh
set -eu

REPO="nur-srijan/epoch-cli"
BIN_NAME="epoch"
INSTALL_DIR="${EPOCH_INSTALL_DIR:-${HOME}/.local/bin}"
VERSION="${EPOCH_VERSION:-latest}"

need_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        printf "error: required command '%s' not found\n" "$1" >&2
        exit 1
    fi
}

download() {
    url="$1"
    dest="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --retry 3 -o "$dest" "$url"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$dest" "$url"
    else
        printf "error: either curl or wget is required\n" >&2
        exit 1
    fi
}

sha256_file() {
    file="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$file" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$file" | awk '{print $1}'
    else
        printf "error: sha256sum or shasum is required to verify download checksum\n" >&2
        exit 1
    fi
}

detect_target() {
    os="$(uname -s)"
    arch="$(uname -m)"

    case "$os" in
        Linux)
            case "$arch" in
                x86_64|amd64) printf "x86_64-unknown-linux-gnu" ;;
                aarch64|arm64) printf "aarch64-unknown-linux-gnu" ;;
                *)
                    printf "error: unsupported Linux architecture '%s'\n" "$arch" >&2
                    printf "You can build from source with: cargo install --git https://github.com/%s\n" "$REPO" >&2
                    exit 1
                    ;;
            esac
            ;;
        Darwin)
            case "$arch" in
                arm64|aarch64) printf "aarch64-apple-darwin" ;;
                x86_64|amd64) printf "x86_64-apple-darwin" ;;
                *)
                    printf "error: unsupported macOS architecture '%s'\n" "$arch" >&2
                    exit 1
                    ;;
            esac
            ;;
        *)
            printf "error: unsupported OS '%s' (on Windows, use install.ps1)\n" "$os" >&2
            exit 1
            ;;
    esac
}

main() {
    need_cmd tar
    need_cmd mktemp
    need_cmd awk

    target="$(detect_target)"
    archive="${BIN_NAME}-${target}.tar.gz"

    if [ "$VERSION" = "latest" ]; then
        base_url="https://github.com/${REPO}/releases/latest/download"
    else
        case "$VERSION" in
            v*) tag="$VERSION" ;;
            *) tag="v${VERSION}" ;;
        esac
        base_url="https://github.com/${REPO}/releases/download/${tag}"
    fi

    tmp_dir="$(mktemp -d)"
    trap 'rm -rf "$tmp_dir"' EXIT INT TERM

    printf "Downloading %s (%s)...\n" "$archive" "$VERSION"
    download "${base_url}/${archive}" "${tmp_dir}/${archive}"
    download "${base_url}/SHA256SUMS" "${tmp_dir}/SHA256SUMS"

    expected="$(awk -v f="$archive" '$2 == f || $2 == "*" f { print $1 }' "${tmp_dir}/SHA256SUMS")"
    if [ -z "$expected" ]; then
        printf "error: checksum entry for '%s' not found in SHA256SUMS\n" "$archive" >&2
        exit 1
    fi

    actual="$(sha256_file "${tmp_dir}/${archive}")"
    if [ "$actual" != "$expected" ]; then
        printf "error: SHA-256 checksum mismatch for %s\n" "$archive" >&2
        printf "  expected: %s\n" "$expected" >&2
        printf "  actual:   %s\n" "$actual" >&2
        exit 1
    fi
    printf "Checksum verified (SHA-256).\n"

    tar -xzf "${tmp_dir}/${archive}" -C "$tmp_dir"
    mkdir -p "$INSTALL_DIR"
    install_path="${INSTALL_DIR}/${BIN_NAME}"
    cp "${tmp_dir}/${BIN_NAME}" "$install_path"
    chmod 755 "$install_path"

    printf "Installed %s to %s\n" "$BIN_NAME" "$install_path"

    case ":${PATH}:" in
        *":${INSTALL_DIR}:"*) ;;
        *)
            printf "\nAdd %s to your PATH, for example:\n" "$INSTALL_DIR"
            printf "  export PATH=\"%s:\$PATH\"\n" "$INSTALL_DIR"
            ;;
    esac
}

main "$@"
