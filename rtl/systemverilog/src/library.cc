// oet's library: registering declarations and calls, queueing and running handlers, committing each cycle's effects
// and records, opening and finishing the trace, and the entry points that `OET_SETUP imports.
#include "support.h"

#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>

namespace oet {
namespace detail {

const ObjectType& register_object(ObjectType type) {
  Library& lib = library();
  type.index = static_cast<unsigned>(lib.types.size());
  lib.types.push_back(std::make_unique<ObjectType>(std::move(type)));
  return *lib.types.back();
}

std::string describe(const Object& o) { return std::string(type_name(o)) + "#" + std::to_string(o.id); }

uint64_t current_cycle() { return library().runtime().cycle(); }

void touch(Object& o) {
  Library::Running* r = library().running;
  if (r && std::find(r->touched.begin(), r->touched.end(), &o) == r->touched.end()) r->touched.push_back(&o);
}

bool recording() { return library().recording(); }

void queue(uint64_t cycle, CallSite where, std::function<void()> handler) {
  library().queue(cycle, where, std::move(handler));
}

void fail(const std::string& message) { library().fail(message); }


Library& Library::get() {
  // Never destroyed, so that collections and the exit handler can use it however late.
  static Library* const lib = new Library;
  return *lib;
}

void Library::fail(const std::string& message) const {
  const std::string full = context() + message;
  if (runtime_) runtime_->fail("%s", full.c_str());
  std::fprintf(stderr, "eventtrace: %s\n", full.c_str());
  std::abort();
}

std::string Library::context() const {
  if (!running) return "";
  const Call& call = *running->call;
  const std::string name = call.name + (call.count > 1 ? "[" + std::to_string(running->index) + "]" : "");
  const std::string cycle = std::to_string(runtime_->cycle());
  if (call.events.size() == 1)
    return call.events[0]->full_name() + " at site " + std::to_string(call.sites[running->index][0]) + " (call " +
           name + ", cycle " + cycle + "): ";
  return "call " + name + " (cycle " + cycle + "): ";
}

void Library::queue(uint64_t cycle, CallSite where, std::function<void()> handler) {
  const Call& call = *where.call;
  if (call.count > 1 && !where.indexed)
    fail("call " + call.name + " has " + std::to_string(call.count) + " indices, so oet::at takes " + call.name +
         "_call[index]");
  if (where.index >= call.count)
    fail("call " + call.name + " has " + std::to_string(call.count) + " indices, but is given index " +
         std::to_string(where.index));
  const unsigned slot = call.first_slot + where.index;
  if (last_cycle_[slot] == cycle)
    fail("call " + call.name + (call.count > 1 ? "[" + std::to_string(where.index) + "]" : "") +
         " fires twice in cycle " + std::to_string(cycle));
  last_cycle_[slot] = cycle;
  runtime_->queue(cycle, slot, [this, c = &call, index = where.index, h = std::move(handler)] {
    Running r{c, index, {}};
    running = &r;
    h();
    for (Object* o : r.touched) {
      if (!o->oet_assigns.empty() || !o->oet_moves.empty())
        fail(describe(*o) + " has effects that no event emitted on it");
      if (o->oet_created_by && o->oet_created == runtime_->cycle() && !o->oet_create_emitted)
        fail(describe(*o) + " was created, but its create event was not emitted on it");
    }
    running = nullptr;
  });
}

unsigned Library::site_of(const EventBase& event, bool blocked) const {
  const Call& call = *running->call;
  for (std::size_t k = 0; k < call.events.size(); ++k)
    if (call.events[k] == &event) return call.sites[running->index][k] + (blocked ? 1 : 0);
  fail(event.full_name() + " is emitted, but call " + call.name + " does not declare it");
}

void Library::handle(eventtrace::Runtime&, unsigned site, const uint32_t*) {
  fail("a payload record from site " + std::to_string(site) + " reached the C++ library");
}

void Library::commit(eventtrace::Runtime& rt) {
  std::stable_sort(records.begin(), records.end(), [](const Record& a, const Record& b) { return a.site < b.site; });
  eventtrace::TraceWriter& w = rt.writer();
  for (const Record& r : records) {
    w.begin(r.site);
    w.subject(r.subject);
    for (std::size_t i = 0; i < r.values.size(); ++i) {
      if (r.is_signed[i]) w.value_signed(static_cast<int64_t>(r.values[i]));
      else w.value(r.values[i]);
    }
    for (unsigned f = 0; f < 64; ++f)
      if (r.absent >> f & 1) w.absent(f);
    w.end();
  }
  records.clear();
  apply(rt);
}

void Library::open(const char* path, const char* start, const char* stop, const char* chunk_bytes) {
  if (runtime_) return;
  finalize();
  if (designs.empty())
    fail("the design's C++ names no design: add OET_DESIGN(\"<name>\") to name its manifest, <name>.eventtrace.json");
  if (designs.size() > 1) {
    std::string names;
    for (const std::string& n : designs) names += (names.empty() ? "" : ", ") + n;
    fail("the design's C++ names its design more than once, as " + names + ": keep one OET_DESIGN");
  }
  if (designs[0].empty() || designs[0].find('/') != std::string::npos)
    fail("OET_DESIGN(\"" + designs[0] + "\") names no file: give the design's name, without a /");
  const std::string manifest_path =
      (std::filesystem::path(path).parent_path() / (designs[0] + ".eventtrace.json")).string();
  if (std::filesystem::absolute(path).lexically_normal() == std::filesystem::absolute(manifest_path).lexically_normal())
    fail(std::string("the trace, ") + path + ", would overwrite the manifest: give it another name");
  runtime_.emplace(*this);
  runtime_->open(path, start, stop, chunk_bytes);
  std::ofstream out(manifest_path, std::ios::binary);
  if (!(out << manifest_)) fail("cannot write the manifest to " + manifest_path);
  // A simulation that ends through $stop or $fatal skips the final blocks, so the trace also finishes at exit.
  std::atexit([] { library().finish(); });
}

void Library::flush() {
  if (runtime_) runtime_->flush();
}

void Library::finish() {
  if (runtime_) runtime_->finish();
}

void Library::finalize() {
  // Every object type that a field, value, or cause names, so that each has its ID counter.
  for (EventBase* e : events) {
    if (e->subject) e->subject();
    if (e->cause) e->cause();
    for (const ValueDecl& v : e->values)
      if (v.type.kind == Kind::Id) v.type.object();
  }
  for (std::size_t i = 0; i < types.size(); ++i)
    for (const FieldDecl& f : types[i]->fields)
      if (f.type.kind == Kind::Id) f.type.object();

  // The events with sites, sorted by name, as the manifest lists them.
  std::vector<EventBase*> used;
  for (const Call* call : calls)
    for (EventBase* e : call->events)
      if (std::find(used.begin(), used.end(), e) == used.end()) used.push_back(e);
  std::stable_sort(used.begin(), used.end(),
                   [](const EventBase* a, const EventBase* b) { return a->full_name() < b->full_name(); });
  for (std::size_t i = 1; i < used.size(); ++i)
    if (used[i]->full_name() == used[i - 1]->full_name())
      fail("two oet::Event declarations are named " + used[i]->full_name() +
           "; sites sharing an event share its declaration");
  manifest_events_ = used;

  // Each event's fields, sorted by name: the subject fields it lists, its values, and its cause.
  for (EventBase* e : manifest_events_) {
    e->fields.clear();
    for (const EventBase::Listed& l : e->listed) {
      if (l.index < 0) fail(e->full_name() + " lists a field that its subject's OET_OBJECT does not");
      const FieldDecl& f = e->subject().fields[static_cast<unsigned>(l.index)];
      e->fields.push_back({f.name, f.type, l.optional, nullptr, EventBase::ManifestField::Source::Subject,
                           static_cast<unsigned>(l.index)});
    }
    for (std::size_t v = 0; v < e->values.size(); ++v)
      e->fields.push_back({e->values[v].name, e->values[v].type, e->values[v].optional, nullptr,
                           EventBase::ManifestField::Source::Value, static_cast<unsigned>(v)});
    if (e->cause)
      e->fields.push_back({"by", Type{Kind::Id, 0, nullptr, e->cause}, true,
                           e->lifecycle == Lifecycle::Abort ? "aborted_by" : "blocked_by",
                           EventBase::ManifestField::Source::Cause, 0});
    std::stable_sort(e->fields.begin(), e->fields.end(),
                     [](const auto& a, const auto& b) { return a.name < b.name; });
  }
  check_declarations();

  // Sites: for each call, each index, and each event it declares, in that order, a non-blocking site and, for an
  // event with a subject, a blocking one after it.
  site_events_.clear();
  unsigned slot = 0;
  for (Call* call : calls) {
    call->first_slot = slot;
    slot += call->count;
    call->sites.assign(call->count, {});
    for (unsigned index = 0; index < call->count; ++index)
      for (EventBase* e : call->events) {
        const unsigned event =
            static_cast<unsigned>(std::find(manifest_events_.begin(), manifest_events_.end(), e) - manifest_events_.begin());
        call->sites[index].push_back(static_cast<unsigned>(site_events_.size()));
        site_events_.push_back({event, false});
        if (e->subject) site_events_.push_back({event, true});
      }
  }
  last_cycle_.assign(slot, std::nullopt);

  // What the recording window's event triggers and the trace's encoding read.
  infos_.clear();
  field_infos_.assign(manifest_events_.size(), {});
  variant_infos_.clear();
  std::size_t variant_lists = 0;
  for (const EventBase* e : manifest_events_)
    for (const auto& f : e->fields) variant_lists += f.type.kind == Kind::Enum;
  variant_infos_.reserve(variant_lists);
  names_.clear();
  names_.reserve(manifest_events_.size());
  for (std::size_t i = 0; i < manifest_events_.size(); ++i) {
    const EventBase* e = manifest_events_[i];
    names_.push_back(e->full_name());
    for (const auto& f : e->fields) {
      const eventtrace::EnumVariant* variants = nullptr;
      unsigned count = 0;
      if (f.type.kind == Kind::Enum) {
        variant_infos_.emplace_back();
        for (const auto& [name, value] : f.type.enum_decl()->variants) variant_infos_.back().push_back({name.c_str(), value});
        variants = variant_infos_.back().data();
        count = static_cast<unsigned>(variant_infos_.back().size());
      }
      field_infos_[i].push_back({f.name.c_str(), f.type.kind == Kind::SInt, variants, count, f.optional});
    }
    infos_.push_back({names_.back().c_str(), field_infos_[i].empty() ? nullptr : field_infos_[i].data(),
                      static_cast<unsigned>(field_infos_[i].size()), e->subject != nullptr});
  }

  manifest_ = build_manifest();
  sha256_ = sha256(manifest_);
}

}  // namespace detail

void fail(const std::string& message) { detail::fail(message); }

Call::Call(const char* n, Events list) : Call(n, 1, list) {}

Call::Call(const char* n, unsigned c, Events list) : name(n), count(c) {
  for (detail::EventBase& e : list) events.push_back(&e);
  detail::library().calls.push_back(this);
}


}  // namespace oet


// The SystemVerilog side's entry points, which `OET_SETUP imports: the first opens the trace given as
// +eventtrace=<path>, with the recording window's triggers and the chunk size, and the manifest beside it as
// <design>.eventtrace.json.
extern "C" void oet_open(const char* path, const char* start, const char* stop, const char* chunk_bytes) {
  oet::detail::library().open(path, start, stop, chunk_bytes);
}

// Writes the cycles complete so far to the trace and flushes the file, for a design that calls it during a long run.
extern "C" void oet_flush() { oet::detail::library().flush(); }

// Finishes the trace, from `OET_SETUP's final block.
extern "C" void oet_finish() { oet::detail::library().finish(); }

