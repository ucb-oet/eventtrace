# The reader's command, EVENTTRACE, which Cargo rebuilds when the reader or the trace format changes. A Makefile that
# reads traces back includes this file, before its own rules.
READER_DIR     := $(abspath $(dir $(lastword $(MAKEFILE_LIST))))
EVENTTRACE     := $(READER_DIR)/target/release/eventtrace
READER_SOURCES := $(shell find $(READER_DIR)/src $(READER_DIR)/../proto -type f) \
	$(addprefix $(READER_DIR)/,build.rs Cargo.toml Cargo.lock)

$(EVENTTRACE): $(READER_SOURCES)
	cargo build --release --quiet --manifest-path $(READER_DIR)/Cargo.toml

# The default goal is the including Makefile's first target, not the reader.
.DEFAULT_GOAL :=
