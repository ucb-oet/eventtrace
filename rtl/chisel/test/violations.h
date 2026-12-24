// Drives a Misuse fixture's generated handlers with synthetic records, so no simulator can hide a bookkeeping error.
// Each scenario runs in a child process, which must stop with its expected violation or, for the passing scenarios,
// finish normally with its expected records.
#pragma once

#include <cstdio>
#include <cstdlib>
#include <string>
#include <vector>

#include "../../runtime/test/child.h"
#include "eventtrace_runtime.h"
#include "eventtrace_sites.h"  // Generated from the directory's Misuse.scala.

// A sequence of synthetic records and how its run must end: stopped with a violation containing `violation`, or, if
// that is null, finished normally with a trace containing `records`.
struct Scenario {
  const char* label;
  std::vector<std::vector<std::string>> cycles;  // the events firing in cycles 0, 1, ...
  const char* violation;
  const char* records;
};

// The site of the event cell.<name>, or of <name> if it is qualified or has no subject.
inline unsigned site(const std::string& name) {
  for (unsigned s = 0; s < eventtrace::sites::kSiteCount; ++s)
    if ("cell." + name == eventtrace::sites::kSiteEvents[s].name || name == eventtrace::sites::kSiteEvents[s].name)
      return s;
  std::fprintf(stderr, "no site emits %s\n", name.c_str());
  std::exit(2);
}

// What `command` prints.
inline std::string output_of(const std::string& command) {
  std::FILE* pipe = popen(command.c_str(), "r");
  if (!pipe) std::abort();
  std::string text;
  char buffer[4096];
  for (std::size_t n; (n = std::fread(buffer, 1, sizeof buffer, pipe)) > 0;) text.append(buffer, n);
  pclose(pipe);
  return text;
}

// Runs every scenario, given main's arguments: the command that prints a trace as text given its manifest and path,
// the fixture's manifest, and a directory for the scenarios' traces. Returns main's exit status.
inline int run_scenarios(int argc, char** argv, const std::vector<Scenario>& scenarios) {
  if (argc != 4) {
    std::fprintf(stderr, "usage: %s <dump command> <manifest> <trace directory>\n", argv[0]);
    return 2;
  }
  for (unsigned s = 0; s < eventtrace::sites::kSiteCount; ++s)
    if (eventtrace::sites::kPayloadWords[s] != 0) {
      std::printf("FAIL: site %u has a payload, which these synthetic records do not supply\n", s);
      return 1;
    }
  int failures = 0;
  for (std::size_t i = 0; i < scenarios.size(); ++i) {
    const Scenario& s = scenarios[i];
    const std::string trace = std::string(argv[3]) + "/violation" + std::to_string(i) + ".etbf";
    const Child child = run_child([&] {
      eventtrace::sites::Tracker tracker;
      eventtrace::Runtime runtime(tracker);
      runtime.open(trace.c_str());
      for (std::size_t cycle = 0; cycle < s.cycles.size(); ++cycle)
        for (const std::string& name : s.cycles[cycle]) runtime.accept(cycle, site(name), nullptr, 0);
      runtime.finish();
    });
    bool ok = child.ended(s.violation);
    std::string shown = child.errors;
    if (ok && !s.violation) {
      shown += output_of(std::string(argv[1]) + " " + argv[2] + " " + trace);
      ok = child.errors.empty() && shown.find(s.records) != std::string::npos;
    }
    if (!ok) std::printf("FAIL: %s: %s\n", s.label, shown.c_str());
    failures += !ok;
  }
  if (failures) return 1;
  std::printf("PASS: %zu scenarios of tracked objects\n", scenarios.size());
  return 0;
}
