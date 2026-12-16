// oet's events: creating an event's subject, and emit's checks of a record before it goes to the runtime.
#include "support.h"

namespace oet {
namespace detail {

EventBase::EventBase(const char* n) : name(n) { library().events.push_back(this); }

std::string EventBase::full_name() const { return subject ? subject().name + "." + name : name; }

Object& EventBase::create_object(const ObjectType& type, Object& (*make)(unsigned long long id)) {
  Library& lib = library();
  if (!lib.running) fail(full_name() + ".create() is called outside a handler");
  if (lifecycle != Lifecycle::Create) fail(full_name() + ".create() is called, but the event is not declared oet::create");
  Object& o = make(lib.runtime().create(type.index));
  o.oet_type = &type;
  type.bind(o);
  o.oet_created = lib.runtime().cycle();
  o.oet_created_by = this;
  touch(o);
  return o;
}

void EventBase::emit_record(Object* subject_object, const void* value_struct, const Mode& mode,
                            const std::function<void(unsigned, unsigned long long)>& destroy) {
  Library& lib = library();
  if (!lib.running) fail(full_name() + " is emitted outside a handler");
  const uint64_t cycle = lib.runtime().cycle();
  const std::string what = subject_object ? describe(*subject_object) : full_name();

  if (subject_object) {
    if (!subject_object->oet_type) fail(full_name() + " is emitted on an object the library did not create");
    if (lifecycle == Lifecycle::Create) {
      if (subject_object->oet_created_by != this || subject_object->oet_created != cycle ||
          subject_object->oet_create_emitted)
        fail(full_name() + " is emitted on " + what + ", which its create() did not make in this handler");
    } else if (subject_object->oet_created == cycle) {
      fail(full_name() + " is emitted on " + what + ", which was created in this cycle and exists from the next");
    }
  }

  const bool blocked = mode.kind == Mode::Kind::Blocked;
  if (blocked && lifecycle == Lifecycle::Abort)
    fail(full_name() + " aborts its subject, so a record of it is not blocked; name the cause with oet::by");
  if (mode.kind == Mode::Kind::AbortedBy && lifecycle != Lifecycle::Abort)
    fail(full_name() + " is emitted with oet::by, which names what aborted the subject of an abort event; use "
                       "oet::blocked to name what blocks it");
  if (mode.cause) {
    if (!cause) fail(full_name() + " names a cause, but declares no oet::by<T>()");
    if (mode.cause_type != cause)
      fail(full_name() + " names a " + mode.cause_type().name + " as the cause, but declares oet::by<" + cause().name +
           ">()");
  }
  const unsigned site = lib.site_of(*this, blocked);

  Library::Record record{site, subject_object ? subject_object->id : 0, {}, {}, 0};
  std::vector<bool> used(subject_object ? subject_object->oet_assigns.size() : 0, false);
  for (std::size_t f = 0; f < fields.size(); ++f) {
    const ManifestField& m = fields[f];
    Encoded e;
    switch (m.source) {
      case ManifestField::Source::Subject:
        for (std::size_t a = 0; a < subject_object->oet_assigns.size(); ++a)
          if (subject_object->oet_assigns[a].index == m.index) {
            e = subject_object->oet_assigns[a].value;
            used[a] = true;
          }
        break;
      case ManifestField::Source::Value: e = values[m.index].read(value_struct); break;
      case ManifestField::Source::Cause:
        if (mode.cause) e = {true, *mode.cause, true};
        break;
    }
    // The checks of each value against the manifest, which a build defining EVENTTRACE_UNCHECKED skips.
    if (!e.set) {
#ifndef EVENTTRACE_UNCHECKED
      if (!m.optional)
        fail(what + ": " + full_name() + (m.source == ManifestField::Source::Subject ? " lists the field " : " has the value ") +
             m.name + ", which this record does not set");
#endif
      record.absent |= uint64_t{1} << f;
      continue;
    }
#ifndef EVENTTRACE_UNCHECKED
    if (!e.fits) fail(what + ": " + m.name + " = " + value_text(e, m.type) + " does not fit " + type_text(m.type));
#endif
    record.values.push_back(e.bits);
    record.is_signed.push_back(m.type.kind == Kind::SInt);
  }
  for (std::size_t a = 0; a < used.size(); ++a)
    if (!used[a])
      fail(what + "." + subject_object->oet_type->fields[subject_object->oet_assigns[a].index].name +
           " is assigned, but " + full_name() + " does not list it");

  const unsigned long long event = lib.runtime().next_event_id();
  if (subject_object) {
    for (const Object::PendingAssign& a : subject_object->oet_assigns) lib.stage_assign(site, event, *subject_object, a);
    for (const Move& move : subject_object->oet_moves) move(site, event);
    subject_object->oet_assigns.clear();
    subject_object->oet_moves.clear();
    if (lifecycle == Lifecycle::Complete || lifecycle == Lifecycle::Abort) destroy(site, event);
    if (lifecycle == Lifecycle::Create) subject_object->oet_create_emitted = true;
  }
  lib.records.push_back(std::move(record));
}

}  // namespace detail

}  // namespace oet
