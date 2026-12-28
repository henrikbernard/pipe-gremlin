# Builds and checks the Rust engine and the 3D world.
CARGO ?= cargo
PROJECT ?= examples/harbour-bikes

# Only these, such as MODELS="table gremlin". Without it, all of them.
MODELS ?=
BLENDER ?= blender

.PHONY: build open check download models look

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
	node --test download/*.test.mjs
	cd engine && tests/with-postgres.sh $(CARGO) test --no-fail-fast

# What a release has for this kind of computer, in engine/target/download/files. On Linux it needs Docker.
download: world/node_modules
	cd world && npm run build
	download/build.sh engine/target/download/program
	node download/licenses.mjs engine/target/download/licenses
	rm -rf engine/target/download/files
	node download/pack.mjs engine/target/download/files engine/target/download/licenses here=engine/target/download/program
	download/try.sh engine/target/download/files

# The results are in git, so you only need Blender after changing something in art/.
models:
	$(BLENDER) -b --factory-startup --python-exit-code 1 -P art/build.py -- $(MODELS)

# Takes quick pictures, without changing the models in the world.
look:
	$(BLENDER) -b --factory-startup --python-exit-code 1 -P art/build.py -- $(MODELS) --draft --look $(CURDIR)/art/look

world/node_modules: world/package-lock.json
	cd world && npm ci
	@touch world/node_modules
