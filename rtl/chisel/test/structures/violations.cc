// The scenarios of a queue, a ROB, and a map.
#include "../violations.h"

int main(int argc, char** argv) {
  return run_scenarios(argc, argv, {
    {"a queue's lifetime", {{"enq0"}, {"enq1"}, {"deq"}, {"deq"}}, nullptr, "cell.deq subject=cell#1"},
    {"a queue cleared", {{"enq0"}, {"enq1"}, {"flush"}, {"enq0"}}, nullptr, "cell.flush subject=cell#1"},
    {"two pops in one cycle", {{"enq0"}, {"enq1"}, {"deq", "deq1"}}, nullptr, "cell.deq1 subject=cell#1"},
    {"the youngest member dropped", {{"enq0"}, {"enq1"}, {"trim1"}, {"deq"}}, nullptr, "cell.deq subject=cell#0"},
    {"a pop and a drop in one cycle", {{"enq0"}, {"enq1"}, {"deq", "trim1"}}, nullptr, "cell.trim1 subject=cell#1"},
    {"a ROB's keys wrapping", {{"alloc0"}, {"alloc1"}, {"commit"}, {"alloc2"}, {"commit"}, {"alloc3"}, {"commit"},
     {"alloc0"}}, nullptr, "cell.alloc0 subject=cell#4 key=0"},
    {"a rollback moving the tail back", {{"alloc0"}, {"alloc1"}, {"squash1"}, {"alloc1"}}, nullptr,
     "cell.alloc1 subject=cell#2 key=1"},
    {"a rollback to the tail itself", {{"alloc0"}, {"squash1"}, {"alloc1"}}, nullptr, "cell.alloc1 subject=cell#1 key=1"},
    {"a map key freed and taken in one cycle", {{"put_a"}, {"take", "put_b"}}, nullptr, "cell.put_b subject=cell#1 key=1"},
    {"a pop past the cycle's other pops", {{"enq0"}, {"enq1"}, {"deq1"}},
     "cell#1 is popped from Misuse.q at position 1, but this cycle's 1 pop must take its first member", nullptr},
    {"a queue past its entries", {{"enq0"}, {"enq1"}, {"enq2"}},
     "Misuse.q holds 3 members at the end of the cycle, more than its 2 entries", nullptr},
    {"a pop and a clear taking one member", {{"enq0"}, {"deq_keep", "drain"}},
     "cell#0 is removed from Misuse.q twice in one cycle", nullptr},
    {"dropping more members than there are", {{"enq0"}, {"enq1"}, {"trim3"}},
     "dropYoungest(3) found only 2 members of Misuse.q", nullptr},
    {"a ROB key out of sequence", {{"alloc0"}, {"alloc2"}},
     "cell#1 joins Misuse.r with key 2, but its tail allocates 1 next", nullptr},
    {"a ROB key without a member", {{"alloc0"}, {"find1"}}, "Misuse.r has no member with key 1", nullptr},
    {"a rollback to a key neither live nor the tail", {{"alloc0"}, {"squash3"}},
     "rolls Misuse.r back to key 3, which is neither a live key nor its tail, 1", nullptr},
    {"a ROB past its entries", {{"alloc0"}, {"alloc1"}, {"alloc2"}},
     "Misuse.r holds 3 members at the end of the cycle, more than its 2 entries", nullptr},
    {"a map key already held", {{"put_a"}, {"put_b"}}, "cell#1 joins Misuse.m with key 1, which cell#0 holds", nullptr},
    {"a map key without a member", {{"find0"}}, "Misuse.m has no member with key 0", nullptr},
  });
}
