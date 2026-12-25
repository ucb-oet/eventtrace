// EventTrace runtime: turns cycle-stamped records from any transport into an ordered stream of numbered events, and
// works out where each wait that a blocking site reports in every cycle it holds begins and ends.
// It depends on no simulator; an adapter feeds it, and the frontend's generated header supplies the sites.
#pragma once

#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <functional>
#include <map>
#include <optional>
#include <set>
#include <string>
#include <unordered_map>
#include <utility>
#include <vector>

namespace eventtrace {

class Runtime;

// What the generated half says about each site's event, by which recording triggers name events, fields, and enum
// variants.
struct EnumVariant {
  const char* name;
  uint64_t value;
};

struct FieldInfo {
  const char* name;
  bool is_signed;               // ZigZag-encoded in the trace
  const EnumVariant* variants;  // an enum's variants, or null
  unsigned variant_count;
  bool optional;                // some site leaves it absent, so the trace's absent mask has a bit for it
};

struct EventInfo {
  const char* name;         // as the manifest names it, such as instruction.decode
  const FieldInfo* fields;  // in the manifest's order, or null if it has none
  unsigned field_count;
  bool has_subject;         // the trace gives each of its events a subject's ID
  bool ends_subject;        // it completes or aborts its subject, whose waits end after its cycle
  bool creates_subject;     // it creates its subject, whose events the recording window then writes
};

// The generated half of the runtime, as sites::Tracker: the site table, a handler per site, and the tracked
// objects and collections.
class Sites {
 public:
  virtual ~Sites() = default;

  virtual unsigned site_count() const = 0;

  // The number of 32-bit words in a site's payload, which every record from that site must carry.
  virtual unsigned payload_words(unsigned site) const = 0;
  virtual const EventInfo& event(unsigned site) const = 0;

  // Whether a site's records report waits, as the manifest's `blocks` says.
  virtual bool blocks(unsigned site) const = 0;

  // The fields that a site's records assign to their subject, one bit each by position in the manifest's order.
  virtual uint64_t assigns(unsigned site) const = 0;

  virtual unsigned object_type_count() const = 0;

  // The design's manifest, as JSON text, its SHA-256, in hex, and the design's name, which names the manifest's file.
  virtual const char* manifest() const = 0;
  virtual const char* manifest_sha256() const = 0;
  virtual const char* design() const = 0;

  // Handles one record of the cycle being flushed: resolves its queries against the state before the clock edge,
  // stages its effects, and emits its events.
  virtual void handle(Runtime& rt, unsigned site, const uint32_t* words) = 0;

  // Applies the effects staged during the cycle, once all its records are handled.
  virtual void commit(Runtime& rt) = 0;
};

// What opens or closes the recording window, as +eventtrace_start or +eventtrace_stop gives it: `cycle:<n>` fires at
// cycle n, and `event:<name>[,<field>=<value>...]` at the first event of that name whose listed fields hold those
// values.
struct Trigger {
  enum class Mode { None, Cycle, Event };
  Mode mode = Mode::None;
  std::string spec;   // as given, for messages
  uint64_t cycle = 0;
  std::vector<bool> sites;                             // the sites emitting the event, by site ID
  std::vector<std::pair<unsigned, uint64_t>> fields;  // each listed field's position, and its value as encoded
  bool hit = false;   // whether an event of the cycle being handled matched

  // Whether an event matches, given its present fields' values as packed varints and its mask of absent fields.
  bool matches(unsigned site, const std::string& values, uint64_t absent) const;
};

// An object, as its type, numbered among the sites' subject types, and its ID.
using Subject = std::pair<unsigned, unsigned long long>;

// One event a handler emitted.
struct Emitted {
  unsigned site;
  std::size_t start;  // of its encoding in its cycle's bytes
  std::size_t size;
  std::optional<Subject> subject;
  std::string wait;  // for a blocking site's record, its wait: its event's number, then its encoding after the code
  bool ends;         // it ends its subject
  bool assigns;      // it assigns one of its subject's fields a value
  bool creates;      // it creates its subject
};

// The events of one cycle, in the order handlers emitted them.
struct CycleEvents {
  std::string bytes;
  std::vector<Emitted> events;
};

// Turns a wait's reports in every cycle it holds into its begin and end, by the rules of
// docs/software/producers.md#waits. A report after an assignment to its subject is written again, as an end and a new
// begin, so that no assignment is lost.
class LevelWaits {
 public:
  // Removes the waits that ended in a cycle before `cycle`, and returns each one's end, (cycle, wait), in order.
  std::vector<std::pair<uint64_t, std::string>> ends_before(uint64_t cycle);

  // Takes the events of `cycle`, the next complete cycle, after ends_before(cycle). Returns the waits that end in it,
  // and keeps in `events` the events to write.
  std::vector<std::string> complete(uint64_t cycle, std::vector<Emitted>& events);

