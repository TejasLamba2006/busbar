#!/usr/bin/env bash
# scripts/provider_check/run.sh <provider-id>... | --all   (--help for the options)
# Linux only: needs unprivileged user namespaces.
exec python3 "$(dirname "$(readlink -f "$0")")/check.py" "$@"
