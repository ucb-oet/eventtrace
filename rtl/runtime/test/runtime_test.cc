// Feeds the runtime synthetic records, so its ordering does not depend on the order a simulator happens to use, and
// checks the trace it writes byte by byte against docs/formats.md, then its chunks and the recording window's triggers.
#include <sys/wait.h>
#include <unistd.h>
#ifdef __linux__
#include <sys/prctl.h>
#endif

#include <csignal>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <string>
#include <vector>

#include "eventtrace_runtime.h"

namespace {

struct Handled {
  uint64_t cycle;
  unsigned long long event_id;
  unsigned site;
  uint32_t first_word;
  unsigned long long object_id;  // for sites 2 and 3, which create objects of types 0 and 1
};

// Site 0 has no payload; sites 1 and 2 have one word, and site 3 has two. Of those, only site 3's event, sample, has
// fields, and it creates its subject. Sites 4 to 8 are about things, whose ID is the payload's first word: sites 4
// and 7 report the same wait, thing.stall, by the thing in the second word; site 5's thing.move assigns the thing's
// stage, the second word; site 6's thing.retire ends the thing; and site 8's thing.create creates it.
class FakeSites final : public eventtrace::Sites {
 public:
  unsigned site_count() const override { return 9; }
  unsigned payload_words(unsigned site) const override { return kWords[site]; }
  const eventtrace::EventInfo& event(unsigned site) const override { return kEvents[site]; }
  bool blocks(unsigned site) const override { return site == 4 || site == 7; }
  uint64_t assigns(unsigned site) const override { return site == 5 ? 1 : 0; }
  unsigned object_type_count() const override { return 2; }
  const char* manifest() const override { return "{\"design\": \"fake\"}\n"; }
  const char* manifest_sha256() const override { return kSha256; }
  const char* design() const override { return design_name; }

  void handle(eventtrace::Runtime& rt, unsigned site, const uint32_t* words) override {
    unsigned long long object_id = site == 2 ? rt.create(0) : site == 3 ? rt.create(1) : ~0ull;
    handled.push_back({rt.cycle(), rt.next_event_id(), site, site == 0 ? 0u : words[0], object_id});
    // Site 3's events carry a subject, x from the payload, y of -2, and an absent z. A thing's events carry the thing,
    // then the second word if they have one.
    eventtrace::TraceWriter& w = rt.writer();
    w.begin(site);
    if (site == 3) {
      w.subject(object_id);
      w.value(words[0]);
      w.value_signed(-2);
      w.absent(2);
    }
    if (site >= 4) w.subject(words[0]);
    if (site >= 4 && kWords[site] == 2) w.value(words[1]);
    w.end();
  }

  void commit(eventtrace::Runtime& rt) override { commits.push_back(rt.cycle()); }

  std::vector<Handled> handled;
  std::vector<uint64_t> commits;
  const char* design_name = "fake";