 private:
  struct Open {
    Subject subject;
    uint64_t begin;  // the cycle of its begin
    uint64_t last;   // the cycle of its last report
  };

  void forget(const std::string& key);

  std::unordered_map<std::string, Open> open_;
  std::map<Subject, std::set<std::string>> waiting_;  // each subject's open waits
  std::map<Subject, uint64_t> assigned_;  // the last cycle an event assigned a field of a subject with open waits
};

// Encodes each event as docs/formats.md describes the trace. Between begin() and end(), a handler gives the event's
// parts in any order, but its present fields' values in the manifest's.
//
// The writer does not check an event against its site's event: its frontend gives it events that fit. Chisel's
// generated encoders do by construction, and SystemVerilog OET checks each record before it reaches the writer.
class TraceWriter {
 public:
  void begin(unsigned site);

  void subject(unsigned long long id) { subject_ = id; }

  // Appends the next present field's value; a signed field's is ZigZag-encoded.
  void value(uint64_t v) { put_varint(values_, v); }
  void value_signed(int64_t v) { value((static_cast<uint64_t>(v) << 1) ^ static_cast<uint64_t>(v >> 63)); }

  // Marks the field at position `field`, in the manifest's order, as absent; positions are below 64.
  void absent(unsigned field) { absent_ |= uint64_t{1} << field; }

  // Finishes the event: adds it to the cycle's events and marks each watched trigger it matches as hit.
  void end();

 private:
  friend class Runtime;

  // The trace's 40-byte header for the manifest whose SHA-256 is `manifest_sha256` in hex, or nothing if that is not
  // 64 hex digits.
  static std::string header(const char* manifest_sha256);

  // Numbers the sites' events and subject types, by name, for the waits and subjects of the events they emit.
  void number(const Sites& sites);

  // The cycle's events; then starts the next cycle.
  CycleEvents take_cycle();

  static void put_varint(std::string& s, uint64_t v);

  // Appends the `bytes` low bytes of `v` to `s`, least significant first.
  static void put_fixed(std::string& s, uint64_t v, unsigned bytes);

  const Sites* sites_ = nullptr;
  std::vector<Trigger*> watching_;  // event triggers that each event is matched against
  std::vector<unsigned> events_of_;    // each site's event, numbered by name
  std::vector<unsigned> subjects_of_;  // each site's subject type, numbered by name
  unsigned site_ = 0;
  unsigned long long subject_ = 0;
  uint64_t absent_ = 0;  // by the fields' positions in the manifest's order
  std::string values_;   // packed varints
  CycleEvents cycle_;    // the cycle's events so far
};

// Takes each record of a cycle in any order. Once the cycle is complete, it handles them in site-ID order, which
// is elaboration order, and numbers events and new objects as it goes, so their IDs and the output order never
// depend on the order in which a simulator delivered the records.
//
// A record is either a payload, which the Chisel flow's sinks send and the generated half decodes, or a handler,
// which the C++ library queues and which emits its events itself.
class Runtime {
 public:
  explicit Runtime(Sites& sites);

  // Opens the trace at `path` and writes the design's manifest beside it, creating the folder if missing. Every sink
  // calls it at the start of the simulation, with the values of +eventtrace, +eventtrace_start, +eventtrace_stop, and
  // +eventtrace_chunk_bytes; only the first call counts. Until then the runtime ignores every record, so a simulation
  // run without +eventtrace pays only for the calls that deliver them.
  //
  // `start` and `stop` are the recording window's triggers, or empty to record from the first cycle or to the last.
  // Records are handled from the first cycle either way. `chunk_bytes` is a number of at least 1, in decimal or with
  // 0x in hex, or empty for 1 MiB.
  void open(const char* path, const char* start = "", const char* stop = "", const char* chunk_bytes = "");

  TraceWriter& writer() { return writer_; }

  // Takes one record whose payload is `words` 32-bit words. The payload is copied, since the caller owns it only
  // during the call. A cycle is complete once a record from a later cycle arrives or finish() is called.
  void accept(uint64_t cycle, unsigned site, const uint32_t* payload, unsigned words);

  // Takes one handler, run once the cycle is complete: after the cycle's payload records and before its commit, in
  // ascending `order`, with equal orders in the order they arrived.
  void queue(uint64_t cycle, unsigned order, std::function<void()> handler);

  // Whether a file was opened; until one is, every record is ignored, so a producer may skip building it. It stays
  // true after finish(), when a record is an error.
  bool is_open() const { return opened_; }

  // Writes the chunk of the cycles complete so far, every one before the cycle being buffered, and flushes the file.
  // The buffered cycle stays held, since records of it may still arrive. Does nothing before open() or after finish().
  void flush();

