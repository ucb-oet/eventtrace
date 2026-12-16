# Shared build for EventTrace examples: build with Verilator, run, and check.
# An example's Makefile sets DUT, its top module, then includes this file.
# Run after sourcing Chipyard's env.sh, which provides firtool and verilator, with cargo installed for the reader.
#
# The top-level Makefile elaborates every example, in one sbt session for all of them, into its RTL_DIR, as
# Chipyard's flow would: the RTL, the sinks' SystemVerilog, the runtime and DPI adapter, and the generated
# eventtrace_sites.h, which carries the manifest that each run writes beside its trace. Each example's main also
# writes the manifest there, for tools outside a run.

EVENTTRACE_DIR := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/../..)
BUILD_DIR      := $(abspath build)
RTL_DIR        := $(BUILD_DIR)/rtl
SIM            := $(BUILD_DIR)/obj_dir/VTestTop

# The stamp of the top-level Makefile's sbt session. Asking that Makefile for it reruns the session when a Chisel
# source changed, and does nothing otherwise.
ELABORATED := $(EVENTTRACE_DIR)/build/elaborated

# The reader's command, which Cargo rebuilds when the reader or the trace format changes.
READER_DIR := $(EVENTTRACE_DIR)/reader
EVENTTRACE := $(READER_DIR)/target/release/eventtrace
READER_SOURCES := $(shell find $(READER_DIR)/src $(EVENTTRACE_DIR)/proto -type f) \
	$(addprefix $(READER_DIR)/,build.rs Cargo.toml Cargo.lock)

# Prints a trace as text, given its bundle.
DUMP := $(EVENTTRACE) dump
# The folder of the run's bundle, its design's manifest and its trace.
BUNDLE := $(BUILD_DIR)/run

.PHONY: check run clean
# Each check reads the manifest first, then the trace as text.
check: $(BUILD_DIR)/run.log
	awk -f check.awk $(BUNDLE)/$(DUT).eventtrace.json $<

run: $(BUILD_DIR)/run.log

# The run's bundle: the runtime creates the folder and writes the design's manifest beside the trace, as
# $(DUT).eventtrace.json, since the design is named after its top module.
$(BUNDLE)/run.etbf: $(SIM)
	rm -rf $(BUNDLE)
	$(SIM) +eventtrace=$@

$(BUILD_DIR)/run.log: $(BUNDLE)/run.etbf $(EVENTTRACE)
	$(DUMP) $(BUNDLE) > $@

$(EVENTTRACE): $(READER_SOURCES)
	cargo build --release --quiet --manifest-path $(READER_DIR)/Cargo.toml

$(ELABORATED): FORCE
	$(MAKE) --no-print-directory -C $(EVENTTRACE_DIR) elaborate
FORCE:

# Verilator 5.022 intermittently aborts with "attempted to destroy locked Thread Pool" when
# verilation itself runs multithreaded (-j 0), so only the C++ build is parallel.
$(SIM): $(ELABORATED) TestTop.sv
	verilator --main --timing --cc --exe --build --build-jobs 0 --verilate-jobs 1 -Wno-fatal \
		--top-module TestTop -Mdir $(BUILD_DIR)/obj_dir -CFLAGS "-I$(RTL_DIR)" \
		TestTop.sv $(RTL_DIR)/*.sv $(RTL_DIR)/*.cc

clean:
	rm -rf $(BUILD_DIR)
