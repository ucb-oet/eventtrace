# Builds and runs the C++ library's tests, which need no simulator. The library, oet, is C++20; it builds on the
# runtime in ../runtime/src, which it shares with the Chisel flow.
BUILD_DIR   := build
RUNTIME_SRC := ../runtime/src
CXXFLAGS    := -std=c++20 -O2 -Wall -Wextra -Werror -I. -I$(RUNTIME_SRC)
HEADERS     := oet.h $(wildcard oet/*.h src/*.h) $(RUNTIME_SRC)/eventtrace_runtime.h $(RUNTIME_SRC)/eventtrace_tracker.h

# The library's objects, compiled once and linked into every test. Only emit.cc reads EVENTTRACE_UNCHECKED, so the
# unchecked build swaps in its own emit object.
LIB_O       := $(patsubst src/%.cc,$(BUILD_DIR)/%.o,$(wildcard src/*.cc)) $(BUILD_DIR)/eventtrace_runtime.o
UNCHECKED_O := $(filter-out $(BUILD_DIR)/emit.o,$(LIB_O)) $(BUILD_DIR)/emit_unchecked.o

# The reader, which the library's test reads its trace back with.
READER_DIR := ../../reader
EVENTTRACE := $(READER_DIR)/target/release/eventtrace
READER_SOURCES := $(shell find $(READER_DIR)/src ../../proto -type f) \
	$(addprefix $(READER_DIR)/,build.rs Cargo.toml Cargo.lock)

.PHONY: test clean
# oet_test runs as the library is built by default, checking each record, and with EVENTTRACE_UNCHECKED.
test: $(BUILD_DIR)/oet_test $(BUILD_DIR)/oet_test_unchecked $(EVENTTRACE) oet-rejects
	$(BUILD_DIR)/oet_test $(EVENTTRACE)
	$(BUILD_DIR)/oet_test_unchecked $(EVENTTRACE)

# Each case of oet_rejects.cc must stop the run, when the trace opens, with the message it names.
REJECT_CASES := 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20
.PHONY: oet-rejects
oet-rejects: $(addprefix $(BUILD_DIR)/oet_reject_,$(REJECT_CASES))
	@for n in $(REJECT_CASES); do \
	  out=$$($(BUILD_DIR)/oet_reject_$$n 2>&1); \
	  want=$$(printf '%s\n' "$$out" | sed -n 's/^expect: //p'); \
	  got=$$(printf '%s\n' "$$out" | sed -n 's/^eventtrace: //p'); \
	  if [ -z "$$got" ] || [ "$$got" != "$$want" ]; then echo "FAIL: case $$n: $$out"; exit 1; fi; \
	done; echo "PASS: $(words $(REJECT_CASES)) declarations breaking a rule each stop the run with its message when the trace opens"

$(BUILD_DIR)/%.o: src/%.cc $(HEADERS)
	@mkdir -p $(BUILD_DIR)
	$(CXX) $(CXXFLAGS) -c -o $@ $<

$(BUILD_DIR)/emit_unchecked.o: src/emit.cc $(HEADERS)
	@mkdir -p $(BUILD_DIR)
	$(CXX) $(CXXFLAGS) -DEVENTTRACE_UNCHECKED -c -o $@ $<

$(BUILD_DIR)/eventtrace_runtime.o: $(RUNTIME_SRC)/eventtrace_runtime.cc $(HEADERS)
	@mkdir -p $(BUILD_DIR)
	$(CXX) $(CXXFLAGS) -c -o $@ $<

$(BUILD_DIR)/oet_reject_%: test/oet_rejects.cc $(LIB_O) $(HEADERS)
	$(CXX) $(CXXFLAGS) -DCASE=$* -o $@ test/oet_rejects.cc $(LIB_O)

$(BUILD_DIR)/oet_test: test/oet_test.cc $(LIB_O) $(HEADERS)
	$(CXX) $(CXXFLAGS) -o $@ test/oet_test.cc $(LIB_O)

$(BUILD_DIR)/oet_test_unchecked: test/oet_test.cc $(UNCHECKED_O) $(HEADERS)
	$(CXX) $(CXXFLAGS) -DEVENTTRACE_UNCHECKED -o $@ test/oet_test.cc $(UNCHECKED_O)

$(EVENTTRACE): $(READER_SOURCES)
	cargo build --release --quiet --manifest-path $(READER_DIR)/Cargo.toml

clean:
	rm -rf $(BUILD_DIR)