  // Handles the last cycle, writes the last chunk, and closes the file. Later calls do nothing, so every sink may call
  // it when the simulation ends.
  void finish();

  // The cycle being handled.
  uint64_t cycle() const { return cycle_; }

  // A sequence number by which the tracker tells one event's effects from another's. It counts events outside the
  // recording window too, so it is not the event's number in the trace.
  unsigned long long next_event_id() { return next_event_id_++; }

  // The next ID of an object type: each type counts from 0.
  unsigned long long create(unsigned object_type) { return next_object_ids_.at(object_type)++; }

  const char* site_name(unsigned site) const { return sites_.event(site).name; }

  // Stops at a record that breaks a rule of the tracked model, naming its event, site, and cycle. Records of
  // earlier cycles are already out, and continuing would need a guess about which effect wins.
  [[noreturn]] void violation(unsigned site, const char* format, ...) const;

  // Stops the run with a message, after writing out the records of earlier cycles. A run that stops this way, or at a
  // violation, keeps exactly the cycles complete before it; the events of the cycle being handled are dropped.
  [[noreturn]] void fail(const char* format, ...) const;

 private:
  // A payload record of the cycle being buffered.
  struct Record {
    unsigned site;
    std::size_t offset;  // of its payload in words_
  };

  // Starts buffering `cycle`, after handling the cycle buffered if `cycle` is later.
  void begin_cycle(uint64_t cycle);

  // Handles the buffered cycle, if any, appends what the window holds of it, and moves the window on.
  void complete_cycle();

  // Drops the events that the trace does not hold: all of them outside the recording window, and inside it those of
  // the objects created before it.
  void keep_recorded(bool window, std::vector<Emitted>& events);

  // Appends the waits' ends in the cycles before `cycle`, which have no records.
  void ends_before(uint64_t cycle);

  // Appends `cycle`, a later cycle than any appended: the ends of the waits `ends`, then the events that keep_recorded
  // chose. `window` is whether the recording window holds the cycle; outside it, nothing is written.
  void append(uint64_t cycle, bool window, const std::vector<std::string>& ends, const CycleEvents& events);

  // Ends the trace with its last cycle, `cycle`, as a final empty chunk unless a record of it was written.
  void write_last(uint64_t cycle);

  // Writes the chunk being built, if it has any records, and starts the next. Const so that a failure can write what
  // was recorded before it stops the run. False at a write error, after which nothing more is written.
  bool write_chunk() const;

  // Stops the run at the first error writing the trace, `error` being its errno, without writing again.
  [[noreturn]] void io_error(int error) const;

  // Parses `spec`, given as +`plusarg`, stopping the run if it is malformed or names what the sites lack.
  Trigger parse_trigger(const char* plusarg, const char* spec) const;

  // Points the writer at the event triggers that can still fire, given the window's state.
  void watch();

  Sites& sites_;
  std::FILE* out_ = nullptr;  // null until open(), and again once finish() closes it
  bool opened_ = false;
  std::string path_;              // the trace's, for messages
  mutable bool io_failed_ = false;  // whether a write failed, after which nothing more is written
  TraceWriter writer_;
  mutable std::string chunk_;       // the chunk's payload: complete cycles' events, after the first with cycle markers
  // 1 MiB by default: large enough that chunk headers cost nothing, small enough that a crash loses little.
  std::size_t chunk_bytes_ = std::size_t{1} << 20;
  uint64_t chunk_cycle_ = 0;        // the cycle of the chunk's first records
  uint64_t chunk_last_cycle_ = 0;   // the cycle of the chunk's last records
  std::optional<uint64_t> last_written_;  // the last cycle written, in any chunk
  LevelWaits level_;
  // A wait the encoder has begun: the number of the event that began it, and its subject.
  struct OpenWait {
    unsigned long long begin;
    Subject subject;
  };
  std::unordered_map<std::string, OpenWait> waits_;
  std::map<Subject, std::set<std::string>> waiting_;  // each subject's waits in waits_
  std::set<Subject> recorded_;      // the objects created inside the recording window, until they end
  unsigned long long written_ = 0;  // the events written: the next event's number in the trace
  uint64_t cycle_ = 0;              // the cycle being buffered, once `buffering_`
  bool buffering_ = false;          // whether a record has arrived, so that `cycle_` holds a cycle
  std::vector<Record> records_;
  std::vector<uint32_t> words_;
  std::vector<std::pair<unsigned, std::function<void()>>> handlers_;  // with their orders
  unsigned long long next_event_id_ = 0;
  std::vector<unsigned long long> next_object_ids_;
  bool finished_ = false;

  // The recording window: it opens at the cycle where start_ fires, and closes after the one where stop_ fires,
  // counting only events from the cycle it opened.
  enum class Window { Waiting, Open, Closed };
  Trigger start_, stop_;
  Window window_ = Window::Open;
};

}  // namespace eventtrace
