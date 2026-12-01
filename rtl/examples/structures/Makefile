# Structures: a pipeline tracked through a queue, a ROB, and a map, in Chisel and in SystemVerilog.
SBT_PROJECT := structures
MAIN        := eventtrace.examples.structures.Main
DUT         := Structures

include ../common.mk

# The SystemVerilog version: Structures.sv and its C++, checked by the same check.awk.
SV_SOURCES := sv/Structures.sv
SV_CC      := sv/structures.cc
include ../sv.mk

