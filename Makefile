# mentat repository Makefile.
#
#   make test              cargo test (default members)
#   make test-ephyra       property tests of crates/datalog (about a minute)
#   make ephyra-campaign   the same for longer, with other seeds
#   make outdated / fix / upgrades   dependency maintenance
#   make build-fp          release build with frame pointers + debug info (target/prof)
#   make flamegraph ARGS='-d x.db -f load.script'   profile it, pinned to P-cores

.PHONY: test test-ephyra ephyra-campaign outdated fix upgrades build-fp flamegraph

test:
	cargo test

# --- Property tests -----------------------------------------------------
# crates/datalog-ephyra is a workspace of its own with its own lockfile and
# profile, so nothing else builds Ephyra. It shares target/ (target/ephyra).
#   make ephyra-campaign EPHYRA_SEED=7 EPHYRA_BUDGET_MS=3600000
#   make ephyra-campaign EPHYRA_FILTER=histories
EPHYRA_SEED ?= 1
EPHYRA_BUDGET_MS ?= 600000
EPHYRA_FAILURES ?= 20
EPHYRA_FILTER ?= match_the_reference
EPHYRA_CARGO = cd crates/datalog-ephyra && CARGO_TARGET_DIR=$(CURDIR)/target

test-ephyra:
	cd crates/datalog-ephyra && cargo fmt --check
	$(EPHYRA_CARGO) cargo clippy --locked --profile ephyra --all-targets -- -D warnings
	$(EPHYRA_CARGO) cargo test --locked --profile ephyra

# Each property gets the whole budget, and they run at the same time.
ephyra-campaign:
	$(EPHYRA_CARGO) EPHYRA_SEED=$(EPHYRA_SEED) EPHYRA_BUDGET_MS=$(EPHYRA_BUDGET_MS) \
		EPHYRA_FAILURES=$(EPHYRA_FAILURES) EPHYRA_TESTS=1000000000 \
		cargo test --locked --profile ephyra -- $(EPHYRA_FILTER) --nocapture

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
