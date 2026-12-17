# EventTrace's tests in two tiers. Run after sourcing Chipyard's env.sh, which provides firtool, Verilator, and protoc,
# with cargo installed. They also run outside Chipyard, as CI runs them: with Verilator, protoc, cargo, a JDK of
# version 20 or lower (17 in CI), and sbt passed as SBT=sbt; Chisel's resolver fetches firtool when none is on PATH.
# `make test` runs the fast tier, on every change; `make test-full` adds the checks of paths that rarely change, before
# a merge. Both run in parallel, JOBS at a time, one per core by default. Every Chisel
# elaboration, and every design that must fail to elaborate, runs here in one sbt session; the suites' own Makefiles,
# which can still run one suite alone, ask this one for it.

CHIPYARD_DIR ?= $(abspath ../..)
BUILD_DIR    := $(abspath build)
JOBS         ?= $(shell nproc)

# Reuse Chipyard's sbt launcher and caches.
SBT ?= java -jar $(CHIPYARD_DIR)/scripts/sbt-launch.jar \
	-Dsbt.ivy.home=$(CHIPYARD_DIR)/.ivy2 \
	-Dsbt.global.base=$(CHIPYARD_DIR)/.sbt \
	-Dsbt.boot.directory=$(CHIPYARD_DIR)/.sbt/boot/ \
	-Dsbt.supershell=false

# Chisel's ChiselStage runs the firtool found here. Without one on PATH, Chisel's resolver fetches its own.
FIRTOOL := $(shell command -v firtool)
ifneq ($(FIRTOOL),)
export CHISEL_FIRTOOL_PATH ?= $(patsubst %/,%,$(dir $(FIRTOOL)))
endif

# Every input of an elaboration. The Chisel library ships the runtime's C++ as resources, through a link to
# runtime/src that find does not follow.
SCALA_SOURCES := $(shell find rtl/chisel/src rtl/runtime/src rtl/examples/*/src -type f) \
	$(wildcard rtl/chisel/test/*/*.scala) build.sbt project/build.properties

# The examples, each the sbt project of its name, whose Main elaborates it into its build/rtl; the test directories
# whose MisuseMain elaborates the fixture their violations.cc drives; and those whose Rejects must each fail to
# elaborate with its own error.
EXAMPLES := stage1 collections structures
MISUSE   := collections structures
REJECTS  := events objects collections structures

# The reader's command, which every suite that reads a trace back uses.
EVENTTRACE     := $(abspath reader/target/release/eventtrace)
READER_SOURCES := $(shell find reader/src proto -type f) $(addprefix reader/,build.rs Cargo.toml Cargo.lock)

# Runs the Python producer's tests as built, then with python -O, which skips its value checks.
PYTHON_TESTS := PYTHONPATH=software/python EVENTTRACE_BIN=$(EVENTTRACE) python3

.PHONY: test test-full fast full elaborate clean
test:
	@$(MAKE) --no-print-directory -j$(JOBS) --output-sync=target fast

test-full:
	@$(MAKE) --no-print-directory -j$(JOBS) --output-sync=target full

# The fast tier, and the full tier: the fast tier, a Chisel build without tracing, an SV build without OET_ENABLE, and
# the Rust producer's release build, which skips its value checks.
fast: runtime systemverilog chisel stage1 collections structures python rust reader
full: fast disabled sv-off rust-release

# The one sbt session. Each design is elaborated into an empty directory, since its simulator build compiles every
# file there. The stamp records that every elaboration and every Rejects passed. A suite's clean removes what was
# elaborated for it, which reruns the session.
ELABORATED := $(BUILD_DIR)/elaborated
GENERATED  := $(foreach e,$(EXAMPLES),rtl/examples/$(e)/build/rtl/eventtrace_sites.h) \
	$(foreach d,$(MISUSE),rtl/chisel/test/build/$(d)/misuse/eventtrace_sites.h)
elaborate: $(ELABORATED)
$(ELABORATED): $(SCALA_SOURCES) $(if $(filter-out $(wildcard $(GENERATED)),$(GENERATED)),FORCE)
	rm -rf $(foreach e,$(EXAMPLES),rtl/examples/$(e)/build/rtl) $(foreach d,$(MISUSE),rtl/chisel/test/build/$(d)/misuse)
	$(SBT) $(foreach e,$(EXAMPLES),"$(e)/runMain eventtrace.examples.$(e).Main $(abspath rtl/examples/$(e)/build/rtl)/") \
		$(foreach d,$(MISUSE),"tests/runMain eventtrace.tests.$(d).MisuseMain $(abspath rtl/chisel/test/build/$(d)/misuse)/") \
		$(foreach d,$(REJECTS),"tests/runMain eventtrace.tests.$(d).Rejects")
	@mkdir -p $(@D) && touch $@

FORCE:

$(EVENTTRACE): $(READER_SOURCES)
	cargo build --release --quiet --manifest-path reader/Cargo.toml

.PHONY: runtime systemverilog chisel stage1 collections structures python rust reader disabled sv-off rust-release
runtime:
	$(MAKE) -C rtl/runtime test

systemverilog: $(EVENTTRACE)
	$(MAKE) -C rtl/systemverilog test

chisel: $(ELABORATED) $(EVENTTRACE)
	$(MAKE) -C rtl/chisel/test check

stage1: $(ELABORATED) $(EVENTTRACE)
	$(MAKE) -C rtl/examples/stage1 check

# collections and structures check their SystemVerilog versions with the same check.awk.
collections: $(ELABORATED) $(EVENTTRACE)
	$(MAKE) -C rtl/examples/collections check check-sv

structures: $(ELABORATED) $(EVENTTRACE)
	$(MAKE) -C rtl/examples/structures check check-sv

# The reader's own tests, on traces they build byte by byte.
reader:
	cargo test --quiet --manifest-path reader/Cargo.toml

python: $(EVENTTRACE)
	$(PYTHON_TESTS) -m unittest discover -s software/python/tests
	$(PYTHON_TESTS) -O -m unittest discover -s software/python/tests

rust:
	cargo test --quiet --manifest-path software/rust/Cargo.toml

# With tracing left off, stage1 must elaborate no sinks. Its sbt session waits for the shared one, which owns the
# build while it runs.
DISABLED := $(BUILD_DIR)/disabled
disabled: $(DISABLED)
$(DISABLED): $(SCALA_SOURCES) $(ELABORATED)
	$(SBT) "stage1/runMain eventtrace.examples.stage1.Disabled"
	@touch $@

sv-off:
	$(MAKE) -C rtl/examples/collections check-sv-off

rust-release:
	cargo test --quiet --release --manifest-path software/rust/Cargo.toml --test record

clean:
	rm -rf $(BUILD_DIR)
	$(MAKE) -C rtl/runtime clean
	$(MAKE) -C rtl/systemverilog clean
	$(MAKE) -C rtl/chisel/test clean
	$(foreach e,$(EXAMPLES),$(MAKE) -C rtl/examples/$(e) clean &&) true
