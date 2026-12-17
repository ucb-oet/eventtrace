// oet's library, which holds the declarations, runs the handlers, and writes the trace through the runtime; and the
// collections' operations and the events' effects, which stage their changes with it. Part of oet.h.
#pragma once

#include "collections.h"

namespace oet {

namespace detail {

// The library's half of the runtime: the sites, the manifest, and the cycle's effects and records.
class Library final : public eventtrace::Sites, public eventtrace::Effects {
 public:
  // The one library, created on first use and never destroyed.
  static Library& get();

  // Declarations, in the order the design's C++ makes them.
  std::vector<std::unique_ptr<ObjectType>> types;
  std::vector<EventBase*> events;
  std::vector<Call*> calls;
  std::vector<CollectionDecl> collections;  // by index
  std::vector<std::string> designs;         // the names OET_DESIGN gives, one in a correct build

  // The run.
  // Opens the trace at `path`, with the recording window's triggers, and writes the manifest in its folder as
  // <design>.eventtrace.json, which makes the folder the run's bundle; the declarations are final from then on. Only
  // the first call does anything, and the trace finishes at exit if not before.
  void open(const char* path, const char* start, const char* stop, const char* chunk_bytes);
  // Writes the cycles complete so far and flushes the file; nothing before the trace opens or after it ends.
  void flush();
  // Handles the last cycle and ends the trace; later calls do nothing.
  void finish();
  // Whether the trace is open.
  bool recording() const { return runtime_ && runtime_->is_open(); }
  // The runtime, once the trace is open.
  eventtrace::Runtime& runtime() { return *runtime_; }
  // Stops the run with `message`, after the running handler's context, through the runtime when the trace is open,
  // so that what was written is flushed.
  [[noreturn]] void fail(const std::string& message) const;

  // The handler running, if any.
  struct Running {
    const Call* call;
    unsigned index;
    std::vector<Object*> touched;
  };
  Running* running = nullptr;
  // The running handler's event, site, call, and cycle, as a prefix for messages; empty outside a handler.
  std::string context() const;

  // Queues `handler` for `cycle` in its call slot's order. The run stops for a missing or out-of-range index or a
  // second call in one cycle, and, after the handler, for an object it touched with effects no event carried or a
  // create event it did not emit.
  void queue(uint64_t cycle, CallSite where, std::function<void()> handler);
  // The site of `event` for the running handler's call and index: the non-blocking one, or the blocking one after
  // it. The run stops if the call does not declare the event.
  unsigned site_of(const EventBase& event, bool blocked) const;

  // One record, buffered until the cycle's commit writes its records in site order.
  struct Record {
    unsigned site;
    unsigned long long subject;
    std::vector<uint64_t> values;
    std::vector<bool> is_signed;
    uint64_t absent;
  };
  std::vector<Record> records;

  // Stages a field write that a record carries, through the tracker's checks.
  void stage_assign(unsigned site, unsigned long long event, Object& o, const Object::PendingAssign& a) {
    assign(*runtime_, site, event, o, a.index, o.oet_type->fields[a.index].name.c_str(), a.set_once_taken, a.write);
  }
  // The tracker's effects, which the collections stage through detail::stage.
  using eventtrace::Effects::add;
  using eventtrace::Effects::destroy;
  using eventtrace::Effects::drop;
  using eventtrace::Effects::pop;
  using eventtrace::Effects::remove;

  // eventtrace::Sites
  // One site per call index and event, and a blocking site after each one whose event has a subject.
  unsigned site_count() const override { return static_cast<unsigned>(site_events_.size()); }
  // No site carries a payload: a handler emits its records in C++.
  unsigned payload_words(unsigned) const override { return 0; }
  // The manifest event that `site` records.
  const eventtrace::EventInfo& event(unsigned site) const override { return infos_[site_events_[site].event]; }
  // Whether `site` is the blocking site of its call index and event, whose records report a wait.
  bool blocks(unsigned site) const override { return site_events_[site].blocks; }
  // The manifest fields that the event of `site` takes from its subject's fields, which its records assign.
  uint64_t assigns(unsigned site) const override { return assigns_[site_events_[site].event]; }
  // The declared object types, each with its own ID counter.
  unsigned object_type_count() const override { return static_cast<unsigned>(types.size()); }
  // The manifest's JSON, built when the trace opens, which the runtime writes beside the trace.
  const char* manifest() const override { return manifest_.c_str(); }
  // SHA-256 of the manifest, computed when the trace opens.
  const char* manifest_sha256() const override { return sha256_.c_str(); }
  // The name OET_DESIGN gives, which names the manifest's file; open() checks that there is exactly one.
  const char* design() const override { return designs.empty() ? "" : designs[0].c_str(); }
  // Never called, as no record arrives with a payload; it stops the run.
  void handle(eventtrace::Runtime&, unsigned, const uint32_t*) override;
  // Writes the cycle's buffered records in site order, then applies the cycle's staged effects.
  void commit(eventtrace::Runtime& rt) override;

