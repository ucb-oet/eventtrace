# The Chisel library's tests: designs breaking a rule must fail to elaborate, each with its own error; and sequences
# of records breaking a rule of the tracked model must stop the runtime, each with its own violation.
# Run after sourcing Chipyard's env.sh, which provides firtool, with cargo installed for the reader.

EVENTTRACE_DIR := $(abspath ../../..)
CHIPYARD_DIR   ?= $(abspath $(EVENTTRACE_DIR)/../..)
BUILD_DIR      := $(abspath build)

# Reuse Chipyard's sbt launcher and caches.
SBT ?= java -jar $(CHIPYARD_DIR)/scripts/sbt-launch.jar \
	-Dsbt.ivy.home=$(CHIPYARD_DIR)/.ivy2 \
	-Dsbt.global.base=$(CHIPYARD_DIR)/.sbt \
	-Dsbt.boot.directory=$(CHIPYARD_DIR)/.sbt/boot/ \
	-Dsbt.supershell=false

# Chisel's ChiselStage runs the firtool found here.
export CHISEL_FIRTOOL_PATH ?= $(patsubst %/,%,$(dir $(shell command -v firtool)))

# The library ships the runtime's C++ as resources, through a link to runtime/src that find does not follow.
SCALA_SOURCES := $(shell find $(EVENTTRACE_DIR)/rtl/chisel/src $(EVENTTRACE_DIR)/rtl/runtime/src -type f) \
	$(wildcard */*.scala)

# The reader's command, which Cargo rebuilds when the reader or the trace format changes.
READER_DIR := $(EVENTTRACE_DIR)/reader
EVENTTRACE := $(READER_DIR)/target/release/eventtrace
READER_SOURCES := $(shell find $(READER_DIR)/src $(EVENTTRACE_DIR)/proto -type f) \
	$(addprefix $(READER_DIR)/,build.rs Cargo.toml Cargo.lock)

# The rules each directory's Rejects checks, and the directories whose Misuse fixture violations.cc drives.
REJECTS    := events objects collections structures
VIOLATIONS := collections structures

.PHONY: check check-rejects check-violations clean
check: check-rejects check-violations

check-rejects:
	cd $(EVENTTRACE_DIR) && $(SBT) $(foreach d,$(REJECTS),"tests/runMain eventtrace.tests.$(d).Rejects")

$(BUILD_DIR)/%/misuse/eventtrace_sites.h: $(SCALA_SOURCES) $(EVENTTRACE_DIR)/build.sbt
	rm -rf $(@D)
	cd $(EVENTTRACE_DIR) && $(SBT) "tests/runMain eventtrace.tests.$*.MisuseMain $(@D)/"

# Elaboration writes the runtime next to the generated header, as for a simulation; only the DPI adapter is left out.
$(BUILD_DIR)/%/violations: %/violations.cc $(BUILD_DIR)/%/misuse/eventtrace_sites.h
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
