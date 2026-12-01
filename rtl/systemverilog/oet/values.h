// oet's value types, Bool, UInt, SInt, and Id, and the fields an object type declares with them: Const, SetOnce,
// Mutable, and Parent. Part of oet.h, which a design's C++ includes.
#pragma once

#include <algorithm>
#include <compare>
#include <concepts>
#include <cstddef>
#include <cstdint>
#include <functional>
#include <initializer_list>
#include <memory>
#include <optional>
#include <string>
#include <tuple>
#include <type_traits>
#include <utility>
#include <vector>

#include "eventtrace_runtime.h"
#include "eventtrace_tracker.h"

// An event's values are given with designated initializers that leave out the ones a record does not carry, which is
// the intended use; GCC's -Wextra warns about each, so the warning is off in the file that includes this header.
#if defined(__GNUC__) && !defined(__clang__)
#pragma GCC diagnostic ignored "-Wmissing-field-initializers"
#endif

namespace oet {

struct Object;
struct none {};  // the subject of an event without one, or the values of an event with none of its own
template <class T>
class Id;

namespace detail {

// A value's kind, as the manifest's "type" names it.
enum class Kind { Bool, UInt, SInt, Enum, Id };
// A field's property, as the manifest's "property" names it: const, setOnce, or mutable.
enum class Property { Const, SetOnce, Mutable };
// What an event does to its subject's life: nothing, or create, complete, or abort it.
enum class Lifecycle { None, Create, Complete, Abort };

// An enum's name and its variants' names and values, in declaration order.
struct EnumDecl {
  std::string name;
  std::vector<std::pair<std::string, uint64_t>> variants;
  unsigned width = 1;  // enough for the largest value, as a ChiselEnum's
};
// OET_ENUM's declaration, from its name, its variant list as written, such as "A, B = 4", and the variants' values
// in order. Its width fits the largest value.
EnumDecl make_enum(const char* name, const char* names, std::initializer_list<uint64_t> values);

struct ObjectType;

// A value's type as the manifest gives it.
struct Type {
  Kind kind;
  unsigned width;                    // 0 for an Id
  const EnumDecl* (*enum_decl)();    // an Enum's
  const ObjectType& (*object)();     // an Id's object type
};

// One value as a record holds it: whether it was set, its bits (two's complement for an SInt), and whether they fit
// its type.
struct Encoded {
  bool set = false;
  uint64_t bits = 0;
  bool fits = true;
};

// Whether `v` is below zero, without comparing an unsigned type with 0, which -Wextra warns about.
template <class I>
constexpr bool negative(I v) {
  if constexpr (std::is_signed_v<I>) return v < 0;
  else return false;
}

// Stops the run, naming the running handler's call and cycle, if any.
[[noreturn]] void fail(const std::string& message);

template <class T>
const ObjectType& object_type();

struct FieldAccess;

}  // namespace detail

// Values. Each knows whether it was set. One that was not compares false with everything, as an unset field does in
// Chisel's queries, and != is true.

namespace detail {

// What every value type shares: whether it was set, its value (Rep{} when unset), and comparisons that hold only
// when both sides are set, so that == is false, != true, and <, <=, >, and >= are unordered when either is unset.
template <class Self, class Rep>
class ValueBase {
 public:
  constexpr bool is_set() const { return set_; }
  constexpr Rep value() const { return v_; }
  friend constexpr bool operator==(const Self& a, const Self& b) {
    return a.is_set() && b.is_set() && a.value() == b.value();
  }
  friend constexpr std::partial_ordering operator<=>(const Self& a, const Self& b) {
    if (!a.is_set() || !b.is_set()) return std::partial_ordering::unordered;
    return a.value() <=> b.value();
  }

 protected:
  constexpr ValueBase() = default;
  constexpr ValueBase(Rep v) : v_(v), set_(true) {}

 private:
  Rep v_{};
  bool set_ = false;
};

}  // namespace detail

// A 1-bit value, as Chisel's Bool. A field declared as Const<bool>, SetOnce<bool>, or Mutable<bool> holds one.
class Bool : public detail::ValueBase<Bool, bool> {
 public:
  constexpr Bool() = default;
  constexpr Bool(bool v) : ValueBase(v) {}
  static detail::Type type() { return {detail::Kind::Bool, 1, nullptr, nullptr}; }
  detail::Encoded encoded() const { return {is_set(), value(), true}; }
};

// An N-bit unsigned value, 1 to 64 bits wide, as Chisel's UInt. It is set from any integer type, and a record
// carrying it checks that it fits: neither negative nor wider than N bits.
template <unsigned N>
class UInt : public detail::ValueBase<UInt<N>, uint64_t> {
  static_assert(N >= 1 && N <= 64, "a value is 1 to 64 bits wide");

 public:
  constexpr UInt() = default;
  template <std::integral I>
  constexpr UInt(I v) : detail::ValueBase<UInt, uint64_t>(static_cast<uint64_t>(v)), negative_(detail::negative(v)) {}
  static detail::Type type() { return {detail::Kind::UInt, N, nullptr, nullptr}; }
  detail::Encoded encoded() const {
    bool fits = !negative_;
    if constexpr (N < 64) fits = fits && this->value() >> N == 0;  // shifting by 64 is undefined
    return {this->is_set(), this->value(), fits};
  }

