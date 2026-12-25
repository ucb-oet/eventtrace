# Collections: a pipeline tracked through queries on one collection.
DUT := Pipeline

include ../common.mk

# A recording window opens in the full run's first cycle with a matching writeback and closes in the first cycle with a
# squash after that. Its run is a bundle of its own; the runtime's test checks which records a window holds.
WINDOW_START := event:instruction.writeback,result=7,stage=Writeback
WINDOW_STOP  := event:instruction.squash
$(BUILD_DIR)/window/window.etbf: $(SIM)
	rm -rf $(BUILD_DIR)/window
	$(SIM) +eventtrace=$@ +eventtrace_start=$(WINDOW_START) +eventtrace_stop=$(WINDOW_STOP)

.PHONY: check-window
check: check-window
check-window: $(BUILD_DIR)/run.log $(BUILD_DIR)/window/window.etbf $(EVENTTRACE)
	$(DUMP) $(BUILD_DIR)/window > $(BUILD_DIR)/window.log
	@want=$$(awk '!s && / instruction.writeback .*result=7 / { s = $$2 } s && / instruction.squash / { print s, $$2; exit }' \
		$(BUILD_DIR)/run.log); got=$$(awk 'NR == 1 { s = $$2 } { t = $$2 } END { print s, t }' $(BUILD_DIR)/window.log); \
	if [ -z "$$want" ] || [ "$$got" != "$$want" ]; then echo "FAIL: window: expected $$want, got $$got"; exit 1; fi; \
	echo "PASS: the window's first and last cycles: $$got"

# The SystemVerilog version: Pipeline.sv and its C++, checked by the same check.awk.
SV_SOURCES := sv/Pipeline.sv
SV_CC      := sv/pipeline.cc
include ../sv.mk