 private:
  static constexpr unsigned kWords[] = {0, 1, 1, 2, 2, 2, 1, 2, 1};
  static constexpr eventtrace::EnumVariant kLevels[] = {{"Low", 0}, {"High", 1}};
  static constexpr eventtrace::FieldInfo kSampleFields[] = {
      {"x", false, nullptr, 0, false}, {"y", true, nullptr, 0, false}, {"z", false, kLevels, 2, true}};
  static constexpr eventtrace::FieldInfo kByFields[] = {{"by", false, nullptr, 0, false}};
  static constexpr eventtrace::FieldInfo kStageFields[] = {{"stage", false, nullptr, 0, false}};
  static constexpr eventtrace::EventInfo kEvents[] = {{"tick", nullptr, 0, false, false, false},
                                                       {"pulse", nullptr, 0, false, false, false},
                                                       {"spawn", nullptr, 0, false, false, false},
                                                       {"sample", kSampleFields, 3, true, false, true},
                                                       {"thing.stall", kByFields, 1, true, false, false},
                                                       {"thing.move", kStageFields, 1, true, false, false},
                                                       {"thing.retire", nullptr, 0, true, true, false},
                                                       {"thing.stall", kByFields, 1, true, false, false},
                                                       {"thing.create", nullptr, 0, true, false, true}};
  // The bytes 00 to 1f, in hex.
  static constexpr char kSha256[] = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
};

int failures = 0;

void expect(bool ok, const char* what) {
  if (!ok) {
    std::printf("FAIL: %s\n", what);
    ++failures;
  }
}

// The cycles that hold records in the trace at `path`, the number of its chunks, and its records, each as
// "<cycle>:s<site>" for an event or "<cycle>:end<distance>" for a wait's end, then "last:<cycle>" for a final empty
// chunk. Site 3's events have a subject, a mask, and two values; a thing's events have the thing and as many values
// as their payload has words after it.
struct Contents {
  std::vector<uint64_t> cycles;
  std::size_t chunks = 0;
  std::vector<std::string> records;
};

Contents contents_of(const std::string& path) {
  std::ifstream file(path, std::ios::binary);
  const std::string data{std::istreambuf_iterator<char>(file), std::istreambuf_iterator<char>()};
  std::size_t pos = 40;  // after the header
  const auto fixed = [&](unsigned bytes) {
    uint64_t v = 0;
    for (unsigned i = 0; i < bytes; ++i) v |= uint64_t(static_cast<unsigned char>(data[pos++])) << (8 * i);
    return v;
  };
  const auto varint = [&] {
    uint64_t v = 0;
    for (unsigned shift = 0;; shift += 7) {
      const unsigned char b = static_cast<unsigned char>(data[pos++]);
      v |= uint64_t(b & 0x7f) << shift;
      if (b < 0x80) return v;
    }
  };
  Contents c;
  const unsigned thing_values[] = {1, 1, 0, 1, 0};  // for sites 4 to 8
  while (pos + 12 <= data.size()) {
    uint64_t cycle = fixed(8);
    const std::size_t length = fixed(4);
    const std::size_t end = pos + length;
    ++c.chunks;
    if (length == 0) {
      c.records.push_back("last:" + std::to_string(cycle));
      continue;
    }
    c.cycles.push_back(cycle);
    while (pos < end) {
      const uint64_t code = varint();
      if (code == 0) {
        cycle += varint();
        c.cycles.push_back(cycle);
        continue;
      }
      if (code == 1) {
        c.records.push_back(std::to_string(cycle) + ":end" + std::to_string(varint()));
        continue;
      }
      c.records.push_back(std::to_string(cycle) + ":s" + std::to_string(code - 4));
      if (code == 7) {
        for (int i = 0; i < 4; ++i) varint();
      } else if (code >= 8) {
        for (unsigned i = 0; i <= thing_values[code - 8]; ++i) varint();
      }
    }
  }
  return c;
}

std::vector<uint64_t> cycles_in(const std::string& path) { return contents_of(path).cycles; }

// Records a sample with x = 10 * cycle in cycles 5, 6, 8, and 9 through a window, and returns the cycles written.
std::vector<uint64_t> window(const char* start, const char* stop) {
  static int run = 0;
  const std::string path = "build/runtime_test_window" + std::to_string(run++) + ".etbf";
  FakeSites sites;
  eventtrace::Runtime runtime(sites);
  runtime.open(path.c_str(), start, stop);
  for (const uint64_t cycle : {5, 6, 8, 9}) {
    const uint32_t payload[2] = {static_cast<uint32_t>(10 * cycle), 0};
    runtime.accept(cycle, 3, payload, 2);
  }
  runtime.finish();
  return cycles_in(path);
}

// Runs `body` in a child process. With `error`, the child must stop with a message containing it; without, it must
// finish normally.
template <class F>
void expect_child(const std::string& what, const char* error, F body) {
  int err[2];
  if (pipe(err) != 0) std::abort();
  const pid_t child = fork();
  if (child == 0) {
#ifdef __linux__
    prctl(PR_SET_DUMPABLE, 0);  // abort without a core dump, which a crash reporter such as apport takes a second over
#endif
    dup2(err[1], 2);
    body();
    std::_Exit(0);
  }
  close(err[1]);
  std::string message;
  char buffer[512];
  for (ssize_t n; (n = read(err[0], buffer, sizeof buffer)) > 0;) message.append(buffer, static_cast<std::size_t>(n));
  close(err[0]);
  int status = 0;
  waitpid(child, &status, 0);
  const bool ok = error ? WIFSIGNALED(status) && WTERMSIG(status) == SIGABRT && message.find(error) != std::string::npos
                        : WIFEXITED(status) && WEXITSTATUS(status) == 0;
  if (!ok) {
    std::printf("FAIL: %s should %s%s%s, but printed \"%s\"\n", what.c_str(), error ? "stop with \"" : "finish",
                error ? error : "", error ? "\"" : "", message.c_str());
    ++failures;
  }
}

// Opens a runtime with a start trigger and a chunk size in a child process, which must stop with an error containing
// `error`.
void expect_rejected(const char* start, const char* error, const char* chunk_bytes = "") {
  expect_child(std::string("+eventtrace_start=") + start + " +eventtrace_chunk_bytes=" + chunk_bytes, error, [=] {
    FakeSites sites;
    eventtrace::Runtime runtime(sites);
    runtime.open("build/runtime_test_rejected.etbf", start, "", chunk_bytes);
  });
}

}  // namespace