 private:
  bool negative_ = false;
};

// An N-bit signed value, 1 to 64 bits wide, as Chisel's SInt. It is set from any integer type, and a record carrying
// it checks that it fits N signed bits, which an unsigned value above INT64_MAX never does.
template <unsigned N>
class SInt : public detail::ValueBase<SInt<N>, int64_t> {
  static_assert(N >= 1 && N <= 64, "a value is 1 to 64 bits wide");

 public:
  constexpr SInt() = default;
  template <std::integral I>
  constexpr SInt(I v)
      : detail::ValueBase<SInt, int64_t>(static_cast<int64_t>(v)),
        huge_(!std::is_signed_v<I> && static_cast<uint64_t>(v) > static_cast<uint64_t>(INT64_MAX)) {}
  static detail::Type type() { return {detail::Kind::SInt, N, nullptr, nullptr}; }
  // In two's complement.
  detail::Encoded encoded() const {
    const int64_t v = this->value();
    const bool fits = !huge_ && (N == 64 || (v >= -(int64_t{1} << (N - 1)) && v < (int64_t{1} << (N - 1))));
    return {this->is_set(), static_cast<uint64_t>(v), fits};
  }

 private:
  bool huge_ = false;
};

// The ID of an object of type T: a field or value naming another object, set from the object or from an ID the
// hardware holds.
template <class T>
class Id : public detail::ValueBase<Id<T>, unsigned long long> {
 public:
  constexpr Id() = default;
  Id(const T& o) : detail::ValueBase<Id, unsigned long long>(o.id) {}
  constexpr Id(unsigned long long id) : detail::ValueBase<Id, unsigned long long>(id) {}
  static detail::Type type() { return {detail::Kind::Id, 0, nullptr, &detail::object_type<T>}; }
  detail::Encoded encoded() const { return {this->is_set(), this->value(), true}; }
};

namespace detail {

// The value type that a field declared with V holds: V itself, or Bool for bool.
template <class V>
struct ValueOf {
  using type = V;
};
// A field declared with bool holds a Bool.
template <>
struct ValueOf<bool> {
  using type = Bool;
};

// A value type that <=> orders, which a field's ordering comparisons need.
template <class V>
concept Ordered = requires(const V& a) { a <=> a; };

// Whether `v`, a value or a field, holds a value; order_by checks each member's key with it.
template <class T>
bool is_set(const T& v) {
  return v.is_set();
}

}  // namespace detail

// An object type's field, which reads as its value from before the clock edge. Assigning it inside a handler stages
// the write for the next event emitted on the object, which carries the value and applies it from the next cycle.
template <class V, detail::Property P, bool IsParent = false>
class Field {
 public:
  using value_type = V;
  static constexpr detail::Property property = P;
  static constexpr bool is_parent = IsParent;

  // Unset; the library binds it to its object when it creates the object.
  Field() = default;
  // Not copied: a field belongs to the object the library created it in.
  Field(const Field&) = delete;
  // Stages `v` as the field's write, carried by the next event emitted on the object. The run stops outside a
  // handler, for an unset `v`, for a const field of an object created in an earlier cycle, or for a second write
  // before an event is emitted on the object.
  Field& operator=(const V& v);
  // Stages the other field's value from before the clock edge, as operator=(const V&) does.
  Field& operator=(const Field& other) { return *this = other.value_; }

  // The value from before the clock edge.
  const V& get() const { return value_; }
  // Reads as get(), so that a field converts to its value and compares as it does.
  operator const V&() const { return value_; }
  // Whether the field held a value before the clock edge.
  bool is_set() const { return value_.is_set(); }

  // Compares the value from before the clock edge with `b`, as the value type does.
  friend bool operator==(const Field& a, const V& b) { return a.value_ == b; }
  // Orders the value from before the clock edge against `b`, as the value type does.
  friend std::partial_ordering operator<=>(const Field& a, const V& b)
    requires detail::Ordered<V>
  {
    return a.value_ <=> b;
  }

 private:
  friend struct detail::FieldAccess;
  V value_{};
  Object* owner_ = nullptr;  // set when the library creates the object
  unsigned index_ = 0;
};

// A field that only the object's create event assigns, and which every create event lists.
template <class V>
using Const = Field<typename detail::ValueOf<V>::type, detail::Property::Const>;
// A field that keeps its first value: assigning it once it holds one is a violation.
template <class V>
using SetOnce = Field<typename detail::ValueOf<V>::type, detail::Property::SetOnce>;
// A field that any event on the object may assign, once per cycle.
template <class V>
using Mutable = Field<typename detail::ValueOf<V>::type, detail::Property::Mutable>;
// The const field naming the object one came from; a type has at most one.
template <class T>
using Parent = Field<Id<T>, detail::Property::Const, true>;

}  // namespace oet
