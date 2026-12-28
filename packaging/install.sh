#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
install_dir="${HOME}/.local/bin"

cargo build --release --manifest-path "${repo_root}/Cargo.toml" -p busbar-server
install -d "${install_dir}"
install -m 0755 "${repo_root}/target/release/busbar" "${install_dir}/busbar"
printf 'Installed %s\n' "${install_dir}/busbar"