int main() {
  FakeSites sites;
  eventtrace::Runtime runtime(sites);

  // Without +eventtrace=<path>, no file is open, and records are ignored. Only the first open counts, so the second,
  // whose directory does not exist, does nothing.
  runtime.accept(3, 0, nullptr, 0);
  runtime.accept(4, 0, nullptr, 0);
  expect(sites.handled.empty() && sites.commits.empty(), "records are ignored until a file is open");
  runtime.open("build/runtime_test.etbf");
  runtime.open("/nonexistent/eventtrace.etbf");

  // Cycle 5 arrives as sites 3, 0, 2; cycle 6 as 1, 3. The payload buffer is reused, as a simulator's would be.
  uint32_t buffer[2];
  buffer[0] = 30; buffer[1] = 31; runtime.accept(5, 3, buffer, 2);
  runtime.accept(5, 0, nullptr, 0);
  buffer[0] = 20; runtime.accept(5, 2, buffer, 1);
  expect(sites.handled.empty(), "nothing is handled before its cycle is complete");
  buffer[0] = 11; runtime.accept(6, 1, buffer, 1);
  buffer[0] = 36; buffer[1] = 37; runtime.accept(6, 3, buffer, 2);
  runtime.finish();
  runtime.finish();

  const unsigned long long none = ~0ull;
  const Handled want[] = {{5, 0, 0, 0, none}, {5, 1, 2, 20, 0}, {5, 2, 3, 30, 0}, {6, 3, 1, 11, none}, {6, 4, 3, 36, 1}};
  expect(sites.handled.size() == 5, "five records are handled, once each, although finish() was called twice");
  for (std::size_t i = 0; i < sites.handled.size() && i < 5; ++i) {
    const Handled& h = sites.handled[i];
    if (h.cycle != want[i].cycle || h.event_id != want[i].event_id || h.site != want[i].site ||
        h.first_word != want[i].first_word || h.object_id != want[i].object_id) {
      std::printf("FAIL: record %zu is cycle %llu event %llu site %u word %u object %llu\n", i,
                  static_cast<unsigned long long>(h.cycle), h.event_id, h.site, h.first_word, h.object_id);
      ++failures;
    }
  }
  expect(sites.commits == std::vector<uint64_t>({5, 6}), "each cycle is committed once, after its records");

  // The header: the magic, version 4, and the manifest's hash as bytes. Then one chunk: its first cycle and its
  // payload's length, then each event's code, site + 4. Only site 3's event, sample, has a subject and fields: its
  // optional field z is absent, mask 01, and -2 is ZigZag 03. Cycle 6 follows the marker 00 and its distance, 01.
  std::vector<unsigned char> want_trace = {'U', 'C', 'B', 'O', 'E', 'T', 0x04, 0x00};
  for (unsigned char b = 0; b < 32; ++b) want_trace.push_back(b);
  const std::vector<unsigned char> chunk = {
      0x05, 0, 0, 0, 0, 0, 0, 0, 0x0f, 0, 0, 0,  // chunk: cycle 5, 15 bytes
      0x04,                                      //   site 0
      0x06,                                      //   site 2
      0x07, 0x00, 0x01, 0x1e, 0x03,              //   site 3, object 0, z absent, x 30, y -2
      0x00, 0x01,                                //   cycle 6
      0x05,                                      //   site 1
      0x07, 0x01, 0x01, 0x24, 0x03,              //   site 3, object 1, z absent, x 36, y -2
  };
  want_trace.insert(want_trace.end(), chunk.begin(), chunk.end());
  std::ifstream file("build/runtime_test.etbf", std::ios::binary);
  const std::vector<unsigned char> trace{std::istreambuf_iterator<char>(file), std::istreambuf_iterator<char>()};
  expect(trace == want_trace, "the trace is the header, then a chunk of the cycles' events, as docs/formats.md says");

  // A trace of more than a chunk's worth splits into chunks, each starting at a cycle, without losing one: 300000
  // cycles of one sample, at most 7 bytes, and a 2-byte marker between cycles, make about 2.7 MB.
  {
    FakeSites big;
    eventtrace::Runtime r(big);
    r.open("build/runtime_test_chunks.etbf");
    for (uint64_t cycle = 1; cycle <= 300000; ++cycle) {
      const uint32_t payload[2] = {static_cast<uint32_t>(cycle % 100), 0};
      r.accept(cycle, 3, payload, 2);
    }
    r.finish();
    const Contents c = contents_of("build/runtime_test_chunks.etbf");
    bool every = c.cycles.size() == 300000;
    for (std::size_t i = 0; every && i < c.cycles.size(); ++i) every = c.cycles[i] == i + 1;
    expect(c.chunks >= 2 && every, "a trace over 1 MiB splits into chunks at cycle boundaries, keeping every cycle");
  }

  // The chunk size is settable: at 1 byte, every cycle closes its own chunk.
  {
    FakeSites small;
    eventtrace::Runtime r(small);
    r.open("build/runtime_test_small_chunks.etbf", "", "", "1");
    for (uint64_t cycle = 1; cycle <= 10; ++cycle) {
      const uint32_t payload[2] = {static_cast<uint32_t>(cycle), 0};
      r.accept(cycle, 3, payload, 2);
    }
    r.finish();
    const Contents c = contents_of("build/runtime_test_small_chunks.etbf");
    expect(c.chunks == 10 && c.cycles.size() == 10, "with a chunk size of 1, each of 10 cycles is a chunk");
  }

  // flush() writes the cycles complete so far and keeps the one being buffered, which finish() writes.
  {
    FakeSites fsites;
    eventtrace::Runtime r(fsites);
    r.open("build/runtime_test_flush.etbf");
    r.accept(5, 0, nullptr, 0);
    r.accept(6, 0, nullptr, 0);
    r.flush();
    expect(cycles_in("build/runtime_test_flush.etbf") == std::vector<uint64_t>({5}),
           "flush() writes cycle 5, complete once cycle 6 arrived, and holds cycle 6");
    r.finish();
    r.flush();
    expect(cycles_in("build/runtime_test_flush.etbf") == std::vector<uint64_t>({5, 6}),
           "finish() writes the held cycle, and a flush() after it does nothing");
  }

  // Handlers, the C++ library's records, are ignored until a file is open. Each runs once its cycle is complete,
  // after the cycle's payload records and before its commit, in ascending order, with equal orders as they arrived.
  {
    FakeSites qsites;
    eventtrace::Runtime q(qsites);
    std::vector<std::string> ran;
    const auto handler = [&](const char* name, bool emits = false) {
      return [&, name, emits] {
        ran.push_back(std::string(name) + " after " + std::to_string(qsites.handled.size()) + " handled, " +
                      std::to_string(qsites.commits.size()) + " committed");
        if (emits) { q.writer().begin(1); q.writer().end(); }
      };
    };
    q.queue(1, 0, handler("ignored"));
    expect(!q.is_open() && ran.empty(), "handlers are ignored until a file is open");
    q.open("build/runtime_test_queued.etbf");
    expect(q.is_open(), "a file is open after open()");
    q.queue(5, 2, handler("5:2"));
    q.queue(5, 0, handler("5:0 first"));
    buffer[0] = 50; q.accept(5, 1, buffer, 1);
    q.queue(5, 0, handler("5:0 second"));
    expect(ran.empty(), "no handler runs before its cycle is complete");
    q.queue(7, 1, handler("7:1", true));
    q.finish();
    expect(ran == std::vector<std::string>({"5:0 first after 1 handled, 0 committed",
                                            "5:0 second after 1 handled, 0 committed",
                                            "5:2 after 1 handled, 0 committed", "7:1 after 1 handled, 1 committed"}),
           "handlers run after their cycle's payload records and before its commit, by order, then as they arrived");
    expect(qsites.commits == std::vector<uint64_t>({5, 7}), "each cycle with handlers commits once");
    expect(cycles_in("build/runtime_test_queued.etbf") == std::vector<uint64_t>({5, 7}),
           "a handler's events are written in its cycle's record");
  }

  // open() creates the trace's folder, and finish() closes the file, leaving the process's open files as they were.
  {
    const auto open_files = [] {
      return std::distance(std::filesystem::directory_iterator("/proc/self/fd"), std::filesystem::directory_iterator());
    };
    std::filesystem::remove_all("build/runtime_test_folder");
    const auto before = open_files();
    FakeSites fsites;
    eventtrace::Runtime f(fsites);
    f.open("build/runtime_test_folder/run/trace.etbf");
    expect(open_files() == before + 1, "open() opens the trace");
    f.finish();
    expect(std::filesystem::exists("build/runtime_test_folder/run/trace.etbf"), "open() creates the trace's folder");
    expect(open_files() == before, "finish() closes the trace");
    std::ifstream manifest("build/runtime_test_folder/run/fake.eventtrace.json", std::ios::binary);
    const std::string text{std::istreambuf_iterator<char>(manifest), std::istreambuf_iterator<char>()};
    expect(text == fsites.manifest(), "open() writes the design's manifest beside the trace, as fake.eventtrace.json");
  }

  // The design names the manifest's file, so it names one, and the trace may not overwrite it.
  expect_child("a design name with a /", "the design's name, \"a/b\", names no file", [] {
    FakeSites nsites;
    nsites.design_name = "a/b";
    eventtrace::Runtime r(nsites);
    r.open("build/runtime_test_named.etbf");
  });
  expect_child("a trace named as the manifest", "would overwrite the manifest", [] {
    FakeSites msites;
    eventtrace::Runtime r(msites);
    r.open("build/./fake.eventtrace.json");
  });

  // Cycles are unsigned 64-bit values, so the runtime takes cycles from 2^63 to the last valid one, 2^64 - 2. Cycle
  // 2^64 - 1 stops the run, since its effects would hold from a cycle past the last.
  {
    FakeSites usites;
    eventtrace::Runtime u(usites);
    u.open("build/runtime_test_unsigned.etbf");
    const uint64_t high = uint64_t{1} << 63, last = ~uint64_t{0} - 1;
    u.accept(high + 1, 0, nullptr, 0);
    u.accept(last, 0, nullptr, 0);
    u.finish();
    expect(cycles_in("build/runtime_test_unsigned.etbf") == std::vector<uint64_t>({high + 1, last}),
           "cycles above 2^63 are accepted and written, up to 2^64 - 2");
  }
  expect_child("cycle 2^64 - 1", "is past the last valid cycle, 18446744073709551614", [] {
    FakeSites xsites;
    eventtrace::Runtime x(xsites);
    x.open("build/runtime_test_past_last.etbf");
    x.accept(~uint64_t{0}, 0, nullptr, 0);
  });

  // Each trigger's cycle is recorded, and the stop trigger counts only events from the cycle the window opens.
  using Cycles = std::vector<uint64_t>;
  expect(window("", "") == Cycles({5, 6, 8, 9}), "without triggers, every cycle is written");
  expect(window("cycle:7", "") == Cycles({8, 9}), "a start cycle without records opens at the next that has some");
  expect(window("cycle:6", "cycle:7") == Cycles({6}), "a stop cycle without records closes before the next");
  expect(window("event:sample,x=60", "event:sample,x=0x50") == Cycles({6, 8}), "event triggers match fields");
  expect(window("event:sample,x=60", "event:sample,y=-2") == Cycles({6}),
         "a stop matching earlier is ignored, and one matching in the start cycle closes after it");
  expect(window("event:sample", "cycle:8") == Cycles({5, 6, 8}), "an event trigger without fields fires first");
  expect(window("event:sample,z=High", "").empty(), "an absent field matches no value, so the window never opens");
  expect(window("event:sample,z=0", "").empty(), "an enum field takes a number too, but an absent one never matches");
  expect_rejected("frame:3", "a trigger is cycle:<n> or event:");
  expect_rejected("cycle:x", "the cycle is not a number");
  expect_rejected("event:nothing", "no event is named nothing");
  expect_rejected("event:sample,w=1", "event sample has no field w");
  expect_rejected("event:sample,x", "x is not <field>=<value>");
  expect_rejected("event:sample,z=Middle", "Middle is not a variant of field z");
  expect_rejected("event:sample,x=-1", "-1 is not a value of field x");
  for (const char* size : {"0", "-1", "1k", "x"})
    expect_rejected("", "the chunk size is not a number of at least 1", size);

  // A wait reported in every cycle it holds is written as its begin, the first report, and its end, in the first
  // cycle without a report, naming its begin by how many events back it is.
  {
    FakeSites wsites;
    eventtrace::Runtime w(wsites);
    w.open("build/runtime_test_waits.etbf");
    const auto report = [&](uint64_t cycle, unsigned site, uint32_t first, uint32_t second) {
      const uint32_t payload[2] = {first, second};
      w.accept(cycle, site, payload, wsites.payload_words(site));
    };
    report(2, 8, 1, 0);   // things 1, 2, and 3 are created (events 0 to 2)
    report(3, 8, 2, 0);
    report(4, 8, 3, 0);
    report(5, 7, 1, 9);   // thing 1 waits on 9, from two sites, which the first in site order begins (event 3)
    report(5, 4, 1, 9);
    report(6, 4, 1, 9);   // left out
    report(7, 5, 2, 1);   // no report: the wait ends; thing 2 moves (event 4)
    report(8, 4, 1, 9);   // a new wait (event 5)
    report(9, 4, 1, 10);  // another blocker: a new wait (event 6), which ends the one before
    report(10, 4, 1, 10);
    report(10, 5, 1, 2);  // thing 1 moves (event 7) during its wait
    report(11, 4, 1, 10);  // so the report after the move is written again (event 8), after the end of event 6
    report(12, 4, 1, 10);
    report(12, 6, 1, 0);  // thing 1 retires (event 9), which ends its wait with no end record
    report(13, 4, 3, 9);  // thing 3 waits (event 10) in cycle 13 only, so its wait ends in cycle 14, without records
    report(15, 5, 2, 3);  // event 11
    w.finish();
    const std::vector<std::string> want = {"2:s8",  "3:s8",  "4:s8",  "5:s4",  "7:end1", "7:s5",   "8:s4",  "9:end1",
                                           "9:s4",  "10:s5", "11:end2", "11:s4", "12:s6", "13:s4", "14:end1", "15:s5"};
    expect(contents_of("build/runtime_test_waits.etbf").records == want,
           "a wait reported in every cycle is written as its begin and end, and again after its subject changed");
  }

  // A window leaves out the objects created before it: thing 1, created in cycle 5, and its wait, move, and end. It
  // writes thing 2, created in its first cycle, and thing 2's wait on thing 1; an event without a subject; and its
  // last cycle, after which it writes no end, so the trace's final empty chunk says how far the open wait holds.
  {
    FakeSites wsites;
    eventtrace::Runtime w(wsites);
    w.open("build/runtime_test_window_waits.etbf", "cycle:7", "cycle:9", "1");
    const auto report = [&](uint64_t cycle, unsigned site, uint32_t first, uint32_t second) {
      const uint32_t payload[2] = {first, second};
      w.accept(cycle, site, payload, wsites.payload_words(site));
    };
    report(5, 8, 1, 0);
    report(5, 4, 1, 9);
    report(6, 4, 1, 9);
    report(7, 4, 1, 9);
    report(7, 0, 0, 0);
    report(7, 8, 2, 0);
    report(8, 4, 1, 9);
    report(8, 5, 1, 3);
    report(8, 7, 2, 1);
    report(9, 6, 1, 0);
    report(9, 7, 2, 1);
    w.finish();
    expect(contents_of("build/runtime_test_window_waits.etbf").records ==
               std::vector<std::string>({"7:s0", "7:s8", "8:s7", "last:9"}),
           "a window leaves out the objects created before it and their waits, and its stop writes its last cycle");
  }

  // A run without a window ends with its last cycle, the last one with records, when no record of it was written.
  {
    FakeSites wsites;
    eventtrace::Runtime w(wsites);
    w.open("build/runtime_test_last.etbf");
    const uint32_t thing[1] = {1};
    w.accept(4, 8, thing, 1);
    for (uint64_t cycle = 5; cycle <= 9; ++cycle) {
      const uint32_t payload[2] = {1, 9};
      w.accept(cycle, 4, payload, 2);
    }
    w.finish();
    expect(contents_of("build/runtime_test_last.etbf").records == std::vector<std::string>({"4:s8", "5:s4", "last:9"}),
           "finish() writes the last cycle of a wait still open, and no end");
  }

  // A run that stops keeps exactly the complete cycles: 5 and 6, complete once 7 arrived, and not 7, whose cycle a
  // record from an unknown site interrupts. An unknown site stops the run in every build.
  expect_child("an unknown site", "record from unknown site 9 at cycle 8", [] {
    FakeSites asites;
    eventtrace::Runtime r(asites);
    r.open("build/runtime_test_abnormal.etbf");
    for (const uint64_t cycle : {5, 6, 7}) r.accept(cycle, 0, nullptr, 0);
    r.accept(8, 9, nullptr, 0);
  });
  expect(cycles_in("build/runtime_test_abnormal.etbf") == std::vector<uint64_t>({5, 6}),
         "a run that stops keeps cycles 5 and 6, and drops the held cycle 7");

  // The first write error stops the run at once, with the error. The trace is a link to a full device.
  std::filesystem::create_directories("build/runtime_test_full");
  std::filesystem::remove("build/runtime_test_full/trace.etbf");
  std::filesystem::create_symlink("/dev/full", "build/runtime_test_full/trace.etbf");
  expect_child("a full disk", "cannot write the trace build/runtime_test_full/trace.etbf: No space left on device", [] {
    FakeSites dsites;
    eventtrace::Runtime r(dsites);
    r.open("build/runtime_test_full/trace.etbf");
    r.accept(5, 0, nullptr, 0);
    r.finish();
  });

  if (failures) return 1;
  std::printf("PASS: records are ignored until a file is open, records are handled in (cycle, site) order with "
              "event IDs 0 to 4, each object type numbers its objects from 0, payloads are copied, each cycle commits "
              "once, open() and finish() are idempotent, the trace is byte-exact, large traces split into chunks at cycle "
              "boundaries, the chunk size is settable, flush() writes the complete cycles, queued handlers run once their "
              "cycle is complete, by order, between its payload records and its commit, open() creates the trace's folder "
              "and writes the manifest there, finish() closes the file, cycles go up to 2^64 - 2, recording windows open "
              "and close on cycles and on events' fields, bad triggers and chunk sizes stop the run, waits reported in "
              "every cycle are written as their begins and ends, inside the window, which leaves out the objects created "
              "before it and ends with its last cycle, a stopped run keeps exactly its complete cycles, and a write "
              "error stops the run\n");
  return 0;
}
