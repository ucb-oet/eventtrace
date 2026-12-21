// EventTrace runtime's implementation: the trace's encoding into chunks, the per-cycle buffering that orders records,
// the level form of waits, and the recording window's triggers.
#include "eventtrace_runtime.h"

#include <algorithm>
#include <bitset>
#include <cerrno>
#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <system_error>

namespace eventtrace {

// The trace format of docs/formats.md.
namespace {
constexpr char kMagic[] = "UCBOET";
constexpr unsigned kFormatVersion = 4;
constexpr uint64_t kCycleCode = 0;      // a record's code for a cycle marker
constexpr uint64_t kEndCode = 1;        // a record's code for the end of a wait
constexpr uint64_t kFirstSiteCode = 4;  // the code of site 0's events; codes 2 and 3 are reserved
// The last valid cycle, 2^64 - 2, so that the cycle after any event's, where its effects hold, is a cycle too.
constexpr uint64_t kLastCycle = ~uint64_t{0} - 1;

// The value of hex digit `c`, or -1 if it is not one.
int hex_digit(char c) {
  if (c >= '0' && c <= '9') return c - '0';
  if (c >= 'a' && c <= 'f') return c - 'a' + 10;
  if (c >= 'A' && c <= 'F') return c - 'A' + 10;
  return -1;
}
}  // namespace

// A cycle as printf's %llu takes it.
static unsigned long long ull(uint64_t v) { return static_cast<unsigned long long>(v); }

// The trace holds only the present fields' values, so a field's value follows those of the present fields before it.
bool Trigger::matches(unsigned site, const std::string& values, uint64_t absent) const {
  if (site >= sites.size() || !sites[site]) return false;
  std::vector<uint64_t> present;
  uint64_t v = 0;
  unsigned shift = 0;
  for (const char c : values) {
    v |= uint64_t(static_cast<unsigned char>(c) & 0x7f) << shift;
    shift += 7;
    if (!(c & 0x80)) {
      present.push_back(v);
      v = shift = 0;
    }
  }
  for (const auto& [field, value] : fields) {
    if (field < 64 && (absent >> field & 1)) return false;
    const uint64_t before = field < 64 ? absent & ((uint64_t{1} << field) - 1) : absent;
    const std::size_t index = field - std::bitset<64>(before).count();
    if (index >= present.size() || present[index] != value) return false;
  }
  return true;
}

void TraceWriter::put_varint(std::string& s, uint64_t v) {
  for (; v >= 0x80; v >>= 7) s.push_back(static_cast<char>(v | 0x80));
  s.push_back(static_cast<char>(v));
}

void TraceWriter::put_fixed(std::string& s, uint64_t v, unsigned bytes) {
  for (unsigned i = 0; i < bytes; ++i, v >>= 8) s.push_back(static_cast<char>(v & 0xff));
}

void TraceWriter::begin(unsigned site) {
  site_ = site;
  subject_ = 0;
  absent_ = 0;
  values_.clear();
}

// The event's code, its subject if its event has one, the mask of its absent optional fields if it has any, where bit
// j stands for its j-th optional field, then its present values.
void TraceWriter::end() {
  const EventInfo& info = sites_->event(site_);
  std::string& out = cycle_.bytes;
  const std::size_t start = out.size();
  put_varint(out, site_ + kFirstSiteCode);
  const std::size_t code = out.size() - start;
  if (info.has_subject) put_varint(out, subject_);
  uint64_t mask = 0;
  unsigned optional = 0;
  for (unsigned f = 0; f < info.field_count; ++f) {
    if (!info.fields[f].optional) continue;
    if (f < 64 && optional < 64 && (absent_ >> f & 1)) mask |= uint64_t{1} << optional;
    ++optional;
  }
  if (optional) put_varint(out, mask);
  out += values_;
  Emitted e{site_, start, out.size() - start, std::nullopt, {}, info.has_subject && info.ends_subject,
            (sites_->assigns(site_) & ~absent_) != 0, info.has_subject && info.creates_subject};
  if (info.has_subject) e.subject = Subject{subjects_of_[site_], subject_};
  if (info.has_subject && sites_->blocks(site_)) {
    // The wait's event, by its number, then its subject, absent mask, and values.
    put_fixed(e.wait, events_of_[site_], 4);
    e.wait.append(out, start + code, e.size - code);
  }
  cycle_.events.push_back(std::move(e));
  for (Trigger* t : watching_)
    if (!t->hit && t->matches(site_, values_, absent_)) t->hit = true;
}

void TraceWriter::number(const Sites& sites) {
  sites_ = &sites;
  std::map<std::string, unsigned> events, subjects;
  for (unsigned s = 0; s < sites.site_count(); ++s) {
    const std::string name = sites.event(s).name;
    events_of_.push_back(events.emplace(name, events.size()).first->second);
    // An event with a subject is named after the subject's type, as instruction.decode.
    const std::string type = name.substr(0, name.find('.'));
    subjects_of_.push_back(subjects.emplace(type, subjects.size()).first->second);
  }
}

std::string TraceWriter::header(const char* manifest_sha256) {
  std::string header = kMagic;
  put_fixed(header, kFormatVersion, 2);
  for (int i = 0; i < 64; i += 2) {
    const int high = hex_digit(manifest_sha256[i]);
    const int low = high < 0 ? -1 : hex_digit(manifest_sha256[i + 1]);
    if (low < 0) return {};
    header.push_back(static_cast<char>(high << 4 | low));
  }
  return manifest_sha256[64] == '\0' ? header : std::string();
}

CycleEvents TraceWriter::take_cycle() {
  CycleEvents events;
  std::swap(events, cycle_);
  return events;
}

std::vector<std::pair<uint64_t, std::string>> LevelWaits::ends_before(uint64_t cycle) {
  std::vector<std::pair<uint64_t, std::string>> gone;
  for (const auto& [key, wait] : open_)
    if (wait.last + 1 < cycle) gone.emplace_back(wait.last + 1, key);
  std::sort(gone.begin(), gone.end());
  for (const auto& end : gone) forget(end.second);
  return gone;
}

std::vector<std::string> LevelWaits::complete(uint64_t cycle, std::vector<Emitted>& events) {
  std::set<std::string> reported;
  for (const Emitted& e : events)
    if (!e.wait.empty()) reported.insert(e.wait);
  std::vector<std::string> ends;
  for (const auto& [key, wait] : open_)
    if (!reported.count(key)) ends.push_back(key);
  for (const std::string& key : ends) forget(key);
  std::vector<Emitted> kept;
  for (Emitted& e : events) {
    if (e.wait.empty()) {
      kept.push_back(std::move(e));
      continue;
    }
    const auto open = open_.find(e.wait);
    if (open == open_.end()) {
      open_.emplace(e.wait, Open{*e.subject, cycle, cycle});
      waiting_[*e.subject].insert(e.wait);
      kept.push_back(std::move(e));
    } else if (open->second.last < cycle) {
      open->second.last = cycle;
      const auto assigned = assigned_.find(*e.subject);
      if (assigned != assigned_.end() && assigned->second > open->second.begin) {
        open->second.begin = cycle;
        ends.push_back(e.wait);
        kept.push_back(std::move(e));
      }
    }
  }
  events = std::move(kept);
  for (const Emitted& e : events) {
    if (!e.subject) continue;
    if (e.assigns && waiting_.count(*e.subject)) assigned_[*e.subject] = cycle;
    if (e.ends) {
      const auto waits = waiting_.find(*e.subject);
      if (waits == waiting_.end()) continue;
      for (const std::string& key : waits->second) open_.erase(key);
      waiting_.erase(waits);
      assigned_.erase(*e.subject);
    }
  }
  return ends;
}

void LevelWaits::forget(const std::string& key) {
  const auto open = open_.find(key);
  const Subject subject = open->second.subject;
  open_.erase(open);
  const auto waits = waiting_.find(subject);
  waits->second.erase(key);
  if (waits->second.empty()) {
    waiting_.erase(waits);
    assigned_.erase(subject);
  }
}

Runtime::Runtime(Sites& sites) : sites_(sites), next_object_ids_(sites.object_type_count(), 0) {
  writer_.number(sites);
}

void Runtime::open(const char* path, const char* start, const char* stop, const char* chunk_bytes) {
  if (opened_) return;
  start_ = parse_trigger("eventtrace_start", start);
  stop_ = parse_trigger("eventtrace_stop", stop);
  if (*chunk_bytes) {
    char* end = nullptr;
    const unsigned long long size = std::strtoull(chunk_bytes, &end, 0);
    if (*chunk_bytes == '-' || *end != '\0' || size < 1)
      fail("+eventtrace_chunk_bytes=%s: the chunk size is not a number of at least 1", chunk_bytes);
    chunk_bytes_ = static_cast<std::size_t>(size);
  }
  window_ = start_.mode == Trigger::Mode::None ? Window::Open : Window::Waiting;
  watch();
  const std::string header = TraceWriter::header(sites_.manifest_sha256());
  if (header.empty()) fail("the site table's manifest hash, %s, is not 64 hex digits", sites_.manifest_sha256());
  const std::string design = sites_.design();
  if (design.empty() || design.find('/') != std::string::npos)
    fail("the design's name, \"%s\", names no file: give it without a /", design.c_str());
  const std::filesystem::path folder = std::filesystem::path(path).parent_path();
  const std::filesystem::path manifest_path = folder / (design + ".eventtrace.json");
  if (std::filesystem::absolute(path).lexically_normal() == std::filesystem::absolute(manifest_path).lexically_normal())
    fail("the trace, %s, would overwrite the manifest: give it another name", path);
  std::error_code error;
  if (!folder.empty()) std::filesystem::create_directories(folder, error);
  if (error) fail("cannot create %s for the trace: %s", folder.string().c_str(), error.message().c_str());
  // The manifest first, so that a reader that finds the trace finds its manifest too.
  std::FILE* const manifest = std::fopen(manifest_path.string().c_str(), "wb");
  const std::string text = sites_.manifest();
  if (!manifest || std::fwrite(text.data(), 1, text.size(), manifest) != text.size() || std::fclose(manifest) != 0)
    fail("cannot write the manifest %s: %s", manifest_path.string().c_str(), std::strerror(errno));
  path_ = path;
  out_ = std::fopen(path, "wb");
  if (!out_) fail("cannot open %s for the trace", path);
  opened_ = true;
  if (std::fwrite(header.data(), 1, header.size(), out_) != header.size()) io_error(errno);
}

void Runtime::accept(uint64_t cycle, unsigned site, const uint32_t* payload, unsigned words) {
  if (!opened_) return;
  if (finished_) fail("record from site %u at cycle %llu arrived after the stream ended", site, ull(cycle));
  if (site >= sites_.site_count()) fail("record from unknown site %u at cycle %llu", site, ull(cycle));
  if (words != sites_.payload_words(site))
    fail("site %u sent %u payload words, but the generated site table expects %u; is the build stale?", site, words,
         sites_.payload_words(site));
  if (buffering_ && cycle < cycle_)
    fail("record from site %u at cycle %llu arrived after cycle %llu began", site, ull(cycle), ull(cycle_));
  if (cycle > kLastCycle)
    fail("record from site %u at cycle %llu is past the last valid cycle, %llu", site, ull(cycle), ull(kLastCycle));
  begin_cycle(cycle);
  records_.push_back({site, words_.size()});
  words_.insert(words_.end(), payload, payload + words);
}

void Runtime::queue(uint64_t cycle, unsigned order, std::function<void()> handler) {
  if (!opened_) return;
  if (finished_) fail("handler %u at cycle %llu arrived after the stream ended", order, ull(cycle));
  if (buffering_ && cycle < cycle_)
    fail("handler %u at cycle %llu arrived after cycle %llu began", order, ull(cycle), ull(cycle_));
  if (cycle > kLastCycle)
    fail("handler %u at cycle %llu is past the last valid cycle, %llu", order, ull(cycle), ull(kLastCycle));
  begin_cycle(cycle);
  handlers_.emplace_back(order, std::move(handler));
}

void Runtime::begin_cycle(uint64_t cycle) {
  if (buffering_ && cycle == cycle_) return;
  complete_cycle();
  cycle_ = cycle;
  buffering_ = true;
}

void Runtime::flush() {
  if (!out_) return;
  if (!write_chunk()) io_error(errno);
  if (std::fflush(out_) != 0) io_error(errno);
}

void Runtime::finish() {
  if (finished_) return;
  complete_cycle();
  finished_ = true;
  if (!out_) return;
  // The trace's last cycle is the last one any record arrived in; a wait still open there is left open.
  if (buffering_ && window_ == Window::Open) write_last(cycle_);
  if (!write_chunk()) io_error(errno);
  std::FILE* const out = out_;
  out_ = nullptr;
  if (std::fclose(out) != 0) io_error(errno);
  if (window_ == Window::Waiting)
    std::fprintf(stderr, "eventtrace: +eventtrace_start=%s never fired, so the trace has no events\n", start_.spec.c_str());
  else if (window_ == Window::Open && stop_.mode != Trigger::Mode::None)
    std::fprintf(stderr, "eventtrace: +eventtrace_stop=%s never fired, so the trace runs to the end\n",
                 stop_.spec.c_str());
}

void Runtime::complete_cycle() {
  if (!buffering_) return;
  std::sort(records_.begin(), records_.end(), [](const Record& a, const Record& b) { return a.site < b.site; });
  for (std::size_t i = 0; i < records_.size(); ++i) {
    const Record& r = records_[i];
    // A site fires at most once per cycle; two sinks sharing a site ID, as with Definition/Instance, break that.
    if (i > 0 && records_[i - 1].site == r.site) fail("site %u fired twice in cycle %llu", r.site, ull(cycle_));
    sites_.handle(*this, r.site, words_.data() + r.offset);
  }
  std::stable_sort(handlers_.begin(), handlers_.end(), [](const auto& a, const auto& b) { return a.first < b.first; });
  for (const auto& h : handlers_) h.second();
  sites_.commit(*this);
  CycleEvents events = writer_.take_cycle();
  // The waits that ended in the cycles since the last one with records, which the window holds as it stood then.
  ends_before(cycle_);
  // Whether t has fired by this cycle: a cycle trigger once its cycle is reached, an event trigger if one of this
  // cycle's events matched it.
  const auto fires = [this](const Trigger& t) {
    return t.mode == Trigger::Mode::Cycle ? cycle_ >= t.cycle : t.hit;
  };
  if (window_ == Window::Waiting && fires(start_)) window_ = Window::Open;
  // A stop cycle without records closes the window before the next cycle that has some, and is the trace's last.
  if (window_ == Window::Open && stop_.mode == Trigger::Mode::Cycle && cycle_ > stop_.cycle) {
    window_ = Window::Closed;
    write_last(stop_.cycle);
  }
  keep_recorded(window_ == Window::Open, events.events);
  const std::vector<std::string> ends = level_.complete(cycle_, events.events);
  append(cycle_, window_ == Window::Open, ends, events);
  // The window's last cycle ends its trace: its chunk is written, and the cycle with it.
  if (window_ == Window::Open && stop_.mode != Trigger::Mode::None && fires(stop_)) {
    window_ = Window::Closed;
    write_last(cycle_);
    flush();
  }
  start_.hit = stop_.hit = false;
  watch();
  records_.clear();
  words_.clear();
  handlers_.clear();
}

// A chunk's header is its first cycle and its payload's length, 8 and 4 bytes.
void Runtime::ends_before(uint64_t cycle) {
  const auto ends = level_.ends_before(cycle);
  for (std::size_t at = 0; at < ends.size();) {
    const uint64_t end = ends[at].first;
    std::vector<std::string> keys;
    for (; at < ends.size() && ends[at].first == end; ++at) keys.push_back(ends[at].second);
    const bool passed = stop_.mode == Trigger::Mode::Cycle && end > stop_.cycle;
    CycleEvents none;
    append(end, window_ == Window::Open && !passed, keys, none);
  }
}

void Runtime::keep_recorded(bool window, std::vector<Emitted>& events) {
  if (!window) {
    events.clear();
    recorded_.clear();
    return;
  }
  std::vector<Emitted> kept;
  for (Emitted& e : events) {
    if (e.creates) recorded_.insert(*e.subject);
    if (!e.subject || recorded_.count(*e.subject)) kept.push_back(std::move(e));
  }
  // An object ended in this cycle exists in it, so its other events of the cycle are kept whatever their order.
  for (const Emitted& e : kept)
    if (e.ends) recorded_.erase(*e.subject);
  events = std::move(kept);
}

void Runtime::append(uint64_t cycle, bool window, const std::vector<std::string>& ends, const CycleEvents& events) {
  std::vector<unsigned long long> begins;
  for (const std::string& key : ends) {
    const auto wait = waits_.find(key);
    if (wait == waits_.end()) continue;
    waiting_[wait->second.subject].erase(key);
    if (window) begins.push_back(wait->second.begin);
    waits_.erase(wait);
  }
  std::sort(begins.begin(), begins.end());
  std::string payload;
  for (const unsigned long long begin : begins) {
    TraceWriter::put_varint(payload, kEndCode);
    TraceWriter::put_varint(payload, written_ - begin);
  }
  // keep_recorded left events only in the window's cycles, so each is written.
  for (const Emitted& e : events.events) {
    if (!e.wait.empty()) {
      waits_[e.wait] = OpenWait{written_, *e.subject};
      waiting_[*e.subject].insert(e.wait);
    }
    payload.append(events.bytes, e.start, e.size);
    ++written_;
  }
  for (const Emitted& e : events.events) {
    if (!e.ends || !e.subject) continue;
    const auto waits = waiting_.find(*e.subject);
    if (waits == waiting_.end()) continue;
    for (const std::string& key : waits->second) waits_.erase(key);
    waiting_.erase(waits);
  }
  if (!window || payload.empty()) return;
  // A chunk starts at its first cycle; each later cycle follows a marker with its distance from the one before.
  std::string marker;
  if (!chunk_.empty()) {
    TraceWriter::put_varint(marker, kCycleCode);
    TraceWriter::put_varint(marker, cycle - chunk_last_cycle_);
  }
  // A chunk's header gives its payload's length in 32 bits.
  if (chunk_.size() + marker.size() + payload.size() > 0xffffffffu)
    fail("cycle %llu would make a chunk's payload pass 4 GiB, the most a chunk holds", ull(cycle));
  if (chunk_.empty()) chunk_cycle_ = cycle;
  chunk_ += marker;
  chunk_ += payload;
  chunk_last_cycle_ = cycle;
  last_written_ = cycle;
  if (chunk_.size() >= chunk_bytes_ && !write_chunk()) io_error(errno);
}

void Runtime::write_last(uint64_t cycle) {
  if (!out_) return;
  if (!write_chunk()) io_error(errno);
  if (last_written_ && cycle <= *last_written_) return;
  std::string header;
  TraceWriter::put_fixed(header, cycle, 8);
  TraceWriter::put_fixed(header, 0, 4);
  if (std::fwrite(header.data(), 1, header.size(), out_) != header.size()) io_error(errno);
  last_written_ = cycle;
}

bool Runtime::write_chunk() const {
  if (!out_ || io_failed_ || chunk_.empty()) return !io_failed_;
  std::string header;
  TraceWriter::put_fixed(header, chunk_cycle_, 8);
  TraceWriter::put_fixed(header, chunk_.size(), 4);
  const bool ok = std::fwrite(header.data(), 1, header.size(), out_) == header.size() &&
                  std::fwrite(chunk_.data(), 1, chunk_.size(), out_) == chunk_.size();
  chunk_.clear();
  if (!ok) io_failed_ = true;
  return ok;
}

void Runtime::io_error(int error) const {
  io_failed_ = true;
  fail("cannot write the trace %s: %s", path_.c_str(), std::strerror(error));
}

// Matches events against only the event triggers that can still fire.
void Runtime::watch() {
  writer_.watching_.clear();
  if (window_ == Window::Waiting && start_.mode == Trigger::Mode::Event) writer_.watching_.push_back(&start_);
  if (window_ != Window::Closed && stop_.mode == Trigger::Mode::Event) writer_.watching_.push_back(&stop_);
}

Trigger Runtime::parse_trigger(const char* plusarg, const char* spec) const {
  Trigger t;
  t.spec = spec;
  if (t.spec.empty()) return t;
  // Parses all of `text` into `out` as strtoll or strtoull does with base 0, so 0x is hex and a leading 0 octal; a
  // signed value is kept as its 64-bit two's complement. False if text is empty, is not wholly a number, or is
  // negative for an unsigned field.
  const auto number = [&](const std::string& text, bool is_signed, uint64_t& out) {
    if (text.empty() || (!is_signed && text[0] == '-')) return false;
    char* end = nullptr;
    out = is_signed ? static_cast<uint64_t>(std::strtoll(text.c_str(), &end, 0)) : std::strtoull(text.c_str(), &end, 0);
    return *end == '\0';
  };
  if (t.spec.rfind("cycle:", 0) == 0) {
    uint64_t cycle;
    if (!number(t.spec.substr(6), false, cycle)) fail("+%s=%s: the cycle is not a number", plusarg, spec);
    t.mode = Trigger::Mode::Cycle;
    t.cycle = cycle;
    return t;
  }
  if (t.spec.rfind("event:", 0) != 0)
    fail("+%s=%s: a trigger is cycle:<n> or event:<name>[,<field>=<value>...]", plusarg, spec);
  t.mode = Trigger::Mode::Event;
  std::vector<std::string> parts;
  for (std::size_t from = 6, comma; from <= t.spec.size(); from = comma + 1) {
    comma = std::min(t.spec.find(',', from), t.spec.size());
    parts.push_back(t.spec.substr(from, comma - from));
  }
  const EventInfo* event = nullptr;
  t.sites.assign(sites_.site_count(), false);
  for (unsigned s = 0; s < sites_.site_count(); ++s) {
    if (parts[0] != sites_.event(s).name) continue;
    t.sites[s] = true;
    event = &sites_.event(s);
  }
  if (!event) fail("+%s=%s: no event is named %s", plusarg, spec, parts[0].c_str());
  for (std::size_t i = 1; i < parts.size(); ++i) {
    const std::size_t equals = parts[i].find('=');
    if (equals == std::string::npos) fail("+%s=%s: %s is not <field>=<value>", plusarg, spec, parts[i].c_str());
    const std::string name = parts[i].substr(0, equals), text = parts[i].substr(equals + 1);
    const FieldInfo* f = std::find_if(event->fields, event->fields + event->field_count,
                                      [&](const FieldInfo& f) { return name == f.name; });
    if (f == event->fields + event->field_count)
      fail("+%s=%s: event %s has no field %s", plusarg, spec, event->name, name.c_str());
    uint64_t value;
    const EnumVariant* variant = std::find_if(f->variants, f->variants + f->variant_count,
                                              [&](const EnumVariant& v) { return text == v.name; });
    if (variant != f->variants + f->variant_count) value = variant->value;
    else if (!number(text, f->is_signed, value))
      fail("+%s=%s: %s is not %s of field %s", plusarg, spec, text.c_str(), f->variants ? "a variant" : "a value",
           name.c_str());
    // The trace ZigZag-encodes a signed value, so the trigger compares encoded values.
    if (f->is_signed) value = (value << 1) ^ static_cast<uint64_t>(static_cast<int64_t>(value) >> 63);
    t.fields.push_back({static_cast<unsigned>(f - event->fields), value});
  }
  return t;
}

// A stop keeps the cycles complete before it, unless writing has already failed; a write error now is not reported
// over the reason for stopping.
void Runtime::violation(unsigned site, const char* format, ...) const {
  if (write_chunk() && out_) std::fflush(out_);
  std::fprintf(stderr, "eventtrace: %s at site %u (cycle %llu): ", site_name(site), site, ull(cycle_));
  va_list args;
  va_start(args, format);
  std::vfprintf(stderr, format, args);
  va_end(args);
  std::fputc('\n', stderr);
  std::abort();
}

void Runtime::fail(const char* format, ...) const {
  if (write_chunk() && out_) std::fflush(out_);
  std::fputs("eventtrace: ", stderr);
  va_list args;
  va_start(args, format);
  std::vfprintf(stderr, format, args);
  va_end(args);
  std::fputc('\n', stderr);
  std::abort();
}

}  // namespace eventtrace
