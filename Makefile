# NetworkTools Makefile

# Variables
GO=go
BUILD_DIR=bin
BINARY_NAME=network_tool
MAIN_PACKAGE=./cmd
RUST_DIR=rust_engine

.PHONY: all build test clean run help rust-build rust-test rust-windows rust-cross-windows rust-clean

all: build

## build: Compile the Go binary
build:
	@echo "Building $(BINARY_NAME)..."
	@mkdir -p $(BUILD_DIR)
	$(GO) build -o $(BUILD_DIR)/$(BINARY_NAME) $(MAIN_PACKAGE)
	@echo "Build complete: $(BUILD_DIR)/$(BINARY_NAME)"

## run: Run the Go tool (requires sudo for ICMP/Raw Sockets)
run: build
	@echo "Running $(BINARY_NAME)..."
	@sudo ./$(BUILD_DIR)/$(BINARY_NAME)

## test: Run all Go tests
test:
	@echo "Running tests..."
	$(GO) test -v ./...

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

## rust-cross-windows: alias kept for clarity (same as rust-windows)
rust-cross-windows: rust-windows

## rust-clean: Remove Rust build artifacts
rust-clean:
	cd $(RUST_DIR) && cargo clean

## clean: Remove build artifacts
clean:
	@echo "Cleaning up..."
	rm -rf $(BUILD_DIR)
	@echo "Clean complete."

## help: Show this help message
help:
	@echo "Usage: make [target]"
	@echo ""
	@echo "Targets:"
	@grep -E '^## ' Makefile | sed 's/^## /  /'