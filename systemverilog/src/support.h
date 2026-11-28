// The helpers that oet's implementation files share: names as macros write them, identifiers, the texts of types and
// values that messages and the manifest use, and SHA-256. Not part of oet.h.
#pragma once

#include <set>
#include <string>

#include "../oet.h"

namespace oet::detail {

// `s` without leading or trailing whitespace.
std::string trim(const std::string& s);
// Whether `s` is an identifier: a letter or underscore, then letters, digits, and underscores.
bool is_identifier(const std::string& s);
// Every record already has these, so no field may take their names.
extern const std::set<std::string> kReservedFieldNames;
// A kind as the manifest's "type" names it.
const char* kind_name(Kind k);
// A type as messages write it, such as Bool, UInt<8>, Id<instruction>, or an enum's name.
std::string type_text(const Type& t);
// A value's bits in decimal, signed for an SInt, for messages.
std::string value_text(const Encoded& e, const Type& t);
// As ManifestGen quotes strings.
std::string quote(const std::string& s);
// SHA-256 of `data`, in hex, which the trace's header carries.
std::string sha256(const std::string& data);

}  // namespace oet::detail
