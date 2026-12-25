# mentat repository Makefile.
#
#   make test              cargo test (default members)
#   make test-ephyra       property tests of crates/datalog (a few minutes)
#   make ephyra-campaign   the same for longer, with other seeds
#   make fuzz              odd inputs for its parser and index (a minute)
#   make outdated / fix / upgrades   dependency maintenance
#   make build-fp          release build with frame pointers + debug info (target/prof)
#   make flamegraph ARGS='-d x.db -f load.script'   profile it, pinned to P-cores

.PHONY: test test-ephyra ephyra-campaign fuzz fuzz-build fuzz-replay fuzz-keep fuzz-coverage outdated fix upgrades build-fp flamegraph

test:
	cargo test

# --- Property tests -----------------------------------------------------
# crates/datalog-ephyra is a workspace of its own with its own lockfile and
# profile, so nothing else builds Ephyra. It shares target/ (target/ephyra).
# On 6 CPUs and with 8 GB, unless you say otherwise (tools/limit.sh):
#   LIMIT_CPUS=2 LIMIT_MEM=4G make test-ephyra
#   make ephyra-campaign EPHYRA_SEED=7 EPHYRA_BUDGET_MS=3600000
#   make ephyra-campaign EPHYRA_FILTER=histories
EPHYRA_SEED ?= 1
EPHYRA_BUDGET_MS ?= 600000
EPHYRA_FAILURES ?= 20
EPHYRA_FILTER ?= match_the_reference through_many_writes
LIMIT = $(CURDIR)/tools/limit.sh
EPHYRA_CARGO = cd crates/datalog-ephyra && CARGO_TARGET_DIR=$(CURDIR)/target

test-ephyra:
	cd crates/datalog-ephyra && cargo fmt --check
	$(EPHYRA_CARGO) $(LIMIT) cargo clippy --locked --profile ephyra --all-targets -- -D warnings
	$(EPHYRA_CARGO) $(LIMIT) cargo test --locked --profile ephyra

# Each property gets the whole budget, and they run at the same time.
ephyra-campaign:
	$(EPHYRA_CARGO) EPHYRA_SEED=$(EPHYRA_SEED) EPHYRA_BUDGET_MS=$(EPHYRA_BUDGET_MS) \
		EPHYRA_FAILURES=$(EPHYRA_FAILURES) EPHYRA_TESTS=1000000000 \
		$(LIMIT) cargo test --locked --profile ephyra -- $(EPHYRA_FILTER) --nocapture

# --- Fuzzing ------------------------------------------------------------
# crates/datalog/fuzz, with the stable compiler: `--sanitizer none`, as the
# others need nightly. See the README there.
#   make fuzz FUZZ_SECONDS=3600
#   make fuzz-replay       only the inputs that are known already
#   make fuzz-keep         add inputs from corpus/ to known/ if they reach something new
FUZZ_SECONDS ?= 60
FUZZ_TARGET = $(shell rustc -vV | sed -n "s/^host: //p")
FUZZ_TARGETS = parse values blocks find
FUZZ_DIR = crates/datalog/fuzz
FUZZ_ARGS = -timeout=5 -max_total_time=$(FUZZ_SECONDS) -print_final_stats=1
FUZZ_BIN = $(CURDIR)/target/fuzz/$(FUZZ_TARGET)/release

fuzz: fuzz-build
	$(LIMIT) $(MAKE) --no-print-directory -j4 -k $(FUZZ_TARGETS:%=fuzz-%)

fuzz-replay: fuzz-build
	$(LIMIT) $(MAKE) --no-print-directory -k $(FUZZ_TARGETS:%=replay-%)

fuzz-keep: fuzz-build
	$(LIMIT) $(MAKE) --no-print-directory -j4 -k $(FUZZ_TARGETS:%=keep-%)

fuzz-build:
	cd $(FUZZ_DIR) && cargo fmt --check
	cd crates/datalog && $(LIMIT) cargo fuzz build --sanitizer none --target $(FUZZ_TARGET) --target-dir $(CURDIR)/target/fuzz
	cd $(FUZZ_DIR) && mkdir -p artifacts $(FUZZ_TARGETS:%=corpus/%) $(FUZZ_TARGETS:%=known/%)
	cd $(FUZZ_DIR) && split -a 3 -l 1 seeds/parse.txt corpus/parse/seed-

fuzz-parse: FUZZ_ARGS += -dict=parse.dict -max_len=4096
fuzz-values: FUZZ_ARGS += -max_len=64
fuzz-find: FUZZ_ARGS += -dict=find.dict -max_len=400

# Where inputs come from. New ones go to the first.
FUZZ_FROM = corpus/$* known/$* $(patsubst $(FUZZ_DIR)/%,%,$(wildcard $(FUZZ_DIR)/seeds/$* $(FUZZ_DIR)/regressions/$*))

.PHONY: $(FUZZ_TARGETS:%=fuzz-%) $(FUZZ_TARGETS:%=replay-%) $(FUZZ_TARGETS:%=keep-%)
$(FUZZ_TARGETS:%=fuzz-%): fuzz-%:
	cd $(FUZZ_DIR) && $(FUZZ_BIN)/$* $(FUZZ_FROM) -artifact_prefix=artifacts/$*- $(FUZZ_ARGS)

$(FUZZ_TARGETS:%=replay-%): replay-%:
	cd $(FUZZ_DIR) && $(FUZZ_BIN)/$* $(FUZZ_FROM) -artifact_prefix=artifacts/$*- -timeout=5 -runs=0

$(FUZZ_TARGETS:%=keep-%): keep-%:
	cd $(FUZZ_DIR) && $(FUZZ_BIN)/$* -merge=1 -timeout=5 known/$* corpus/$*

# Which lines the inputs in corpus/ and seeds/ reach: a summary, and pages in
# target/fuzz-cov/html. Needs `rustup component add llvm-tools`. Not `cargo fuzz
# coverage`, which starts a process for each of thousands of inputs.
COV = $(CURDIR)/target/fuzz-cov
COV_BIN = $(COV)/$(FUZZ_TARGET)/release
COV_OF = $(COV_BIN)/parse $(patsubst %,-object $(COV_BIN)/%,$(filter-out parse,$(FUZZ_TARGETS))) \
	-instr-profile=$(COV)/all.profdata $(patsubst %,$(CURDIR)/crates/datalog/src/%.rs,parse types search)
LLVM = $(shell rustc --print sysroot)/lib/rustlib/$(FUZZ_TARGET)/bin

fuzz-coverage:
	cd $(FUZZ_DIR) && mkdir -p $(FUZZ_TARGETS:%=corpus/%) $(FUZZ_TARGETS:%=known/%) && CARGO_TARGET_DIR=$(COV) \
		CARGO_PROFILE_RELEASE_DEBUG=false RUSTFLAGS="-C instrument-coverage --cfg fuzzing" \
		$(LIMIT) cargo build --release --locked --target $(FUZZ_TARGET) --bins
	cd $(FUZZ_DIR) && for t in $(FUZZ_TARGETS); do \
		LLVM_PROFILE_FILE=$(COV)/$$t.profraw $(COV_BIN)/$$t -runs=0 corpus/$$t known/$$t \
			$$(ls -d seeds/$$t regressions/$$t 2>/dev/null) 2>/dev/null || exit 1; done
	$(LLVM)/llvm-profdata merge -sparse $(FUZZ_TARGETS:%=$(COV)/%.profraw) -o $(COV)/all.profdata
	$(LLVM)/llvm-cov show $(COV_OF) -format=html -output-dir=$(COV)/html
	$(LLVM)/llvm-cov report $(COV_OF)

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