 private:
  // Only get() constructs it.
  Library() = default;
  // Completes the declarations when the trace opens: registers every object type they name, sorts the events with
  // sites by name and gives each its manifest fields, checks the rules, numbers the sites, and builds what the
  // recording window's triggers read, the manifest, and its hash.
  void finalize();
  // Stops the run on a declaration that breaks a rule the compiler cannot check: names, reserved and repeated field
  // names, field and parent counts, enums sharing a name, lifecycles and causes without a subject, how events list
  // const fields, call indices, and collection sizes.
  void check_declarations() const;
  // The manifest's JSON, laid out as ManifestGen writes it.
  std::string build_manifest() const;

  std::optional<eventtrace::Runtime> runtime_;
  // A site's event, as its index among the manifest's events, and whether the site's records find the subject
  // blocked.
  struct SiteEvent {
    unsigned event;  // index among the manifest's events
    bool blocks;
  };
  std::vector<SiteEvent> site_events_;
  std::vector<EventBase*> manifest_events_;  // the events with sites, sorted by name
  std::vector<eventtrace::EventInfo> infos_;
  std::vector<uint64_t> assigns_;  // by manifest event, its subject fields, one bit each by position
  std::vector<std::vector<eventtrace::FieldInfo>> field_infos_;
  std::vector<std::vector<eventtrace::EnumVariant>> variant_infos_;
  std::vector<std::optional<uint64_t>> last_cycle_;  // per call slot, for the once-per-cycle rule
  std::vector<std::string> names_;  // the manifest events' names, which infos_ points into
  std::string manifest_, sha256_;
};

// The library, as Library::get() returns it.
inline Library& library() { return Library::get(); }

// The design's name, as OET_DESIGN gives it, registered when the program starts.
struct DesignName {
  explicit DesignName(const char* name) { library().designs.push_back(name); }
};

template <class C, class... Sizes>
C make_collection(const CollectionDecl& decl, const char* name, Sizes... sizes) {
  Library& lib = library();
  const auto index = static_cast<unsigned>(lib.collections.size());
  lib.collections.push_back(decl);
  return C(lib, index, name, sizes...);  // constructed in place, so the tracker keeps its address
}

}  // namespace detail

template <class V, detail::Property P, bool IsParent>
Field<V, P, IsParent>& Field<V, P, IsParent>::operator=(const V& v) {
  detail::Library& lib = detail::library();
  if (!lib.running) detail::fail("a field is assigned outside a handler");
  if (!owner_) detail::fail("a field is assigned that OET_OBJECT does not list, or of an object the library did not create");
  const detail::FieldDecl& decl = owner_->oet_type->fields[index_];
  if (!v.is_set()) detail::fail(detail::describe(*owner_) + "." + decl.name + " is assigned an unset value");
  if (P == detail::Property::Const && owner_->oet_created != detail::current_cycle())
    detail::fail(detail::describe(*owner_) + "." + decl.name + " is const, so only its create event assigns it");
  for (const Object::PendingAssign& a : owner_->oet_assigns)
    if (a.index == index_)
      detail::fail(detail::describe(*owner_) + "." + decl.name + " is assigned twice before an event is emitted on it");
  const bool taken = P == detail::Property::SetOnce && value_.is_set();
  owner_->oet_assigns.push_back({index_, v.encoded(), taken, [this, v] { value_ = v; }});
  detail::touch(*owner_);
  return *this;
}

namespace detail {

// Stops the run unless a handler is running; `what` names the call, such as "rob.add".
inline void require_handler(const std::string& what) {
  if (!library().running) fail(what + " is called outside a handler");
}

// Stages `effect`, one of the tracker's, for the next event emitted on `o`, which applies it with its site and ID.
template <class T, class F>
void stage(T& o, F effect) {
  o.oet_moves.push_back([effect](unsigned site, unsigned long long event) {
    Library& lib = library();
    effect(lib, lib.runtime(), site, event);
  });
  touch(o);
}

}  // namespace detail

template <class T>
void Collection<T>::add(T& o) {
  detail::require_handler(std::string(impl_.name()) + ".add");
  detail::stage(o, [this, &o](auto& lib, auto& rt, unsigned site, auto event) { lib.add(rt, site, event, impl_, o); });
}

template <class T>
void Collection<T>::remove(T& o) {
  detail::require_handler(std::string(impl_.name()) + ".remove");
  detail::stage(o, [this, &o](auto& lib, auto& rt, unsigned site, auto event) { lib.remove(rt, site, event, impl_, o); });
}

template <class T, class Self>
T& detail::QueueOps<T, Self>::pop(std::size_t k) {
  require_handler(this->name() + ".pop");
  T& o = k == 0 ? this->head() : this->at(k);
  stage(o, [this, &o](auto& lib, auto& rt, unsigned site, auto event) { lib.pop(rt, site, event, impl(), o); });
  return o;
}

template <class T, class Self>
View<T> detail::QueueOps<T, Self>::clear() {
  require_handler(this->name() + ".clear");
  return leaving(this->members(), this->name() + ".clear()");
}

template <class T, class Self>
View<T> detail::QueueOps<T, Self>::leaving(std::vector<T*> members, const std::string& what) {
  for (T* m : members)
    stage(*m, [this, m](auto& lib, auto& rt, unsigned site, auto event) { lib.drop(rt, site, event, impl(), *m); });
  return View<T>(std::move(members), what);
}

template <class T>
void Queue<T>::add(T& o) {
  detail::require_handler(std::string(impl_.name()) + ".add");
  detail::stage(o, [this, &o](auto& lib, auto& rt, unsigned site, auto event) { lib.add(rt, site, event, impl_, o); });
}

template <class T>
View<T> Queue<T>::drop_youngest(std::size_t k) {
  const std::string what = std::string(impl_.name()) + ".drop_youngest(" + std::to_string(k) + ")";
  detail::require_handler(what);
  const std::vector<T*>& members = impl_.members();
  if (k > members.size())
    detail::fail("drop_youngest(" + std::to_string(k) + ") found only " + std::to_string(members.size()) +
                 " members of " + impl_.name());
  return this->leaving(std::vector<T*>(members.end() - static_cast<std::ptrdiff_t>(k), members.end()), what);
}

template <class T>
void Rob<T>::add(uint64_t key, T& o) {
  detail::require_handler(std::string(impl_.name()) + ".add");
  detail::stage(o, [this, &o, key](auto& lib, auto& rt, unsigned site, auto event) {
    lib.add(rt, site, event, impl_, o, key);
  });
}

template <class T>
T& Rob<T>::operator()(uint64_t key) const {
  T* o = impl_.find(key);
  if (!o) detail::fail(std::string(impl_.name()) + " has no member with key " + std::to_string(key));
  return *o;
}

template <class T>
View<T> Rob<T>::rollback(uint64_t new_tail) {
  const std::string what = std::string(impl_.name()) + ".rollback(" + std::to_string(new_tail) + ")";
  detail::require_handler(what);
  std::optional<std::vector<T*>> members = impl_.following(new_tail);
  if (!members)
    detail::fail("rolls " + std::string(impl_.name()) + " back to key " + std::to_string(new_tail) +
                 ", which is neither a live key nor its tail, " + std::to_string(*impl_.next()));
  return this->leaving(std::move(*members), what);
}

template <class T>
void Map<T>::add(uint64_t key, T& o) {
  detail::require_handler(std::string(impl_.name()) + ".add");
  detail::stage(o, [this, &o, key](auto& lib, auto& rt, unsigned site, auto event) {
    lib.add(rt, site, event, impl_, o, key);
  });
}

template <class T>
void Map<T>::remove(T& o) {
  detail::require_handler(std::string(impl_.name()) + ".remove");
  detail::stage(o, [this, &o](auto& lib, auto& rt, unsigned site, auto event) { lib.remove(rt, site, event, impl_, o); });
}

template <class T>
T& Map<T>::operator()(uint64_t key) const {
  T* o = impl_.find(key);
  if (!o) detail::fail(std::string(impl_.name()) + " has no member with key " + std::to_string(key));
  return *o;
}

template <class T, class Values>
void Event<T, Values>::destroy_subject(unsigned site, unsigned long long event, T& subject) {
  if constexpr (kSubject) {
    detail::Library& lib = detail::library();
    lib.destroy(lib.runtime(), site, event, detail::store<T>(), subject);
  }
}

}  // namespace oet
