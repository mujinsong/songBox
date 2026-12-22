#!/usr/bin/env bash
# Source this file to activate all SongBox local toolchains in your current shell:
#   source /root/songBox/activate_env.sh

SONGBOX_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export MOON_HOME="${SONGBOX_ROOT}/.toolchains/moon"
export RUSTUP_HOME="${SONGBOX_ROOT}/.toolchains/rustup"
export CARGO_HOME="${SONGBOX_ROOT}/.toolchains/cargo"
export GOROOT="${SONGBOX_ROOT}/.toolchains/go"
export GOPATH="${SONGBOX_ROOT}/.toolchains/gopath"
export PATH="${MOON_HOME}/bin:${CARGO_HOME}/bin:${GOROOT}/bin:${SONGBOX_ROOT}/.toolchains/binaryen/bin:${SONGBOX_ROOT}/.venv/bin:${PATH}"

echo "SongBox environment activated (MOON_HOME, RUSTUP_HOME, CARGO_HOME, GOROOT, GOPATH, wasm-opt, .venv)."
