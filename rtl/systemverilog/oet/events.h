// oet's events and calls: Event, whose emit checks and records one event, and Call, the DPI function whose handler
// emits it. Part of oet.h.
#pragma once

#include "objects.h"

namespace oet {

namespace detail {

// An event, without its types: what the manifest, the sites, and emit's checks need.
class EventBase {
 public:
  // Registers the event, named `name`, with the library.
  explicit EventBase(const char* name);
  // Neither copied nor assigned: the library and calls hold the event by address.
  EventBase(const EventBase&) = delete;
  EventBase& operator=(const EventBase&) = delete;

  std::string full_name() const;  // the manifest's name, qualified by the subject's type

  std::string name;
  const ObjectType& (*subject)() = nullptr;
  Lifecycle lifecycle = Lifecycle::None;
  const ObjectType& (*cause)() = nullptr;  // from oet::by<T>()
  // A subject field the event lists: its index among the subject's fields, and whether records may leave it out.
  struct Listed {
    int index;  // among the subject's fields
    bool optional;
  };
  std::vector<Listed> listed;
  std::vector<ValueDecl> values;
  bool has_values = false;

  // The manifest's fields, sorted by name, and where each record's value of each comes from.
  struct ManifestField {
    std::string name;
    Type type;
    bool optional;
    const char* role;  // or null
    enum class Source { Subject, Value, Cause } source;
    unsigned index;  // the subject field's or the value's
  };
  std::vector<ManifestField> fields;

 protected:
  // Checks and writes one record, then stages its effects; `destroy` stages the end of the subject.
  void emit_record(Object* subject, const void* values, const Mode& mode,
                   const std::function<void(unsigned site, unsigned long long event)>& destroy);
  // A new object of `type` for this create event, which `make` constructs in its store under the runtime's next ID
  // for the type. The run stops outside a handler or for an event not declared oet::create.
  Object& create_object(const ObjectType& type, Object& (*make)(unsigned long long id));
};

}  // namespace detail

// An event: its subject's type T (or oet::none), and the struct of the values it carries beyond T's fields (or
// oet::none). The declaration lists its lifecycle, the subject fields its records assign, and oet::by<C>().
template <class T = none, class Values = none>
class Event : public detail::EventBase {
  static constexpr bool kSubject = !std::is_same_v<T, none>;
  static constexpr bool kValues = !std::is_same_v<Values, none>;

 public:
  // Declares the event `name`, registered with the library. The options are oet::create, oet::complete, or
  // oet::abort; oet::by<C>(); and the subject fields its records assign, as member pointers or oet::optional(...).
  template <class... Options>
  explicit Event(const char* name, Options... options) : EventBase(name) {
    if constexpr (kSubject) subject = &detail::object_type<T>;
    if constexpr (kValues) {
      values = oet_fields_decl(static_cast<Values*>(nullptr));
      has_values = true;
    }
    (option(options), ...);
  }

  // Creates the subject of a create event, whose fields the handler then assigns before emitting the event on it.
  T& create()
    requires kSubject
  {
    return static_cast<T&>(create_object(detail::object_type<T>(), [](unsigned long long id) -> Object& {
      return detail::store<T>().create(id);
    }));
  }

  // Emits a record on `subject` with the fields the event lists, as the handler assigned them, and stages the
  // object's waiting writes and collection changes; a complete or abort event also ends the subject. `mode` makes
  // the record blocked or names what aborted the subject.
  void emit(T& subject, const detail::Mode& mode = {})
    requires kSubject
  {
    emit_on(subject, nullptr, mode);
  }
  // As emit(subject, mode), with the event's own values `v`.
  void emit(T& subject, const Values& v, const detail::Mode& mode = {})
    requires(kSubject && kValues)
  {
    emit_on(subject, &v, mode);
  }
  // Emits a record of an event without a subject, carrying `v`, or none of its values.
  void emit(const Values& v = kNoValues)
    requires(!kSubject)
  {
    emit_record(nullptr, kValues ? &v : nullptr, {}, nullptr);
  }

 private:
  // oet::create: the event creates its subject.
  void option(detail::CreateTag) { lifecycle = detail::Lifecycle::Create; }
  // oet::complete: the event completes its subject.
  void option(detail::CompleteTag) { lifecycle = detail::Lifecycle::Complete; }
  // oet::abort: the event aborts its subject.
  void option(detail::AbortTag) { lifecycle = detail::Lifecycle::Abort; }
  // oet::by<C>(): records may name an object of type C as their cause.
  template <class C>
  void option(detail::ByTag<C>) {
    cause = &detail::object_type<C>;
  }
  // A member pointer: a subject field that every record assigns.
  template <class M>
  void option(M T::*member)
    requires kSubject
  {
    listed.push_back({detail::field_index(member), false});
  }
  // oet::optional(member): a subject field that some records leave unassigned.
  template <class M>
  void option(detail::OptionalField<M T::*> f)
    requires kSubject
  {
    listed.push_back({detail::field_index(f.member), true});
  }

  // Emits on `subject` with values `v`, or with none set when the event has values and `v` is null.
  void emit_on(T& subject, const Values* v, const detail::Mode& mode) {
    const void* values_ptr = nullptr;
    if constexpr (kValues) values_ptr = v ? static_cast<const void*>(v) : static_cast<const void*>(&kNoValues);
    emit_record(&subject, values_ptr, mode, [&subject](unsigned site, unsigned long long event) {
      destroy_subject(site, event, subject);
    });
  }
  // Stages the end of `subject`, which leaves its store at the end of the cycle.
  static void destroy_subject(unsigned site, unsigned long long event, T& subject);

  static inline const Values kNoValues{};
};

class Call;

// A call and one of its indices: what oet::at queues a handler for.
struct CallSite {
  const Call* call;
  unsigned index;
  bool indexed;
};

// One DPI function's handler: a name for messages, how many indices it takes (a channel's slots, or a module's
// instances), and the events it emits. Each (call, index, event) has its own sites, numbered in declaration order.
class Call {
 public:
  using Events = std::initializer_list<std::reference_wrapper<detail::EventBase>>;
  // Declares the call `name`, with one index, which emits `events`, registered with the library.
  Call(const char* name, Events events);
  // Declares the call `name` with `count` indices, such as a channel's slots or a module's instances.
  Call(const char* name, unsigned count, Events events);
  // Neither copied nor assigned: the library and each CallSite hold the call by address.
  Call(const Call&) = delete;
  Call& operator=(const Call&) = delete;

  // The call at `index`, for oet::at.
  CallSite operator[](unsigned index) const { return {this, index, true}; }

  std::string name;
  unsigned count;
  std::vector<detail::EventBase*> events;

  // Set when the trace opens: the first handler order of its indices, and each index's sites per event.
  unsigned first_slot = 0;
  std::vector<std::vector<unsigned>> sites;  // [index][event]: the non-blocking site; the blocking one follows it
};

}  // namespace oet
