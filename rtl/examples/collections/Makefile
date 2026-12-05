# Collections: a pipeline tracked through queries on one collection.
SBT_PROJECT := collections
MAIN        := eventtrace.examples.collections.Main
DUT         := Pipeline

include ../common.mk

# A recording window writes the full run's events from the cycle where its start trigger fires through the cycle where
# its stop trigger fires, which counts only events from the start. Event IDs count from the window's first event, so
# they are left out of the comparison. The window's run is a bundle of its own.
WINDOW_START := event:instruction.writeback,result=7,stage=Writeback
WINDOW_STOP  := event:instruction.squash
$(BUILD_DIR)/window/window.eventtrace: $(SIM)
	mkdir -p $(BUILD_DIR)/window
	cp $(RTL_DIR)/$(DUT).eventtrace.json $(BUILD_DIR)/window/
	$(SIM) +eventtrace=$@ +eventtrace_start=$(WINDOW_START) +eventtrace_stop=$(WINDOW_STOP)

.PHONY: check-window
check: check-window
check-window: $(BUILD_DIR)/run.log $(BUILD_DIR)/window/window.eventtrace $(EVENTTRACE)
	$(DUMP) $(BUILD_DIR)/window | sed 's/ event_id=[0-9]*//' > $(BUILD_DIR)/window.log
	awk 'NR == FNR { c = substr($$2, 7) + 0; if (!s && / instruction.writeback .*result=7 /) s = c; \
	                 if (s && !t && / instruction.squash /) t = c; next } \
	     { c = substr($$2, 7) + 0 } s && t && c >= s && c <= t' $(BUILD_DIR)/run.log $(BUILD_DIR)/run.log \
		| sed 's/ event_id=[0-9]*//' | diff - $(BUILD_DIR)/window.log
	@echo "PASS: the window holds the full run's cycles $$(head -1 $(BUILD_DIR)/window.log | cut -d' ' -f2) to" \
		"$$(tail -1 $(BUILD_DIR)/window.log | cut -d' ' -f2), $$(wc -l < $(BUILD_DIR)/window.log) events"

# The SystemVerilog version: Pipeline.sv and its C++, checked by the same check.awk.
SV_SOURCES := sv/Pipeline.sv
SV_CC      := sv/pipeline.cc
include ../sv.mk

