# NetworkTools Makefile — Rust engine

RUST_DIR=rust_engine

.PHONY: all build test run clean help rust-build rust-test rust-windows rust-clean

all: build

## build: Build the Rust engine (native, release)
build: rust-build

## test: Run Rust engine tests + clippy lint gate
test: rust-test

## run: One-shot diagnostic (pass ARGS, e.g. make run ARGS="-t example.com")
run: build
	./$(RUST_DIR)/target/release/network_tool $(ARGS)

## rust-build: Build the Rust engine (native, release)
rust-build:
	@echo "Building Rust engine..."
	cd $(RUST_DIR) && cargo build --release
	@echo "Binary: $(RUST_DIR)/target/release/network_tool"

## rust-test: Rust engine tests + clippy lint gate
rust-test:
	cd $(RUST_DIR) && cargo test && cargo clippy --all-targets -- -D warnings

## rust-windows: Cross-build the portable Windows .exe (static CRT, no install needed)
## Requires: mingw-w64 + `rustup target add x86_64-pc-windows-gnu`
rust-windows:
	cd $(RUST_DIR) && cargo build --release --target x86_64-pc-windows-gnu
	@echo "Binary: $(RUST_DIR)/target/x86_64-pc-windows-gnu/release/network_tool.exe"

## rust-clean: Remove Rust build artifacts
rust-clean:
	cd $(RUST_DIR) && cargo clean

## clean: Remove build artifacts
clean: rust-clean

## help: Show this help message
help:
	@echo "Usage: make [target]"
	@echo ""
	@echo "Targets:"
	@grep -E '^## ' Makefile | sed 's/^## /  /'