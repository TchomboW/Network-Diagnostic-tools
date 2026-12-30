# NetworkTools Makefile — Rust engine

RUST_DIR=rust_engine

.PHONY: all build test run clean help rust-build rust-test rust-windows rust-clean go-build go-tui go-test go-run go-clean py-smoke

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

## go-build: Build the Go engine CLI (bin/network_tool-go)
go-build:
	@echo "Building Go engine..."
	go build -o bin/network_tool-go ./cmd
	@echo "Binary: bin/network_tool-go"

## go-tui: Build the Go TUI (build-tagged: -tags tui)
go-tui:
	go build -o bin/ndt-tui -tags tui ./cmd/tui
	@echo "Binary: bin/ndt-tui"

## go-test: Go engine checks — vet + issue rules + utils race suite + Python syntax gate
go-test:
	go vet ./cmd/...
	go test -race ./cmd
	cd utils && go test -race ./...
	python3 -m py_compile network-diagnostic.py

## go-run: One-shot Go diagnostic (pass ARGS, e.g. make go-run ARGS="-once -target example.com")
go-run: go-build
	./bin/network_tool-go $(ARGS)

## go-clean: Remove Go build artifacts
go-clean:
	rm -rf bin

## py-smoke: Run the Python minimal checker once (example.com, 2 probes)
py-smoke:
	python3 network-diagnostic.py example.com --count 2

## rust-clean: Remove Rust build artifacts
rust-clean:
	cd $(RUST_DIR) && cargo clean

## clean: Remove build artifacts
clean: rust-clean go-clean

## help: Show this help message
help:
	@echo "Usage: make [target]"
	@echo ""
	@echo "Targets:"
	@grep -E '^## ' Makefile | sed 's/^## /  /'