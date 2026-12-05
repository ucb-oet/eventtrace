// oet: EventTrace for designs that call into C++ at each traced point, such as a SystemVerilog design through DPI.
//
// The design's C++ declares object types, enums, collections, events, and calls, and each DPI function queues a
// handler with oet::at. The handler queries collections and emits events with Chisel's semantics: queries read the
// state from before the clock edge, and an event's effects hold from the next cycle. The library writes the trace
// through the shared runtime and builds the manifest from the declarations. See docs/rtl/systemverilog.md.
//
// This header defines the declaring macros, OET_DESIGN, OET_ENUM, OET_OBJECT, and OET_FIELDS. The rest is in oet/,
// where each part includes the one before: values.h, objects.h, events.h, collections.h, and library.h. src/ holds the
// implementation.
#pragma once

#if __cplusplus < 202002L
#error "oet.h needs C++20"
#endif

#include "oet/library.h"

// Names the design, once in its C++: OET_DESIGN("vroom"). The library writes the manifest as vroom.eventtrace.json in
// the trace's folder, so that the folder is the run's bundle. The run stops when the trace opens unless exactly one
// OET_DESIGN names the design.
#define OET_DESIGN(Name) [[maybe_unused]] static const ::oet::detail::DesignName oet_detail_design{Name}

// OET_DETAIL_FOR_EACH(m, d, a, b, ...) expands to m(d, a), m(d, b), ...: for up to 256 arguments, more than the 64
// fields an object type or event may have. OET_DETAIL_EXPAND rescans its argument 256 times, and each rescan applies m
// to one more argument, as OET_DETAIL_FE_AGAIN names OET_DETAIL_FE only once the next rescan reaches it.
#define OET_DETAIL_EXPAND(...) OET_DETAIL_EXPAND4(OET_DETAIL_EXPAND4(OET_DETAIL_EXPAND4(OET_DETAIL_EXPAND4(__VA_ARGS__))))
#define OET_DETAIL_EXPAND4(...) OET_DETAIL_EXPAND3(OET_DETAIL_EXPAND3(OET_DETAIL_EXPAND3(OET_DETAIL_EXPAND3(__VA_ARGS__))))
#define OET_DETAIL_EXPAND3(...) OET_DETAIL_EXPAND2(OET_DETAIL_EXPAND2(OET_DETAIL_EXPAND2(OET_DETAIL_EXPAND2(__VA_ARGS__))))
#define OET_DETAIL_EXPAND2(...) OET_DETAIL_EXPAND1(OET_DETAIL_EXPAND1(OET_DETAIL_EXPAND1(OET_DETAIL_EXPAND1(__VA_ARGS__))))
#define OET_DETAIL_EXPAND1(...) __VA_ARGS__
#define OET_DETAIL_FOR_EACH(m, d, ...) __VA_OPT__(OET_DETAIL_EXPAND(OET_DETAIL_FE(m, d, __VA_ARGS__)))
#define OET_DETAIL_FE(m, d, x, ...) m(d, x) __VA_OPT__(, OET_DETAIL_FE_AGAIN OET_DETAIL_PARENS(m, d, __VA_ARGS__))
#define OET_DETAIL_FE_AGAIN() OET_DETAIL_FE
#define OET_DETAIL_PARENS ()

// Declares an enum whose values are variants, as a ChiselEnum: OET_ENUM(Stage, Decode, Execute = 4, Writeback). A
// value converts from an integer explicitly, as Stage(raw). As in Chisel, a value from hardware that is no variant is
// recorded as it is, and emit checks only that it fits the enum's width.
// OET_DETAIL_ENUM_VALUE(Name, x) is variant x's value, read through IgnoreAssign, which drops an `= value` in x.
#define OET_DETAIL_ENUM_VALUE(Name, x) static_cast<uint64_t>(((::oet::detail::IgnoreAssign<Variant>)Variant::x).value)
// OET_ENUM defines Name as a value type, as UInt is, whose width is that of its largest variant.
#define OET_ENUM(Name, ...)                                                                                      \
  struct Name : ::oet::detail::ValueBase<Name, uint64_t> {                                                      \
    enum Variant : uint64_t { __VA_ARGS__ };                                                                     \
    constexpr Name() = default;                                                                                  \
    constexpr Name(Variant v) : ValueBase(v) {}                                                                  \
    template <std::integral I>                                                                                   \
    explicit constexpr Name(I raw) : ValueBase(static_cast<uint64_t>(raw)) {}                                    \
    static const ::oet::detail::EnumDecl* decl() {                                                               \
      static const ::oet::detail::EnumDecl d = ::oet::detail::make_enum(                                         \
          #Name, #__VA_ARGS__, {OET_DETAIL_FOR_EACH(OET_DETAIL_ENUM_VALUE, Name, __VA_ARGS__)});                 \
      return &d;                                                                                                 \
    }                                                                                                            \
    static ::oet::detail::Type type() { return {::oet::detail::Kind::Enum, decl()->width, &decl, nullptr}; }    \
    ::oet::detail::Encoded encoded() const {                                                                     \
      return {is_set(), value(), decl()->width == 64 || value() >> decl()->width == 0};                         \
    }                                                                                                            \
  }

namespace oet::detail {
// Reads an enumerator out of `Name = value` in OET_ENUM's list, ignoring the assignment.
template <class E>
struct IgnoreAssign {
  E value;
  // Wraps the enumerator `v`.
  constexpr IgnoreAssign(E v) : value(v) {}
  // Ignores the assigned value, so that `Variant::x = 4` reads as Variant::x.
  template <class A>
  constexpr const IgnoreAssign& operator=(const A&) const {
    return *this;
  }
};
}  // namespace oet::detail

// Registers an object type: its name in the trace, and its fields in declaration order, which must be oet::Const,
// oet::SetOnce, oet::Mutable, or oet::Parent members. OET_OBJECT(Instruction, "instruction", pc, bits, stage)
// goes in the namespace of the type, after it.
// OET_DETAIL_MEMBER(Type, f) is a pointer to member f, as OET_OBJECT and OET_FIELDS give each name.
#define OET_DETAIL_MEMBER(Type, f) &Type::f
// OET_OBJECT defines oet_object_decl(Type*), which object_type<Type>() finds by argument-dependent lookup.
#define OET_OBJECT(Type, Name, ...)                                                                          \
  [[maybe_unused]] inline auto oet_object_decl(Type*) {                                                      \
    return ::oet::detail::object_decl(Name, #__VA_ARGS__, OET_DETAIL_FOR_EACH(OET_DETAIL_MEMBER, Type, __VA_ARGS__)); \
  }

// Registers the struct of an event's values beyond its subject's fields: every member, each a value type or a
// std::optional of one, which a record may leave out. OET_FIELDS(DecodeValues, stall) goes after the struct.
#define OET_FIELDS(Struct, ...)                                                                                  \
  [[maybe_unused]] inline std::vector<::oet::detail::ValueDecl> oet_fields_decl(Struct*) {                       \
    return ::oet::detail::fields_decl<Struct>(#__VA_ARGS__, OET_DETAIL_FOR_EACH(OET_DETAIL_MEMBER, Struct, __VA_ARGS__)); \
  }
