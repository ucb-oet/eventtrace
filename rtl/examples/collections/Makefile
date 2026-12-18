# Collections: a pipeline tracked through queries on one collection.
DUT := Pipeline

include ../common.mk

# A recording window writes the full run's events from the cycle where its start trigger fires through the cycle where
# its stop trigger fires, which counts only events from the start, less those of the objects created before it: an
# object's first record in the full run is its create, so an object first named before the start is left out, with
# its waits' ends. Event IDs count from the window's first event, so they, and the IDs by which ends name their waits'
# begins, are left out of the comparison. The window's run is a bundle of its own.
WINDOW_START := event:instruction.writeback,result=7,stage=Writeback
WINDOW_STOP  := event:instruction.squash
$(BUILD_DIR)/window/window.etbf: $(SIM)
	rm -rf $(BUILD_DIR)/window
	$(SIM) +eventtrace=$@ +eventtrace_start=$(WINDOW_START) +eventtrace_stop=$(WINDOW_STOP)

.PHONY: check-window
check: check-window
check-window: $(BUILD_DIR)/run.log $(BUILD_DIR)/window/window.etbf $(EVENTTRACE)
	$(DUMP) $(BUILD_DIR)/window | sed 's/ \(event\|begin\)_id=[0-9]*//' > $(BUILD_DIR)/window.log
	awk 'NR == FNR { c = substr($$2, 7) + 0; if (!s && / instruction.writeback .*result=7 /) s = c; \
	                 if (s && !t && / instruction.squash /) t = c; \
	                 if (match($$0, / subject=[^ ]+/) && !((k = substr($$0, RSTART + 9, RLENGTH - 9)) in first)) \
	                   first[k] = c; next } \
	     { c = substr($$2, 7) + 0 } \
	     s && t && c >= s && c <= t && !(match($$0, / subject=[^ ]+/) && first[substr($$0, RSTART + 9, RLENGTH - 9)] < s)' \
		$(BUILD_DIR)/run.log $(BUILD_DIR)/run.log | sed 's/ \(event\|begin\)_id=[0-9]*//' | diff - $(BUILD_DIR)/window.log
	@echo "PASS: the window holds the full run's cycles $$(head -1 $(BUILD_DIR)/window.log | cut -d' ' -f2) to" \
		"$$(tail -1 $(BUILD_DIR)/window.log | cut -d' ' -f2), $$(wc -l < $(BUILD_DIR)/window.log) records"

# The SystemVerilog version: Pipeline.sv and its C++, checked by the same check.awk.
SV_SOURCES := sv/Pipeline.sv
SV_CC      := sv/pipeline.cc
include ../sv.mk

