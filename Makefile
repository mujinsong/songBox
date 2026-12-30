ROOT := $(CURDIR)
export MOON_HOME := $(ROOT)/.toolchains/moon
export RUSTUP_HOME := $(ROOT)/.toolchains/rustup
export CARGO_HOME := $(ROOT)/.toolchains/cargo
export GOROOT := $(ROOT)/.toolchains/go
export GOPATH := $(ROOT)/.toolchains/gopath
export PATH := $(MOON_HOME)/bin:$(CARGO_HOME)/bin:$(GOROOT)/bin:$(ROOT)/.toolchains/binaryen/bin:$(ROOT)/.venv/bin:$(PATH)

FINRISK_WASM := moonbit/guest-sdk/target/wasm/release/build/finrisk_env/finrisk_env.wasm

.PHONY: moon-build rust-build py-install wheel test bench

moon-build:
	cd moonbit/guest-sdk && moon check --target wasm && moon info --target wasm && moon build --target wasm --release --target-dir target
	@if command -v wasm-opt >/dev/null 2>&1; then \
		wasm-opt --all-features -O3 $(FINRISK_WASM) -o $(FINRISK_WASM); \
	fi
	@mkdir -p artifacts && cp $(FINRISK_WASM) artifacts/finrisk_env.wasm
	@mkdir -p sdk/python/songbox/assets/finrisk sdk/python/songbox/assets/ecommerce
	@cp artifacts/finrisk_env.wasm sdk/python/songbox/assets/finrisk/finrisk_env.wasm
	@cp moonbit/guest-sdk/src/finrisk_env/SKILL.md sdk/python/songbox/assets/finrisk/SKILL.md
	@cp examples/ecommerce_refund_env.yaml sdk/python/songbox/assets/ecommerce/ecommerce_refund_env.yaml
	cd moonbit/codemode-workspace && moon check --target wasm && moon build --target wasm --release --target-dir target

rust-build:
	cargo build --workspace --release --offline

py-install: rust-build
	cp target/release/lib_native.so sdk/python/songbox/_native.abi3.so
	$(ROOT)/.venv/bin/pip install --no-deps --no-build-isolation -e sdk/python

wheel: rust-build
	cp target/release/lib_native.so sdk/python/songbox/_native.abi3.so
	$(ROOT)/.venv/bin/python -m build --no-isolation --wheel --outdir dist sdk/python

test: moon-build py-install
	cd moonbit/guest-sdk && moon test --target wasm
	cargo test --workspace --release --offline
	$(ROOT)/.venv/bin/pytest -v sdk/python/tests
	cd sdk/go && CGO_ENABLED=1 go test -count=1 -v ./...

bench: py-install
	$(ROOT)/.venv/bin/python benchmarks/run_benchmark.py
