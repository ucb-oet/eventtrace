// The scenarios of a collection and of the objects in it.
#include "../violations.h"

int main(int argc, char** argv) {
  return run_scenarios(argc, argv, {
    {"a cell's lifetime", {{"make0", "make1"}, {"poke"}, {"set_once"}, {"join_b"}, {"leave_b"}, {"retire"}}, nullptr,
     "cell.retire subject=cell#0"},
    {"an unset field differs from every value", {{"make0"}, {"not_five"}}, nullptr, "cell.not_five subject=cell#0"},
    {"an event without a subject naming an object", {{"make1", "make0"}, {"census"}}, nullptr,
     "site_id=20 census first=cell#0"},
    {"an untracked object numbered as its type's", {{"note.jot"}, {"note.jot"}}, nullptr,
     "note.jot subject=note#1 v=1"},
    {"an unset field equals no value", {{"make0"}, {"zero_once"}},
     "head found no members of Misuse.a matching once == 0", nullptr},
    {".only finding no member", {{"make1"}, {"poke"}},
     "eventtrace: cell.poke at site 3 (cycle 1): only found 0 members of Misuse.a matching key == 0", nullptr},
    {".only finding two members", {{"make0", "make1"}, {"small"}},
     "only found 2 members of Misuse.a matching key < 2: cell#0, cell#1", nullptr},
    {".head on an empty collection", {{"first_b"}}, "head found no members of Misuse.b", nullptr},
    {".at past the last member", {{"make0"}, {"third"}}, "at(2) found only 1 members of Misuse.a: cell#0", nullptr},
    {"a second setOnce write", {{"make0"}, {"set_once"}, {"set_once"}},
     "cell#0.once is setOnce and was assigned in an earlier cycle", nullptr},
    {"two writes to one field in a cycle", {{"make0"}, {"poke", "poke_again"}},
     "cell#0.value is assigned twice in one cycle, also by site 3 (cell.poke)", nullptr},
    {"adding a member", {{"make0"}, {"rejoin"}}, "cell#0 is already a member of Misuse.a", nullptr},
    {"adding twice in a cycle", {{"make0"}, {"join_b", "join_b_again"}},
     "cell#0 is added to Misuse.b twice in one cycle", nullptr},
    {"removing a non-member", {{"make0"}, {"leave_b"}}, "cell#0 is not a member of Misuse.b", nullptr},
    {"removing twice in a cycle", {{"make0"}, {"join_b"}, {"leave_b", "leave_b_again"}},
     "cell#0 is removed from Misuse.b twice in one cycle", nullptr},
    {"destroying an object another event changes", {{"make0"}, {"poke", "retire"}},
     "cell#0 is destroyed, but site 3 (cell.poke) also has an effect on it in this cycle", nullptr},
    {"changing an object another event destroys", {{"make0"}, {"retire", "poke_late"}},
     "cell#0 has an effect here, but site 10 (cell.retire) destroys it in this cycle", nullptr},
    {"destroying a member", {{"make0"}, {"vanish"}}, "cell#0 is still in Misuse.a after its destroy", nullptr},
    {"ranking by an unset field", {{"make0"}, {"by_once"}}, "cell#0 has no once to rank by in Misuse.a", nullptr},
    {"a site firing twice in a cycle", {{"make0", "make0"}}, "site 0 fired twice in cycle 0", nullptr},
  });
}
