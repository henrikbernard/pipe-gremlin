# Builds and checks the Rust engine and the 3D world. The Python app needs no build.
CARGO ?= cargo
PROJECT ?= examples/harbour-bikes

# Only these, such as MODELS="table gremlin". Without it, all of them.
MODELS ?=
BLENDER ?= blender

.PHONY: build open check models look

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
	cd engine && tests/with-postgres.sh $(CARGO) test

# The results are in git, so you only need Blender after changing something in art/.
models:
	$(BLENDER) -b --factory-startup --python-exit-code 1 -P art/build.py -- $(MODELS)

# Takes quick pictures, without changing the models in the world.
look:
	$(BLENDER) -b --factory-startup --python-exit-code 1 -P art/build.py -- $(MODELS) --draft --look $(CURDIR)/art/look

world/node_modules: world/package-lock.json
	cd world && npm ci
	@touch world/node_modules
