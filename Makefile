# mentat repository Makefile.
#
#   make test              cargo test (default members)
#   make outdated / fix / upgrades   dependency maintenance
#   make build-fp          release build with frame pointers + debug info (target/prof)
#   make flamegraph ARGS='-d x.db -f load.script'   profile it, pinned to P-cores

.PHONY: test outdated fix upgrades build-fp flamegraph

test:
	cargo test

# --- Maintenance --------------------------------------------------------
upgrades:
	cargo upgrades

outdated:
	for p in $$(dirname $$(ls Cargo.toml */*/Cargo.toml */*/*/Cargo.toml)); do echo $$p; (cd $$p; cargo outdated -R); done

fix:
	$$(for p in $$(dirname $$(ls Cargo.toml */*/Cargo.toml */*/*/Cargo.toml)); do echo $$p; (cd $$p; cargo fix --allow-dirty --broken-code --edition-idioms); done)

# --- Profiling -----------------------------------------------------------
# Frame pointers make `perf --call-graph fp` see whole call stacks; without
# them a profile has self time only. Builds go to their own target dir so the
# normal cache isn't invalidated. Defaults profile the CLI binary; override
# any of these, e.g.
#   make flamegraph ARGS='-d /tmp/x.db -f load.script' OUT=load.svg
#   make flamegraph PKG=mentat_db TEST=tx_scale
# CPUS: the P-cores on the main dev machine (0-5; the rest are E-cores).
PROF_DIR ?= target/prof
PKG ?= mentat_cli
BIN ?= mentat_cli
TEST ?=
ARGS ?=
OUT ?= flamegraph.svg
CPUS ?= 0-5
FREQ ?= 1499
FP_ENV = RUSTFLAGS="-C force-frame-pointers=yes" CARGO_PROFILE_RELEASE_DEBUG=true CARGO_TARGET_DIR=$(PROF_DIR)
PROF_TARGET = $(if $(TEST),--test $(TEST),--bin $(BIN))

build-fp:
	$(FP_ENV) cargo build --release -p $(PKG) $(if $(TEST),--tests,--bins)

# Built first (unpinned), so only the profiled run is pinned to CPUS.
flamegraph: build-fp
	$(FP_ENV) taskset -c $(CPUS) cargo flamegraph -p $(PKG) $(PROF_TARGET) -o $(OUT) \
		-c "record -e cpu-clock -F $(FREQ) --call-graph fp --user-callchains" -- $(ARGS)
