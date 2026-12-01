// oet's object types and events' parts: what OET_OBJECT and OET_FIELDS declare, Object, and the modes an emit takes,
// such as oet::create and oet::by. Part of oet.h.
#pragma once

#include "values.h"

namespace oet {

namespace detail {

class Library;
class EventBase;

// A field's declaration in an object type.
struct FieldDecl {
  std::string name;
  Property property;
  bool parent;
  Type type;
};

// An object type as OET_OBJECT declares it: its name in the trace, and its fields in declaration order.
struct ObjectType {
  std::string name;
  unsigned index = 0;  // for the runtime's per-type ID counters
  std::vector<FieldDecl> fields;
  void (*bind)(Object&) = nullptr;  // tells each field of a new object its owner and index
};

// Gives `type` the next index and keeps it in the library, returning the kept copy, which lives for the run.
const ObjectType& register_object(ObjectType type);

// The library's access to a Field's private members.
struct FieldAccess {
  // Tells `f` the object it belongs to and its index among the object's fields.
  template <class F>
  static void bind(F& f, Object& owner, unsigned index) {
    f.owner_ = &owner;
    f.index_ = index;
  }
  // The value `f` held before the clock edge.
  template <class F>
  static const auto& value(const F& f) {
    return f.value_;
  }
};

// The names in a macro's stringified argument list, such as "a, b = 4, c", without spaces or "= value" parts.
std::vector<std::string> split_names(const char* names);

// What OET_OBJECT gives for a type: its name in the trace, its field names as written, and its field members.
template <class... Ms>
struct ObjectDecl {
  const char* name;
  const char* names;
  std::tuple<Ms...> members;
};
// An ObjectDecl, with the members' types deduced.
template <class... Ms>
ObjectDecl<Ms...> object_decl(const char* name, const char* names, Ms... members) {
  return {name, names, std::tuple<Ms...>(members...)};
}

// The value type, property, and parent flag of M, a field member pointer. It is defined only for oet::Field
// members, so OET_OBJECT rejects any other member.
template <class M>
struct MemberField;
// A pointer to an oet::Field member of C.
template <class C, class V, Property P, bool IsParent>
struct MemberField<Field<V, P, IsParent> C::*> {
  using value_type = V;
  static constexpr Property property = P;
  static constexpr bool is_parent = IsParent;
};

// T's object type, registered with the library on first use from T's OET_OBJECT, with a bind that tells a new
// object's fields their owner and index.
template <class T>
const ObjectType& object_type() {
  static const ObjectType* const type = []() -> const ObjectType* {
    const auto decl = oet_object_decl(static_cast<T*>(nullptr));
    const std::vector<std::string> names = split_names(decl.names);
    ObjectType t;
    t.name = decl.name;
    std::apply(
        [&](auto... members) {
          unsigned i = 0;
          ((t.fields.push_back({names.at(i++), MemberField<decltype(members)>::property,
                                MemberField<decltype(members)>::is_parent,
                                MemberField<decltype(members)>::value_type::type()})),
           ...);
        },
        decl.members);
    t.bind = [](Object& o) {
      T& self = static_cast<T&>(o);
      std::apply(
          [&](auto... members) {
            unsigned i = 0;
            (FieldAccess::bind(self.*members, o, i++), ...);
          },
          oet_object_decl(static_cast<T*>(nullptr)).members);
    };
    return &register_object(std::move(t));
  }();
  return *type;
}

// The index of `member` among T's fields as OET_OBJECT lists them, or -1.
template <class T, class M>
int field_index(M T::*member) {
  int found = -1, i = 0;
  std::apply(
      [&](auto... members) {
        (
            [&](auto m) {
              if constexpr (std::is_same_v<decltype(m), M T::*>)
                if (m == member && found < 0) found = i;
              ++i;
            }(members),
            ...);
      },
      oet_object_decl(static_cast<T*>(nullptr)).members);
  return found;
}

// The number of members of an aggregate, by the largest number of initializers it takes.
// AnyMember converts to any member's type, so it stands for any initializer.
struct AnyMember {
  // Converts to a reference to any type; declared only, for the requires expression below, which never calls it.
  template <class U>
  constexpr operator U&() const noexcept;
};
// Whether S can be brace-initialized from as many initializers as I has indices.
template <class S, std::size_t... I>
constexpr bool takes_initializers(std::index_sequence<I...>) {
  return requires { S{(void(I), AnyMember{})...}; };
}
// S's member count: counting up from N, the largest number of initializers S takes.
template <class S, std::size_t N = 0>
constexpr std::size_t member_count() {
  if constexpr (takes_initializers<S>(std::make_index_sequence<N + 1>{})) return member_count<S, N + 1>();
  else return N;
}

// How fields_decl reads a member of an event's value struct: a value type, which every record must set.
template <class M>
struct ValueMember {
  using value_type = M;
  static constexpr bool optional = false;
  // The member as a record holds it.
  static Encoded read(const M& v) { return v.encoded(); }
};
// A std::optional member: a value that a record may leave out.
template <class V>
struct ValueMember<std::optional<V>> {
  using value_type = V;
  static constexpr bool optional = true;
  // The member as a record holds it; unset when empty.
  static Encoded read(const std::optional<V>& v) { return v ? v->encoded() : Encoded{}; }
};

// One value of an event beyond its subject's fields: a member of the struct OET_FIELDS registers.
struct ValueDecl {
  std::string name;
  Type type;
  bool optional;
  std::function<Encoded(const void*)> read;
};

// The values of struct S, from OET_FIELDS's names and member pointers, which must list every member of S.
template <class S, class... Ms>
std::vector<ValueDecl> fields_decl(const char* names, Ms... members) {
  static_assert(sizeof...(Ms) == member_count<S>(), "OET_FIELDS must list every member of the struct");
  const std::vector<std::string> split = split_names(names);
  std::vector<ValueDecl> out;
  unsigned i = 0;
  (
      [&](auto m) {
        using Member = std::remove_cvref_t<decltype(static_cast<const S*>(nullptr)->*m)>;
        out.push_back({split.at(i++), ValueMember<Member>::value_type::type(), ValueMember<Member>::optional,
                       [m](const void* s) { return ValueMember<Member>::read(static_cast<const S*>(s)->*m); }});
      }(members),
      ...);
  return out;
}

// Stores and fetches an object type's live objects.
template <class T>
eventtrace::Store<T>& store() {
  static eventtrace::Store<T> s;
  return s;
}

// The type of oet::create: the event creates its subject.
struct CreateTag {};
// The type of oet::complete: the event completes its subject, which then leaves its store.
struct CompleteTag {};
// The type of oet::abort: the event aborts its subject, which then leaves its store.
struct AbortTag {};
// The type of oet::by<T>(): records may name an object of type T as what blocks or aborted the subject.
template <class T>
struct ByTag {};
// The type of oet::optional(member): a listed subject field that some records leave unassigned.
template <class F>
struct OptionalField {
  F member;
};

// How a record is emitted: plain, blocked (naming its cause or not), or naming the object that aborted its subject.
struct Mode {
  enum class Kind { Plain, Blocked, AbortedBy } kind = Kind::Plain;
  std::optional<unsigned long long> cause;
  const ObjectType& (*cause_type)() = nullptr;
};

// What a pending membership change does once its event is emitted.
using Move = std::function<void(unsigned site, unsigned long long event)>;

}  // namespace detail

// The base of every object type. Its members besides the eventtrace::Object ones are the library's bookkeeping.
struct Object : eventtrace::Object {
  // A field write staged by Field's operator=, which the next event emitted on the object carries: the field's index,
  // the value it records, whether a setOnce field already held one, and the write applied at the end of the cycle.
  struct PendingAssign {
    unsigned index;
    detail::Encoded value;
    bool set_once_taken;
    std::function<void()> write;
  };
  const detail::ObjectType* oet_type = nullptr;
  std::vector<PendingAssign> oet_assigns;  // field writes waiting for an event on the object
  std::vector<detail::Move> oet_moves;     // collection changes waiting likewise
  long long oet_created = -1;              // the cycle a create event made the object in
  const detail::EventBase* oet_created_by = nullptr;
  bool oet_create_emitted = false;
};

// The type name in the shared tracker's messages.
inline const char* type_name(const Object& o) { return o.oet_type ? o.oet_type->name.c_str() : "object"; }

// An event's lifecycle options: it creates, completes, or aborts its subject.
inline constexpr detail::CreateTag create;
inline constexpr detail::CompleteTag complete;
inline constexpr detail::AbortTag abort;

// Declares the type of the object a record may name as what blocks or aborted its subject: oet::by<T>().
template <class T>
constexpr detail::ByTag<T> by() {
  return {};
}
// Names the object that aborted the subject, at emit.
template <class T>
  requires std::derived_from<T, Object>
detail::Mode by(const T& cause) {
  return {detail::Mode::Kind::AbortedBy, cause.id, &detail::object_type<T>};
}
// As by(cause), with the cause given by its ID.
template <class T>
detail::Mode by(const Id<T>& cause) {
  return {detail::Mode::Kind::AbortedBy, cause.value(), &detail::object_type<T>};
}

// The record finds its subject blocked, by an unknown cause or by `cause`.
inline detail::Mode blocked() { return {detail::Mode::Kind::Blocked, std::nullopt, nullptr}; }
// The record finds its subject blocked by `cause`, of the type the event's oet::by<T>() declares.
template <class T>
  requires std::derived_from<T, Object>
detail::Mode blocked(const T& cause) {
  return {detail::Mode::Kind::Blocked, cause.id, &detail::object_type<T>};
}
// As blocked(cause), with the cause given by its ID.
template <class T>
detail::Mode blocked(const Id<T>& cause) {
  return {detail::Mode::Kind::Blocked, cause.value(), &detail::object_type<T>};
}

// Lists a subject field that some records of an event leave unassigned.
template <class M, class T>
detail::OptionalField<M T::*> optional(M T::*member) {
  return {member};
}

}  // namespace oet
