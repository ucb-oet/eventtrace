# Stage 1: event sites under when/elsewhen/otherwise.
SBT_PROJECT := stage1
MAIN        := eventtrace.examples.stage1.Main
DUT         := Conditional

include ../common.mk

# With tracing left off, which is the default, the same design must elaborate no sinks.
.PHONY: check-disabled
check: check-disabled
check-disabled:
	cd $(EVENTTRACE_DIR) && $(SBT) "$(SBT_PROJECT)/runMain eventtrace.examples.stage1.Disabled"
