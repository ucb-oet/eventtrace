// oet's declarations when the trace opens: the checks they must pass, and the manifest built from them.
#include "support.h"

#include <map>

namespace oet {
namespace detail {

void Library::check_declarations() const {
  // Stops the run unless `name`, which `what` describes, is an identifier and not a reserved name.
  const auto field_name = [&](const std::string& what, const std::string& name) {
    if (!is_identifier(name)) fail(what + ": " + quote(name) + " is not an identifier");
    if (kReservedFieldNames.count(name))
      fail(what + " uses a reserved name; every record already has cycle, event_id, site_id, subject");
  };
  std::map<std::string, const EnumDecl*> enums;
  // Checks the enum that `t` names, if any: its name is an identifier, and no other enum has it.
  const auto enum_of = [&](const Type& t) {
    if (t.kind != Kind::Enum) return;
    const EnumDecl* d = t.enum_decl();
    if (!is_identifier(d->name)) fail("enum " + quote(d->name) + ": the name is not an identifier");
    const auto [it, inserted] = enums.insert({d->name, d});
    if (!inserted && it->second != d) fail("two enums are named " + d->name + "; enum names are unique");
  };
  for (const auto& t : types) {
    if (!is_identifier(t->name)) fail("object type " + quote(t->name) + ": the name is not an identifier");
    if (t->fields.size() > 64)
      fail("object type " + t->name + " declares " + std::to_string(t->fields.size()) +
           " fields; an object type has at most 64");
    unsigned parents = 0;
    for (const FieldDecl& f : t->fields) {
      field_name("field " + t->name + "." + f.name, f.name);
      parents += f.parent;
      enum_of(f.type);
    }
    if (parents > 1) fail("object type " + t->name + " declares " + std::to_string(parents) + " parents; a type has at most one");
  }
  for (const EventBase* e : manifest_events_) {
    const std::string what = "event " + e->full_name();
    if (!is_identifier(e->name)) fail(what + ": the name is not an identifier");
    if (e->lifecycle != Lifecycle::None && !e->subject) fail(what + " has a lifecycle but no subject");
    if (e->cause && !e->subject) fail(what + " declares oet::by<T>() but has no subject to block or abort");
    if (e->fields.size() > 64)
      fail(what + " has " + std::to_string(e->fields.size()) + " fields; an event has at most 64");
    for (std::size_t i = 0; i < e->fields.size(); ++i) {
      if (e->fields[i].source != EventBase::ManifestField::Source::Cause) field_name(what + "'s field " + e->fields[i].name, e->fields[i].name);
      if (i > 0 && e->fields[i].name == e->fields[i - 1].name) fail(what + " has two fields named " + e->fields[i].name);
      enum_of(e->fields[i].type);
    }
    if (e->subject) {
      const ObjectType& s = e->subject();
      for (std::size_t f = 0; f < s.fields.size(); ++f) {
        const auto listed = std::find_if(e->listed.begin(), e->listed.end(),
                                         [&](const EventBase::Listed& l) { return l.index == static_cast<int>(f); });
        const bool is_const = s.fields[f].property == Property::Const;
        if (e->lifecycle == Lifecycle::Create && is_const && (listed == e->listed.end() || listed->optional))
          fail(what + " creates its subject, so it lists the const field " + s.fields[f].name + ", and not as optional");
        if (e->lifecycle != Lifecycle::Create && is_const && listed != e->listed.end())
          fail(what + " lists the const field " + s.fields[f].name + ", which only a create event assigns");
      }
    }
  }
  for (const Call* call : calls) {
    if (!is_identifier(call->name)) fail("call " + quote(call->name) + ": the name is not an identifier");
    if (call->count == 0) fail("call " + call->name + " has no indices");
  }
  for (const CollectionDecl& c : collections) {
    const std::string entries = std::to_string(c.entries.value_or(0));
    switch (c.kind) {
      case CollectionDecl::Kind::Set: break;
      case CollectionDecl::Kind::Queue:
        if (c.entries && *c.entries == 0) fail("queue " + c.name + " has 0 entries; a queue has at least 1");
        break;
      case CollectionDecl::Kind::Rob:
        if (*c.entries == 0) fail("ROB " + c.name + " has 0 entries; a ROB has at least 1");
        if (c.keys < *c.entries)
          fail("ROB " + c.name + " has " + std::to_string(c.keys) + " keys for " + entries +
               " entries; it needs a key for each entry");
        break;
      case CollectionDecl::Kind::Map:
        if (*c.entries == 0) fail("map " + c.name + " has 0 entries; a map has at least 1");
        break;
    }
  }
}

std::string Library::build_manifest() const {
  // As ManifestGen writes it: the same layout, so that the two flows' manifests compare line by line.
  // One field's entry: its name, its type, the type's object or its enum and width, and then `more`.
  const auto field = [](const std::string& name, const Type& t, const std::string& more) {
    std::string detail;
    if (t.kind == Kind::Id) detail = ", \"object\": " + quote(t.object().name);
    else {
      if (t.kind == Kind::Enum) detail = ", \"enum\": " + quote(t.enum_decl()->name);
      detail += ", \"width\": " + std::to_string(t.width);
    }
    return "        {\"name\": " + quote(name) + ", \"type\": \"" + kind_name(t.kind) + "\"" + detail + more + "}";
  };
  // `items` as a JSON list, one per line, indented as ManifestGen's are.
  const auto list = [](const std::vector<std::string>& items) {
    if (items.empty()) return std::string("[]");
    std::string s = "[\n";
    for (std::size_t i = 0; i < items.size(); ++i) s += items[i] + (i + 1 < items.size() ? ",\n" : "\n");
    return s + "      ]";
  };
  // `items`, one per line, separated by commas.
  const auto join = [](const std::vector<std::string>& items) {
    std::string s;
    for (std::size_t i = 0; i < items.size(); ++i) s += items[i] + (i + 1 < items.size() ? ",\n" : "");
    return s;
  };
  std::vector<std::string> entries;
  std::map<std::string, const EnumDecl*> enums;
  for (const EventBase* e : manifest_events_) {
    std::vector<std::string> fields;
    for (const auto& f : e->fields) {
      std::string more = f.optional ? ", \"optional\": true" : "";
      // A field listed from the subject assigns its field of the same name.
      if (f.source == EventBase::ManifestField::Source::Subject) more += ", \"assigns\": true";
      if (f.role) more += std::string(", \"role\": \"") + f.role + "\"";
      fields.push_back(field(f.name, f.type, more));
      if (f.type.kind == Kind::Enum) enums[f.type.enum_decl()->name] = f.type.enum_decl();
    }
    std::string subject = e->subject ? "\n      \"subject\": " + quote(e->subject().name) + "," : "";
    std::string lifecycle;
    if (e->lifecycle == Lifecycle::Create) lifecycle = "\n      \"lifecycle\": \"create\",";
    if (e->lifecycle == Lifecycle::Complete) lifecycle = "\n      \"lifecycle\": \"complete\",";
    if (e->lifecycle == Lifecycle::Abort) lifecycle = "\n      \"lifecycle\": \"abort\",";
    entries.push_back("    {\n      \"name\": " + quote(e->full_name()) + "," + subject + lifecycle +
                      "\n      \"fields\": " + list(fields) + "\n    }");
  }
  std::vector<const ObjectType*> sorted_types;
  for (const auto& t : types) sorted_types.push_back(t.get());
  std::stable_sort(sorted_types.begin(), sorted_types.end(),
                   [](const ObjectType* a, const ObjectType* b) { return a->name < b->name; });
  std::vector<std::string> object_entries;
  for (const ObjectType* t : sorted_types) {
    std::vector<std::string> fields;
    for (const FieldDecl& f : t->fields) {
      const char* property = f.property == Property::Const ? "const" : f.property == Property::SetOnce ? "setOnce" : "mutable";
      fields.push_back(field(f.name, f.type, std::string(", \"property\": \"") + property + "\"" +
                                                 (f.parent ? ", \"role\": \"parent\"" : "")));
      if (f.type.kind == Kind::Enum) enums[f.type.enum_decl()->name] = f.type.enum_decl();
    }
    object_entries.push_back("    {\n      \"name\": " + quote(t->name) + ",\n      \"fields\": " + list(fields) + "\n    }");
  }
  std::vector<std::string> enum_entries;
  for (const auto& [name, d] : enums) {
    std::string values;
    for (std::size_t i = 0; i < d->variants.size(); ++i)
      values += (i ? ", " : "") + quote(d->variants[i].first) + ": " + std::to_string(d->variants[i].second);
    enum_entries.push_back("    {\"name\": " + quote(name) + ", \"values\": {" + values + "}}");
  }
  std::vector<std::string> site_entries;
  for (std::size_t s = 0; s < site_events_.size(); ++s)
    site_entries.push_back("    {\"site_id\": " + std::to_string(s) + ", \"event_name\": " +
                           quote(manifest_events_[site_events_[s].event]->full_name()) +
                           (site_events_[s].blocks ? ", \"blocks\": true" : "") + "}");
  return "{\n  \"events\": [\n" + join(entries) + "\n  ],\n  \"objects\": [\n" + join(object_entries) +
         "\n  ],\n  \"enums\": [\n" + join(enum_entries) + "\n  ],\n  \"sites\": [\n" + join(site_entries) +
         "\n  ]\n}\n";
}

}  // namespace detail

}  // namespace oet
