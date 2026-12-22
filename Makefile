# Builds and checks the Rust engine and the 3D world. The Python app needs no build.
CARGO ?= cargo
PROJECT ?= examples/harbour-bikes

.PHONY: build open check

build: world/node_modules
	cd world && npm run build
	cd engine && $(CARGO) build --release
	@echo "Ready: engine/target/release/gremlin"

open: build
	engine/target/release/gremlin open $(PROJECT)

check: world/node_modules
	cd world && npm run build && npm test
	cd engine && $(CARGO) fmt --check
	cd engine && $(CARGO) clippy --all-targets -- -D warnings
	cd engine && $(CARGO) test

world/node_modules: world/package-lock.json
	cd world && npm ci
	@touch world/node_modules
