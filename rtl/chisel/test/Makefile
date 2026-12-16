# The Chisel library's tests: designs breaking a rule must fail to elaborate, each with its own error; and sequences
# of records breaking a rule of the tracked model must stop the runtime, each with its own violation.
# Run after sourcing Chipyard's env.sh, which provides firtool, with cargo installed for the reader.
#
# The top-level Makefile runs each directory's Rejects and elaborates each Misuse fixture into build/<dir>/misuse, in
# its one sbt session for every elaboration.

EVENTTRACE_DIR := $(abspath ../../..)
BUILD_DIR      := $(abspath build)

# The stamp of that session, which records that every Rejects passed. Asking the top-level Makefile for it reruns the
# session when a Chisel source changed, and does nothing otherwise.
ELABORATED := $(EVENTTRACE_DIR)/build/elaborated

# The reader's command, which Cargo rebuilds when the reader or the trace format changes.
READER_DIR := $(EVENTTRACE_DIR)/reader
EVENTTRACE := $(READER_DIR)/target/release/eventtrace
READER_SOURCES := $(shell find $(READER_DIR)/src $(EVENTTRACE_DIR)/proto -type f) \
	$(addprefix $(READER_DIR)/,build.rs Cargo.toml Cargo.lock)

# The directories whose Misuse fixture violations.cc drives.
VIOLATIONS := collections structures

.PHONY: check check-rejects check-violations clean
check: check-rejects check-violations

check-rejects: $(ELABORATED)

$(ELABORATED): FORCE
	$(MAKE) --no-print-directory -C $(EVENTTRACE_DIR) elaborate
FORCE:

# Elaboration writes the runtime next to the generated header, as for a simulation; only the DPI adapter is left out.
$(BUILD_DIR)/%/violations: %/violations.cc $(ELABORATED)
	$(CXX) -std=c++17 -O2 -Wall -Wextra -Werror -I$(@D)/misuse -o $@ $< $(@D)/misuse/eventtrace_runtime.cc

# Each runs its scenarios and reads their traces back with the reader, and with the manifest the runtime writes beside
# them, as Misuse.eventtrace.json, named after the design's top module.
check-violations: $(foreach d,$(VIOLATIONS),$(BUILD_DIR)/$(d)/violations) $(EVENTTRACE)
	$(foreach d,$(VIOLATIONS),rm -f $(BUILD_DIR)/$(d)/Misuse.eventtrace.json && $(BUILD_DIR)/$(d)/violations \
		"$(EVENTTRACE) dump" $(BUILD_DIR)/$(d)/Misuse.eventtrace.json $(BUILD_DIR)/$(d) &&) true

$(EVENTTRACE): $(READER_SOURCES)
	cargo build --release --quiet --manifest-path $(READER_DIR)/Cargo.toml

clean:
	rm -rf $(BUILD_DIR)
