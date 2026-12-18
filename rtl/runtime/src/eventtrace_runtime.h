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
//
// One variant of an enum field: its name, and the value the field holds for it.
struct EnumVariant {
  const char* name;
  uint64_t value;
};

// One field of an event: its name, whether it is signed, its variants if it is an enum, and whether it is optional.
struct FieldInfo {
  const char* name;
  bool is_signed;               // ZigZag-encoded in the trace
  const EnumVariant* variants;  // an enum's variants, or null
  unsigned variant_count;
  bool optional;                // some site leaves it absent, so the trace's absent mask has a bit for it
};

// The event a site emits: its name, its fields, whether it has a subject, and whether it ends or creates it.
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

  // The number of sites; site IDs run from 0 below it.
  virtual unsigned site_count() const = 0;

  // The number of 32-bit words in a site's payload, which every record from that site must carry.
  virtual unsigned payload_words(unsigned site) const = 0;
  // A site's event: its name, and its fields in the manifest's order.
  virtual const EventInfo& event(unsigned site) const = 0;

  // Whether a site's records find their subject blocked, as the manifest's `blocks` says: each reports a wait.
  virtual bool blocks(unsigned site) const = 0;

  // The fields that a site's records assign to their subject, one bit each by position in the manifest's order.
  virtual uint64_t assigns(unsigned site) const = 0;

  // The number of object types; each type's index, below it, selects its own count of object IDs.
  virtual unsigned object_type_count() const = 0;

  // The design's manifest, as JSON text, which the runtime writes beside the trace.
  virtual const char* manifest() const = 0;

  // SHA-256 of the design's manifest, in hex, which the trace's header carries.
  virtual const char* manifest_sha256() const = 0;

  // The design's name, which names its manifest's file, <design>.eventtrace.json.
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
  // What fires the trigger: nothing, when none was given; reaching `cycle`; or an event matching `sites` and `fields`.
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

// One event a handler emitted: its site, the place of its encoding in its cycle's bytes, its subject, and what the
// waits need of it.
struct Emitted {
  unsigned site;
  std::size_t start;
  std::size_t size;
  std::optional<Subject> subject;
  std::string wait;  // for a blocking site's record, its wait: its event's number, then its encoding after the code
  bool ends;         // it ends its subject
  bool assigns;      // it assigns one of its subject's fields a value
  bool creates;      // it creates its subject
};

// The events of one cycle, in the order handlers emitted them: their encodings back to back, and each one's place.
struct CycleEvents {
  std::string bytes;
  std::vector<Emitted> events;
};

// The level form of waits: a blocking site reports a wait in every cycle it holds, and this works out where each
// begins and ends. It takes complete cycles in increasing order. A wait's first report passes on as its begin, and its
// next reports are left out while it holds, unless an event of a cycle after its begin assigned a field of its
// subject: then the report is written as the wait's end and a new begin in the same cycle, so that no assignment is
// lost. A wait ends in the first cycle without its report; its subject's end ends it with no end record.
class LevelWaits {
 public:
  // Removes the waits whose last report was before `cycle` - 1, and returns their ends, each (cycle, wait), in
  // increasing order of cycle: each ends in the cycle after its last report, which had none.
  std::vector<std::pair<uint64_t, std::string>> ends_before(uint64_t cycle);

  // Takes the events of `cycle`, the next complete cycle, after ends_before(cycle). Returns the waits that end in it,
  // and keeps in `events` the events to write.
  std::vector<std::string> complete(uint64_t cycle, std::vector<Emitted>& events);

 private:
  // An open wait: its subject, the cycle of its begin, and the cycle of its last report.
  struct Open {
    Subject subject;
    uint64_t begin;
    uint64_t last;
  };

  // Removes the open wait `key`, and its subject's last assignment once the subject has no open waits.
  void forget(const std::string& key);

  std::unordered_map<std::string, Open> open_;
  std::map<Subject, std::set<std::string>> waiting_;  // each subject's open waits
  std::map<Subject, uint64_t> assigned_;  // the last cycle an event assigned a field of a subject with open waits
};

// Encodes each event as docs/formats.md describes the trace. Handlers write each event they emit: its site, its subject
// if it has one, the positions of its absent fields, and the values of its present fields in the manifest's order. The
// trace holds them in that order; a handler may give them in any order, since the writer keeps each part apart.
//
// The writer does not check an event against its site's event: its frontend gives it events that fit. Chisel's
// generated encoders do by construction, and SystemVerilog OET checks each record before it reaches the writer.
class TraceWriter {
 public:
  // Starts an event emitted by `site`, with no subject, values, or absent fields yet.
  void begin(unsigned site);

