# Convenience targets. Everything here is plain cargo underneath.

WASM_TARGET := wasm32-wasip2
HELLO       := examples/hello
DIST        := dist
# Where cargo puts the example's build: its own target directory, unless
# CARGO_TARGET_DIR points elsewhere.
HELLO_WASM  := $(or $(CARGO_TARGET_DIR),$(HELLO)/target)/$(WASM_TARGET)/release/noxerve_example_hello.wasm
# A service that uses its storage spaces, for the runtime's tests.
FILES       := examples/files
FILES_WASM  := $(or $(CARGO_TARGET_DIR),$(FILES)/target)/$(WASM_TARGET)/release/noxerve_example_files.wasm
# Hello, world: π, written with the attribute form of the SDK.
PI          := examples/pi
PI_WASM     := $(or $(CARGO_TARGET_DIR),$(PI)/target)/$(WASM_TARGET)/release/noxerve_example_pi.wasm

.PHONY: quick test check example files pi testdata clean-dist ci ci-watch

# Heavy checks (clippy, tests, the wasm example) run on GitHub Actions; see
# .github/workflows/ci.yml. Locally, `make quick` is usually enough.

BRANCH := $(shell git rev-parse --abbrev-ref HEAD)

# Fast local feedback: formatting and a type check, no tests, no wasm.
quick:
	cargo fmt --all --check
	cargo check --workspace --all-targets

# Run CI for the current branch (it must be pushed) and follow it.
ci:
	gh workflow run ci.yml --ref $(BRANCH)
	sleep 5
	gh run watch $$(gh run list --workflow ci.yml --branch $(BRANCH) --limit 1 --json databaseId -q '.[0].databaseId') --exit-status

# Follow the latest CI run of the current branch.
ci-watch:
	gh run watch $$(gh run list --workflow ci.yml --branch $(BRANCH) --limit 1 --json databaseId -q '.[0].databaseId') --exit-status

test:
	cargo test --workspace

check:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets -- -D warnings

# Build examples/hello as a WebAssembly component and pack it with
# `cargo noxerve pack` (crates/cargo-noxerve).
example:
	cargo build --release --target $(WASM_TARGET) --manifest-path $(HELLO)/Cargo.toml
	cp $(HELLO_WASM) $(HELLO)/service.wasm
	cargo run -q -p cargo-noxerve -- noxerve pack $(HELLO) -o $(DIST)
	cargo run -q -p cargo-noxerve -- noxerve inspect $(DIST)/org.noxerve.example.hello-0.1.0.nox

# Build examples/files and pack it, which checks it against its manifest.
files:
	cargo build --release --target $(WASM_TARGET) --manifest-path $(FILES)/Cargo.toml
	cp $(FILES_WASM) $(FILES)/service.wasm
	cargo run -q -p cargo-noxerve -- noxerve pack $(FILES) -o $(DIST)

# Build examples/pi and pack it. Its laws are declared in its code: packing
# reads them from the component, and the package must carry them.
pi:
	cargo build --release --target $(WASM_TARGET) --manifest-path $(PI)/Cargo.toml
	cp $(PI_WASM) $(PI)/service.wasm
	cargo run -q -p cargo-noxerve -- noxerve pack $(PI) -o $(DIST)
	cargo run -q -p cargo-noxerve -- noxerve inspect $(DIST)/org.noxerve.example.pi-0.1.0.nox | tee $(DIST)/pi.inspect
	grep -q 'example:pi/pi@0.1.0#hello: read-only' $(DIST)/pi.inspect
	grep -q 'example:pi/pi@0.1.0#hits: read-only' $(DIST)/pi.inspect

# Build the components the tests run, from source: none is checked in. Each
# test reads its component from the variable printed here, and is skipped
# without it outside CI.
testdata: example files pi
	cargo build --release --target $(WASM_TARGET) --manifest-path crates/noxerve-runtime/tests/level-one-guest/Cargo.toml
	cargo build --release --target $(WASM_TARGET) --manifest-path crates/cargo-noxerve/tests/laws-guest/Cargo.toml
	cp $(HELLO)/manifest.toml crates/noxerve-runtime/testdata/hello.toml
	cp $(FILES)/manifest.toml crates/noxerve-runtime/testdata/files.toml
	cp $(PI)/manifest.toml crates/noxerve-runtime/testdata/pi.toml
	@echo "export NOXERVE_HELLO_WASM=$(abspath $(HELLO)/service.wasm)"
	@echo "export NOXERVE_FILES_WASM=$(abspath $(FILES)/service.wasm)"
	@echo "export NOXERVE_PI_WASM=$(abspath $(PI)/service.wasm)"
	@echo "export NOXERVE_LEVEL_ONE_WASM=$(abspath crates/noxerve-runtime/tests/level-one-guest/target/$(WASM_TARGET)/release/noxerve_level_one_guest.wasm)"
	@echo "export NOXERVE_LAWS_GUEST=$(abspath $(or $(CARGO_TARGET_DIR),crates/cargo-noxerve/tests/laws-guest/target)/$(WASM_TARGET)/release/noxerve_laws_guest.wasm)"

clean-dist:
	rm -rf $(DIST) $(HELLO)/service.wasm $(FILES)/service.wasm $(PI)/service.wasm
