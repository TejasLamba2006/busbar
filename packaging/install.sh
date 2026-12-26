#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
install_dir="${HOME}/.local/bin"

cargo build --release --manifest-path "${repo_root}/Cargo.toml" -p nr-server
install -d "${install_dir}"
install -m 0755 "${repo_root}/target/release/rs-router" "${install_dir}/rs-router"
printf 'Installed %s\n' "${install_dir}/rs-router"