  // Sets the event's subject: the ID of the object it is about.
  void subject(unsigned long long id) { subject_ = id; }

  // Appends the next present field's value as a varint.
  void value(uint64_t v) { put_varint(values_, v); }

  // Appends the next present field's value, ZigZag-encoded, as the trace carries signed fields.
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

  // Appends `v` to `s` as a varint: seven bits per byte, least significant first.
  static void put_varint(std::string& s, uint64_t v);

  // Appends the `bytes` low bytes of `v` to `s`, least significant first.
  static void put_fixed(std::string& s, uint64_t v, unsigned bytes);

  const Sites* sites_ = nullptr;    // the design's sites, which give each event's subject and optional fields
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
  // A runtime for the design whose generated half is `sites`, which supplies the site table and handles each record.
  explicit Runtime(Sites& sites);

  // Sends records to the file at `path`, creating its folder if missing, and first writes the design's manifest in
  // that folder as <design>.eventtrace.json, which makes the folder the run's bundle. Each sink calls it at the start
  // of the simulation with the path given as +eventtrace=<path>; the first call opens the file, and later calls do
  // nothing. Until a file is open, the runtime ignores every record, so a simulation run without the plusarg pays only
  // for the calls that deliver them. The run stops for a design name that names no file, or a trace path that is the
  // manifest's.
  //
  // `start` and `stop`, from +eventtrace_start and +eventtrace_stop, are the triggers of the recording window, or
  // empty to record from the first cycle or to the last. Records are handled from the first cycle either way; only
  // the window's cycles are written, without the events of objects created before it.
  //
  // `chunk_bytes`, from +eventtrace_chunk_bytes, is the size at which a chunk is written, at the end of a cycle: a
  // number of at least 1, in decimal or with 0x in hex, or empty for 1 MiB. The run stops for any other.
  void open(const char* path, const char* start = "", const char* stop = "", const char* chunk_bytes = "");

  // Where handlers write the events they emit.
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

  // A sequence number for the event a handler emits, which the tracker uses to tell one event's effects from
  // another's. It is internal: it counts events outside the recording window too, so it is not the event's number in
  // the trace, which is its position there.
  unsigned long long next_event_id() { return next_event_id_++; }

  // The next ID of an object type: each type counts from 0. Handlers call it for create events.
  unsigned long long create(unsigned object_type) { return next_object_ids_.at(object_type)++; }

  // The name of the event a site emits, for messages.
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

  // Starts buffering `cycle`, which is at or after the one buffered, after handling that one if `cycle` is later.
  void begin_cycle(uint64_t cycle);

  // Handles the buffered cycle, if any: its payload records in site-ID order, stopping if a site fired twice, then
  // its handlers by order, then the commit. Appends the ends of the waits that no longer hold, then the cycle's
  // events that the window writes less the repeated reports of waits, moves the window on, and clears the buffers for
  // the next cycle.
  void complete_cycle();

  // Keeps the events of the cycle being handled that the trace holds: none outside the recording window, and inside
  // it the events without a subject and those on the objects created inside it, which `recorded_` follows. An object
  // created before the window is left out of the trace, as docs/formats.md says.
  void keep_recorded(bool window, std::vector<Emitted>& events);

  // Appends the ends that the level form finds before `cycle`, each in a cycle of its own ends, which the window holds
  // while it is open and its stop cycle, if it has one, is not passed.
  void ends_before(uint64_t cycle);

  // Appends `cycle`, a later cycle than any appended, with the waits `ends` ends and its `events`, which keep_recorded
  // chose: ends the waits, writing their ends if `window`, the recording window, holds the cycle; begins those of the
  // events from blocking sites; and ends the waits of the subjects its events end. An end names its wait's begin by
  // how many events back it is.
  void append(uint64_t cycle, bool window, const std::vector<std::string>& ends, const CycleEvents& events);

  // Writes the trace's last cycle, `cycle`, as a final empty chunk, after the chunk being built, unless it is the last
  // cycle written; nothing is written after it.
  void write_last(uint64_t cycle);

  // Writes the chunk being built, if it has any records, and starts the next. Const so that a failure can write what
  // was recorded before it stops the run. False at a write error, after which nothing more is written.
  bool write_chunk() const;

  // Stops the run at the first error writing the trace, `error` being its errno, without writing again.
  [[noreturn]] void io_error(int error) const;

  // Parses `spec`, given as +`plusarg`, into a trigger, stopping the run if it is malformed or names an event, field,
  // or variant the sites lack. An empty spec gives a trigger whose mode is None.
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
  // The size at which a chunk is written, at the end of a cycle. By default 1 MiB: large enough that chunk headers cost
  // nothing, small enough that a crash loses little.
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
