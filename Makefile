# Convenience targets. Everything here is plain cargo underneath.

WASM_TARGET := wasm32-wasip2
HELLO       := examples/hello
DIST        := dist

.PHONY: test check example clean-dist

test:
	cargo test --workspace

check:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets -- -D warnings

# Build examples/hello as a WebAssembly component and pack it.
example:
	cargo build --release --target $(WASM_TARGET) --manifest-path $(HELLO)/Cargo.toml
	cp $(HELLO)/target/$(WASM_TARGET)/release/noxerve_example_hello.wasm $(HELLO)/service.wasm
	cargo run -q -p noxerve-cli -- pack $(HELLO) -o $(DIST)
	cargo run -q -p noxerve-cli -- inspect $(DIST)/org.noxerve.example.hello-0.1.0.nox.tar.zst

clean-dist:
	rm -rf $(DIST) $(HELLO)/service.wasm
