/* Generates the C++ header a simulation compiles: each site's handler, which decodes its payload, resolves its
 * handles through the tracked collections, checks its rules, and emits its record and effects. */
package eventtrace

/** Generates the C++ half of the runtime, in three namespaces:
  *
  *  - `eventtrace::generated`: the events' types, with names exactly as written. One struct per event name, with
  *    fields sorted by name, and one enum class per `ChiselEnum` in `generated::enums`. The decoders return them and
  *    the encoders take them; consumers see the manifest and the trace instead.
  *  - `eventtrace::etbf`: one overloaded `encode` per event, which hands it to the runtime's ETBF trace writer: its
  *    subject, and its present fields' values in the manifest's order.
  *  - `eventtrace::sites`: runtime internals. Each site's payload word count, and its event's name, fields, and
  *    whether it has a subject, by which recording triggers name them and the trace writer lays out its events. A decoder per site, since a site's payload layout is internal and may differ
  *    between sites of one event. The tracked objects of each type that a collection holds. And `Tracker`, whose
  *    handler for each site resolves its queries, stages its effects, and writes its events to the trace.
  *
  * An event with a subject sits in a namespace named after its object type, so `packet.arrive` is
  * `generated::packet::arrive`.
  *
  * Keeping helpers out of `generated` means no event name can clash with them. Decoders are straight-line shifts and
  * masks with constant offsets, which stay fast even at the `-Os` level Verilator builds with: about 1 ns per record
  * when measured. Each query compiles into its site's handler as a scan over the collection's members.
  */
private[eventtrace] object CppGen {
  val FileName = "eventtrace_sites.h"

  /** Names that event structs may not take, because `generated` already uses them. */
  val ReservedEventNames: Set[String] = Set("enums")

  /** Why `name` cannot become a C++ type or member name, if it cannot. */
  def identifierError(name: String): Option[String] =
    if (!name.matches("[A-Za-z_][A-Za-z0-9_]*")) Some("names must be C++ identifiers")
    else if (CppKeywords(name)) Some("names must not be C++ keywords")
    else None

  /** The generated header, [[FileName]], for one elaboration's sites with every field typed, its object types, and
    * its collections. `manifest` is the design's manifest, which the runtime writes beside the trace as
    * `<design>.eventtrace.json`, and `manifestSha256` its hash, which the trace's header carries.
    */
  def header(
    sites:          Seq[SiteLayout],
    objectTypes:    Seq[ObjectTypeInfo],
    collections:    Seq[CollectionInfo],
    manifest:       String,
    manifestSha256: String,
    design:         String
  ): String = {
    // The manifest goes in a raw string literal, which ends at the first `)<delimiter>"`; a delimiter has at most 16
    // characters.
    val delimiter = "etmanifest"
    require(!manifest.contains(s")$delimiter\""), s"the manifest holds )$delimiter\", which ends its C++ literal")
    val events = EventSchema.fromSites(sites)
    val enumDefs = (sites.flatMap(_.fields.flatMap(_.enumDef)) ++ objectTypes.flatMap(_.fields.flatMap(_.tpe.enumDef)))
      .distinct.sortBy(_.name)
    val typeNames = (sites.flatMap(_.subject) ++ objectTypes.map(_.name)).distinct.sorted
    // Only objects that a collection can hold are ever found again, so only those are kept.
    val stored = objectTypes.filter(t => collections.exists(_.typeName == t.name)).sortBy(_.name)
    val ordered = sites.sortBy(_.id)
    // Sinks without a payload call eventtrace_emit_w0, which every adapter defines; the others are listed here.
    val wordCounts = ordered.map(_.payloadWords).filter(_ > 0).distinct.sorted.map(n => s"X($n)").mkString(" ")
    val words = if (ordered.isEmpty) "0" else ordered.map(_.payloadWords).mkString(", ")
    val schemas = events.map(e => e.name -> e).toMap
    val eventIndex = events.map(_.name).zipWithIndex.toMap
    // Each event's fields in the manifest's order, as recording triggers name them, with an enum's variants and
    // whether some site leaves the field Absent.
    val variantArrays = enumDefs.map { d =>
      val variants = d.variants.map { case (variant, value) => s"""{"$variant", ${hex(value)}}""" }
      s"constexpr EnumVariant k${d.name}Variants[] = {${variants.mkString(", ")}};"
    }
    val fieldArrays = events.zipWithIndex.filter(_._1.fields.nonEmpty).map { case (e, i) =>
      val fields = e.fields.map { f =>
        val variants = f.enumDef.fold("nullptr, 0")(d => s"k${d.name}Variants, ${d.variants.length}")
        s"""{"${f.name}", ${f.signed}, $variants, ${e.optional(f.name)}}"""
      }
      s"constexpr FieldInfo kEvent${i}Fields[] = {${fields.mkString(", ")}};  // ${commentText(e.name)}"
    }
    val siteEvents = if (ordered.isEmpty) """{"", nullptr, 0, false, false, false}""" else ordered.map { s =>
      val e = schemas(s.name)
      val fields = if (e.fields.isEmpty) "nullptr" else s"info::kEvent${eventIndex(s.name)}Fields"
      val ends = e.lifecycle.exists(l => l == "complete" || l == "abort")
      val creates = e.lifecycle.contains("create")
      s"""{"${cString(s.name)}", $fields, ${e.fields.length}, ${e.subject.isDefined}, $ends, $creates}"""
    }.mkString(",\n    ")
    // Whether each site's records report a wait, and the fields, by position in the manifest's order, that they
    // assign to their subject.
    val blocks = if (ordered.isEmpty) "false" else ordered.map(_.blocks).mkString(", ")
    val assigns = if (ordered.isEmpty) "0" else ordered.map { s =>
      val names = s.plan.toSeq.flatMap(_.assigned.map(_.name)).toSet
      val positions = schemas(s.name).fields.map(_.name).zipWithIndex.collect { case (n, i) if names(n) && i < 64 => i }
      hex(positions.foldLeft(BigInt(0))((mask, i) => mask.setBit(i)))
    }.mkString(", ")
    // Events without a subject sit in `generated`; the others in a namespace named after their object type.
    val eventTypes = events.groupBy(_.subject).toSeq.sortBy(_._1.getOrElse("")).map {
      case (None, group)       => group.map(eventType).mkString("\n")
      case (Some(type_), group) =>
        s"""namespace $type_ {
           |
           |${group.map(eventType).mkString("\n")}
           |}  // namespace $type_
           |""".stripMargin
    }
    val typeIds = typeNames.zipWithIndex.map { case (t, i) => s"constexpr unsigned $t = $i;" }
    val handlers = ordered.map(s => siteHandler(s, schemas(s.name), stored.map(t => t.name -> t).toMap))
    val cases = ordered.map(s => s"      case ${s.id}: site${s.id}(rt, w); break;")
    val storeMembers = stored.map(t => s"  Store<objects::${t.name}> ${t.name}_objects_;")
    val collectionMembers = collections.map { c =>
      val (kind, sizes) = c.kind match {
        case CollectionKind.Set                => ("Collection", "")
        case CollectionKind.Queue(entries)     => ("Queue", s", $entries")
        case CollectionKind.Rob(entries, keys) => ("Rob", s", $entries, ${keys}ull")
        case CollectionKind.Map(entries)       => ("Map", s", $entries")
      }
      s"""  $kind<objects::${c.typeName}> c${c.index}_{*this, ${c.index}, "${cString(c.name)}"$sizes};"""
    }
    s"""// Generated by the EventTrace frontend. Do not edit.
       |#pragma once
       |
       |#include <cstdint>
       |#include <optional>
       |
       |#include "eventtrace_runtime.h"
       |#include "eventtrace_tracker.h"
       |
       |// The nonzero payload word counts of this design's sinks. An adapter defines one entry point per count,
       |// eventtrace_emit_w<n>, by passing a macro taking n.
       |#define EVENTTRACE_PAYLOAD_WORD_COUNTS(X) $wordCounts
       |
       |namespace eventtrace {
       |
       |// ---- The events' types: names exactly as written. A field some site leaves Absent is optional.
       |
       |namespace generated {
       |
       |namespace enums {
       |
       |${enumDefs.map(enumType).mkString("\n")}
       |}  // namespace enums
       |
       |${eventTypes.mkString("\n")}
       |}  // namespace generated
       |
       |// ---- The trace writer: each event's subject, and its present fields' values in the manifest's order.
       |
       |namespace etbf {
       |
       |${events.map(eventEncoder).mkString("\n")}
       |}  // namespace etbf
       |
       |// ---- Runtime internals: each site's payload layout and handler, and the tracked objects.
       |
       |namespace sites {
       |
       |constexpr unsigned kSiteCount = ${ordered.length};
       |
       |// This design's name, and its manifest, which the runtime writes beside the trace as <design>.eventtrace.json.
       |constexpr const char* kDesign = "${cString(design)}";
       |constexpr const char* kManifest = R"$delimiter($manifest)$delimiter";
       |
       |// SHA-256 of this design's manifest, which the trace's header carries.
       |constexpr const char* kManifestSha256 = "$manifestSha256";
       |
       |// Payload words per site, indexed by site ID.
       |constexpr unsigned kPayloadWords[] = {$words};
       |
       |// Whether each site's records find their subject blocked, reporting a wait, indexed by site ID.
       |constexpr bool kBlocks[] = {$blocks};
       |
       |// The fields each site's records assign to their subject, one bit each by position in the manifest's order,
       |// indexed by site ID.
       |constexpr uint64_t kAssigns[] = {$assigns};
       |
       |// Each site's event, indexed by site ID: its name, its fields in the manifest's order, whether it has a subject,
       |// and whether it ends or creates it.
       |namespace info {
       |${(variantArrays ++ fieldArrays).mkString("\n")}
       |}  // namespace info
       |constexpr EventInfo kSiteEvents[] = {
       |    $siteEvents};
       |
       |// Object types, numbered for the runtime's per-type ID counters.
       |constexpr unsigned kObjectTypeCount = ${typeNames.length};
       |namespace object_types {
       |${typeIds.mkString("\n")}
       |}  // namespace object_types
       |
       |${events.flatMap(e => e.sites.map(siteDecoder(e, _))).mkString("\n")}
       |// Live objects of each type that a collection holds. A const field is always set; any other may be unset.
       |namespace objects {
       |
       |${stored.map(objectType).mkString("\n")}
       |}  // namespace objects
       |
       |// This design's objects and collections, and a handler for each site. A handler reads the state before the
       |// clock edge, stages its effects, and checks them against the cycle's other effects; commit() applies them.
       |class Tracker final : public Sites, private Effects {
       | public:
       |  unsigned site_count() const override { return kSiteCount; }
       |  unsigned payload_words(unsigned site) const override { return kPayloadWords[site]; }
       |  const EventInfo& event(unsigned site) const override { return kSiteEvents[site]; }
       |  bool blocks(unsigned site) const override { return kBlocks[site]; }
       |  uint64_t assigns(unsigned site) const override { return kAssigns[site]; }
       |  unsigned object_type_count() const override { return kObjectTypeCount; }
       |  const char* manifest() const override { return kManifest; }
       |  const char* manifest_sha256() const override { return kManifestSha256; }
       |  const char* design() const override { return kDesign; }
       |
       |  void handle(Runtime& rt, unsigned site, [[maybe_unused]] const uint32_t* w) override {
       |    switch (site) {
       |${cases.mkString("\n")}
       |      default: break;
       |    }
       |  }
       |
       |  void commit(Runtime& rt) override { apply(rt); }
       |
       | private:
       |${(storeMembers ++ collectionMembers).mkString("\n")}
       |
       |${handlers.mkString("\n").stripSuffix("\n")}
       |};
       |
       |}  // namespace sites
       |}  // namespace eventtrace
       |""".stripMargin
  }

  /** The C++ type of an event, from outside `generated`. */
  private def eventRef(e: EventSchema): String = s"generated::${e.subject.fold("")(t => s"$t::")}${e.written}"

  /** An event's struct: the ID of its subject, if it has one, and its fields, each optional where some site leaves it
    * `Absent`, under a comment naming the sites that emit it.
    */
  private def eventType(e: EventSchema): String = {
    val subject = e.subject.map(t => s"  unsigned long long subject;  // ID of the $t this event concerns").toSeq
    val members = e.fields.map { f =>
      val t = if (e.optional(f.name)) s"std::optional<${cType(f.tpe.get)}>" else cType(f.tpe.get)
      s"  $t ${f.name};  // ${f.typeName}"
    }
    val origins = e.sites.map(s => s"site ${s.id} in ${commentText(s.instance)} at ${commentText(s.location)}").mkString("; ")
    s"""// Event "${e.name}", emitted by $origins
       |struct ${e.written} {
       |${(subject ++ members).mkString("\n")}
       |};
       |""".stripMargin
  }

  /** Hands one event to the runtime's trace writer: its subject, the positions of its absent fields, and its present
    * fields' values in the manifest's order, which the trace holds in that order. The writer keeps the absent
    * positions in a 64-bit mask, and encodes them as the trace's mask over the optional fields.
    */
  private def eventEncoder(e: EventSchema): String = {
    e.fields.zipWithIndex.find { case (f, i) => i >= 64 && e.optional(f.name) }.foreach { case (f, i) =>
      throw new IllegalArgumentException(
        s"field ${f.name} of event ${e.name} is Absent at some site, but is its field ${i + 1}; the runtime marks " +
          "absent fields by position in a 64-bit mask, so only the first 64 fields may be Absent"
      )
    }
    val subject = e.subject.map(_ => "  out.subject(e.subject);").toSeq
    val fields = e.fields.zipWithIndex.map { case (f, i) =>
      val optional = e.optional(f.name)
      val value = if (optional) s"*e.${f.name}" else s"e.${f.name}"
      // An SInt is ZigZag-encoded, as sint64 is; anything else, including an enum or an ID, is its plain value.
      val call = if (f.signed) s"out.value_signed(int64_t($value));" else s"out.value(uint64_t($value));"
      if (optional) s"  if (e.${f.name}) $call else out.absent($i);" else s"  $call"
    }
    s"""inline void encode(TraceWriter& out, unsigned site, const ${eventRef(e)}& e) {
       |  out.begin(site);
       |${(subject ++ fields).mkString("\n")}
       |  out.end();
       |}
       |""".stripMargin
  }

  /** The decoder of site `s`'s payload into its event's struct: a transmitted field by shifts and masks, and a
    * constant as a literal. A field left `Absent` stays unset, and the handler fills in one holding an object ID.
    */
  private def siteDecoder(e: EventSchema, s: SiteLayout): String = {
    val name = eventRef(e)
    val siteFields = s.fields.map(f => f.name -> f).toMap
    val assigns = e.fields.map { canonical =>
      val f = siteFields(canonical.name)
      f.source match {
        case Packed(offset) => s"  e.${f.name} = ${decode(f)};  // bits ${offset + f.width - 1}..$offset"
        case Constant(_)    => s"  e.${f.name} = ${decode(f)};  // constant, not transmitted"
        case Omitted        => s"  // ${f.name}: Absent at this site, so left out"
        case Reference(_)   => s"  // ${f.name}: an object ID, which the handler resolves"
      }
    }
    s"""// Site ${s.id}: "${e.name}" in ${commentText(s.instance)} at ${commentText(s.location)}, ${s.payloadWords} payload words
       |inline $name decodeSite${s.id}([[maybe_unused]] const uint32_t* w) {
       |  $name e{};
       |${assigns.mkString("\n")}
       |  return e;
       |}
       |""".stripMargin
  }

  /** A tracked object: a const field is always set, since its create block must initialize it. */
  private def objectType(t: ObjectTypeInfo): String = {
    val fields = t.fields.map { f =>
      val cpp = if (f.property == FieldProperty.Const) cType(f.tpe) else s"std::optional<${cType(f.tpe)}>"
      s"  $cpp ${f.name}{};  // ${f.property.toString.head.toLower}${f.property.toString.tail} ${f.tpe.typeName}"
    }
    s"""struct ${t.name} : Object {
       |  static constexpr const char* kTypeName = "${t.name}";
       |${fields.mkString("\n")}
       |};
       |""".stripMargin
  }

  /** One site's handler, a member of `Tracker`. */
  private def siteHandler(s: SiteLayout, e: EventSchema, stored: Map[String, ObjectTypeInfo]): String = {
    val signature = s"  void site${s.id}(Runtime& rt, [[maybe_unused]] const uint32_t* w) {"
    val comment = s"""  // Site ${s.id}: "${s.name}" in ${commentText(s.instance)} at ${commentText(s.location)}"""
    val write = s"etbf::encode(rt.writer(), ${s.id}, e);"
    val body = s.plan match {
      case None =>
        Seq("const auto e = decodeSite" + s.id + "(w);", "[[maybe_unused]] const unsigned long long event = rt.next_event_id();", write)
      case Some(plan) => new HandlerGen(s, e, plan, stored).lines(write)
    }
    (Seq(comment, signature) ++ body.map("    " + _) ++ Seq("  }")).mkString("", "\n", "\n")
  }

  /** The statements of the handler of a site with a subject, a captured ID, or a test. */
  private class HandlerGen(s: SiteLayout, e: EventSchema, plan: SitePlan, stored: Map[String, ObjectTypeInfo]) {
    private val operandIndex = plan.operands.map(_._1).zipWithIndex
    private val bindings = plan.handles.map(h => h.handle.serial -> h.binding).toMap
    private val subject = plan.subject.map(_.handle)
    /** The subject's variable in the generated code. */
    private def subjectVar = handleVar(subject.get)

    /** The handler's statements, ending with `write`, which writes the record. Each decodes the payload and runs the
      * tests first; then a create block's handler creates the object, an `iter` handler loops over its view, writing
      * a record per member, and any other resolves its handles and writes one record.
      */
    def lines(write: String): Seq[String] = {
      val operands = plan.operands.zipWithIndex.map { case ((op, offset), i) =>
        s"const ${cType(op.tpe)} q$i = ${extract(op.tpe, offset)};  // compared in a query"
      }
      // The tests come first, with only the handles their views need, so that a chooser they guard cannot fail and
      // a record that fails them takes no event ID.
      val testedHandles = closure(plan.guards.flatMap(g => Queries.handles(g.test.view)))
      val tested = plan.handles.filter(h => testedHandles.exists(_ eq h.handle))
      val tests = tested.map(resolve) ++ plan.guards.map(guard)
      val others = plan.handles.filterNot(h => subject.exists(_ eq h.handle) || testedHandles.exists(_ eq h.handle))
      plan.subject.map(_.binding) match {
        case Some(Binding.Created(_)) =>
          val typeName = subject.get.typeName
          val create = stored.get(typeName) match {
            case Some(t) =>
              val inits = plan.assigned.map(f => s"$subjectVar->${f.name} = ${value(f)};")
              Seq(s"objects::$typeName* $subjectVar = &${typeName}_objects_.create(rt.create(object_types::$typeName));") ++
                inits :+ s"e.subject = $subjectVar->id;"
            // No query can find an object of a type that no collection holds, so it is not kept.
            case None => Seq(s"e.subject = rt.create(object_types::$typeName);")
          }
          Seq(s"auto e = decodeSite${s.id}(w);") ++ operands ++ tests ++ others.map(resolve) ++
            Seq("[[maybe_unused]] const unsigned long long event = rt.next_event_id();") ++ create ++ references ++ effects :+ write
        case Some(Binding.IterMember(view, _)) =>
          // Resolve before the loop only what the view needs; the rest may depend on the member.
          val before = closure(Queries.handles(view))
          val inside = others.filterNot(h => before.exists(_ eq h.handle))
          Seq(s"const auto decoded = decodeSite${s.id}(w);") ++ operands ++ tests ++
            others.filter(h => before.exists(_ eq h.handle)).map(resolve) ++
            Seq(
              s"const auto& view = ${viewCode(view)};",
              s"for (objects::${subject.get.typeName}* $subjectVar : view) {",
              "  auto e = decoded;"
            ) ++ (inside.map(resolve) ++ existing(write)).map("  " + _) :+ "}"
        case _ =>
          val rest = plan.handles.filterNot(h => testedHandles.exists(_ eq h.handle))
          Seq(s"auto e = decodeSite${s.id}(w);") ++ operands ++ tests ++ rest.map(resolve) ++ existing(write)
      }
    }

    /** Returns from the handler, emitting nothing, unless the test gives the answer under which the site's records are
      * kept.
      */
    private def guard(g: Guard): String = {
      val t = g.test
      val size = s"${viewCode(t.view)}.size() ${t.op.written} ${t.value}u"
      val count = t.op match {
        case CompareOp.Eq => "exactly"
        case CompareOp.Ne => "other than"
        case CompareOp.Lt => "fewer than"
        case CompareOp.Le => "at most"
        case CompareOp.Gt => "more than"
        case CompareOp.Ge => "at least"
      }
      val text = commentText(s"${describe(t.view)} has $count ${t.value} member${if (t.value == 1) "" else "s"}")
      if (g.holds) s"if (!($size)) return;  // kept when $text"
      else s"if ($size) return;  // kept unless $text"
    }

    /** The record and effects of an event on an existing object or on none, once its handles are resolved. */
    private def existing(write: String): Seq[String] = {
      val assigns = plan.assigned.map { f =>
        // Each field has its own bit in the mask of fields assigned this cycle.
        val bit = stored(subject.get.typeName).fields.indexWhere(_.name == f.name)
        val taken = if (f.property == FieldProperty.SetOnce) s"$subjectVar->${f.name}.has_value()" else "false"
        s"""assign(rt, ${s.id}, event, *$subjectVar, $bit, "${f.name}", $taken, [o = $subjectVar, v = ${value(f)}] { o->${f.name} = v; });"""
      }
      subject.map(_ => s"e.subject = $subjectVar->id;").toSeq ++ references ++
        Seq("[[maybe_unused]] const unsigned long long event = rt.next_event_id();") ++ assigns ++ effects :+ write
    }

    /** Event fields holding an object's ID; the subject's is already in the record. */
    private def references: Seq[String] = s.fields.collect { case FieldLayout(name, _, Reference(h), _, _) =>
      s"e.$name = ${if (subject.exists(_ eq h)) "e.subject" else s"${handleVar(h)}->id"};"
    }

    /** The calls that stage the site's effects on its subject, in the order written. */
    private def effects: Seq[String] = plan.effects.map {
      case Effect.Add(c, None)      => s"add(rt, ${s.id}, event, c${c.index}_, *$subjectVar);"
      case Effect.Add(c, Some(key)) => s"add(rt, ${s.id}, event, c${c.index}_, *$subjectVar, ${keyCode(key)});"
      case Effect.Remove(c)         => s"remove(rt, ${s.id}, event, c${c.index}_, *$subjectVar);"
      case Effect.Pop(c)            => s"pop(rt, ${s.id}, event, c${c.index}_, *$subjectVar);"
      case Effect.Drop(c)           => s"drop(rt, ${s.id}, event, c${c.index}_, *$subjectVar);"
      case Effect.Destroy           => s"destroy(rt, ${s.id}, event, ${subject.get.typeName}_objects_, *$subjectVar);"
    }

    /** A ROB's or map's key, widened to the runtime's key type. */
    private def keyCode(key: Operand): String = s"uint64_t(${operandCode(key)})"

    /** The value this site assigns to the subject's field `f`: the ID of the object a handle resolves to, which a
      * create block sets before the record's references, or else the decoded record's.
      */
    private def value(f: ObjectField): String = s.fields.find(_.name == f.name).map(_.source) match {
      case Some(Reference(h)) => s"${handleVar(h)}->id"
      case _                  => if (e.optional(f.name)) s"*e.${f.name}" else s"e.${f.name}"
    }

    /** Declares a chosen handle; `iter` members and new objects are declared where they arise. */
    private def resolve(h: HandlePlan): String = h.binding match {
      case Binding.Chosen(view, Chooser.Key(key), _) =>
        s"objects::${h.typeName}* ${handleVar(h.handle)} = c${view.collection.index}_.lookup(rt, ${s.id}, ${keyCode(key)});"
      case Binding.Chosen(view, chooser, _) =>
        val (helper, k) = chooser match {
          case Chooser.Head   => ("head", "")
          case Chooser.Last   => ("last", "")
          case Chooser.At(i)  => ("at", s"$i, ")
          case Chooser.Only   => ("only", "")
          case Chooser.Key(_) => throw new IllegalStateException("a key lookup has its own helper")
        }
        s"""objects::${h.typeName}* ${handleVar(h.handle)} = query::$helper(rt, ${s.id}, ${viewCode(view)}, $k"${cString(describe(view))}");"""
      case other => throw new IllegalStateException(s"handle ${h.handle.serial} of site ${s.id} is $other")
    }

    /** `handles` and every handle their queries refer to. */
    private def closure(handles: Seq[ObjectType]): Seq[ObjectType] = handles.flatMap { h =>
      h +: (bindings.get(h.serial) match {
        case Some(Binding.Chosen(view, _, _)) => closure(Queries.handles(view))
        case _                                => Nil
      })
    }

    /** C++ for a view's members, in its order, through the collection's members and the `query` helpers. */
    private def viewCode(v: ViewExpr): String = v match {
      case ViewExpr.Source(c) => s"c${c.index}_.members()"
      case ViewExpr.Where(in, m, p) =>
        s"query::where(${viewCode(in)}, [&](objects::${m.typeName}* ${handleVar(m)}) { return ${predCode(p)}; })"
      case ViewExpr.OrderBy(in, m, k) =>
        s"""query::order_by(rt, ${s.id}, ${viewCode(in)}, [&](objects::${m.typeName}* ${handleVar(m)}) -> const auto& """ +
          s"""{ return ${operandCode(k)}; }, "${cString(describe(in))}", "${cString(operandText(k, m))}")"""
      case ViewExpr.From(c, key) => s"c${c.index}_.from(rt, ${s.id}, ${keyCode(key)})"
      case ViewExpr.Youngest(c, k) => s"c${c.index}_.youngest(rt, ${s.id}, ${keyCode(k)})"
    }

    /** C++ for a predicate, with each comparison through its `query` helper. */
    private def predCode(p: Pred): String = p match {
      case Pred.Compare(op, l, r) => s"query::${op.helper}(${operandCode(l)}, ${operandCode(r)})"
      case Pred.And(l, r)         => s"(${predCode(l)} && ${predCode(r)})"
      case Pred.Or(l, r)          => s"(${predCode(l)} || ${predCode(r)})"
      case Pred.Not(q)            => s"!${predCode(q)}"
    }

    /** C++ for an operand's value: a handle's field or ID, a literal, or a hardware value decoded into `q<i>`. */
    private def operandCode(o: Operand): String = o match {
      case Operand.Field(h, f)        => s"${handleVar(h)}->${f.name}"
      case Operand.Id(h)              => s"${handleVar(h)}->id"
      case Operand.Literal(value, t)  => constant(t, value)
      case hw: Operand.Hardware       => s"q${operandIndex.find(_._1 eq hw).get._2}"
    }

    /** A view as diagnostics show it, such as `Core.active matching stage == Decode`. */
    private def describe(v: ViewExpr): String = v match {
      case ViewExpr.Source(c)          => c.name
      case ViewExpr.Where(in, m, p)    => s"${describe(in)} matching ${predText(p, m)}"
      case ViewExpr.OrderBy(in, m, k)  => s"${describe(in)} ordered by ${operandText(k, m)}"
      case ViewExpr.From(c, key)       => s"${c.name} from key ${operandText(key, null)}"
      case ViewExpr.Youngest(c, k)     => s"the ${operandText(k, null)} youngest of ${c.name}"
    }

    /** A predicate as diagnostics show it, with `member`'s own fields unqualified. */
    private def predText(p: Pred, member: ObjectType): String = {

      /** A sub-predicate, in parentheses unless it is a single comparison. */
      def nested(q: Pred) = q match {
        case _: Pred.Compare => predText(q, member)
        case _               => s"(${predText(q, member)})"
      }
      p match {
        case Pred.Compare(op, l, r) => s"${operandText(l, member)} ${op.written} ${operandText(r, member)}"
        case Pred.And(l, r)         => s"${nested(l)} && ${nested(r)}"
        case Pred.Or(l, r)          => s"${nested(l)} || ${nested(r)}"
        case Pred.Not(q)            => s"!${nested(q)}"
      }
    }

    /** An operand as diagnostics show it: a field or ID of `member` bare, another handle's qualified by where the
      * handle comes from, a literal as its variant or value, and a hardware value by its location.
      */
    private def operandText(o: Operand, member: ObjectType): String = {

      /** The prefix that qualifies a field or ID of `h`: none for `member`, else where a chooser picked `h`, or
        * `iter` for an iter member.
        */
      def of(h: ObjectType) =
        if (h eq member) ""
        else bindings.get(h.serial).orElse(Some(h.binding)) match {
          case Some(Binding.Chosen(_, _, at)) => s"(${h.typeName} chosen at $at)."
          case _                              => s"(iter ${h.typeName})."
        }
      o match {
        case Operand.Field(h, f)       => s"${of(h)}${f.name}"
        case Operand.Id(h)             => s"${of(h)}id"
        case Operand.Literal(value, t) =>
          t.enumDef.flatMap(_.variants.find(_._2 == value).map(_._1))
            .getOrElse(if (t.isBool) (value != 0).toString else value.toString)
        case hw: Operand.Hardware      => s"(the value at ${hw.location})"
      }
    }
  }

  /** A handle's variable in generated code: `m` for a query's member, `h` otherwise, numbered by construction. */
  private def handleVar(h: ObjectType): String = h.binding match {
    case Binding.Member(_) => s"m${h.serial}"
    case _                 => s"h${h.serial}"
  }

  /** An enum class with the enum's variants. */
  private def enumType(d: EnumDef): String = {
    val variants = d.variants.map { case (variant, value) => s"  $variant = $value," }
    s"""// ChiselEnum ${commentText(d.fullName)}, ${d.width} bits
       |enum class ${d.name} : ${unsignedType(d.width)} {
       |${variants.mkString("\n")}
       |};
       |""".stripMargin
  }

  /** The narrowest unsigned fixed-width C++ integer type of at least `width` bits. */
  private def unsignedType(width: Int): String = s"uint${Seq(8, 16, 32, 64).find(_ >= width).get}_t"

  /** A field's C++ type: `unsigned long long` for an ID, the enum class for an enum, `bool`, or the narrowest
    * fixed-width integer of its signedness.
    */
  private def cType(t: FieldType): String = {
    require(t.width <= 64, s"a ${t.typeName} field is ${t.width} bits; generated decoders support up to 64")
    if (t.idOf.isDefined) "unsigned long long"
    else t.enumDef match {
      case Some(d)          => s"generated::enums::${d.name}"
      case None if t.isBool => "bool"
      case None if t.signed => s"int${Seq(8, 16, 32, 64).find(_ >= t.width).get}_t"
      case None             => unsignedType(t.width)
    }
  }

  /** C++ for a decoded field's value: extracted from the payload, or its constant. */
  private def decode(f: FieldLayout): String = f.source match {
    case Packed(offset)  => extract(f.tpe.get, offset)
    case Constant(value) => constant(f.tpe.get, value)
    case other           => throw new IllegalStateException(s"field ${f.name} is not decoded: $other")
  }

  /** C++ for a literal of type `t`: an enum's variant, `true` or `false`, or an integer cast to the field's type. */
  private def constant(t: FieldType, value: BigInt): String =
    if (t.enumDef.isDefined)
      t.enumDef.get.variants.find(_._2 == value).map(v => s"${cType(t)}::${v._1}").getOrElse(s"${cType(t)}($value)")
    else if (t.isBool) (if (value != 0) "true" else "false")
    else if (t.signed) s"${cType(t)}(${if (value == Long.MinValue) "-9223372036854775807ll - 1" else s"${value}ll"})"
    else s"${cType(t)}(${hex(value)})"

  /** Straight-line extraction of one value from the payload's 32-bit words. */
  private def extract(t: FieldType, offset: Int): String = {
    if (t.width == 0) return s"${cType(t)}(0)"
    val first = offset / 32
    val last = (offset + t.width - 1) / 32
    val shift = offset % 32
    // Word `first + k` holds field bits starting at 32 * k - shift.
    val parts = (first to last).zipWithIndex.map { case (word, k) =>
      val w = s"uint64_t(w[$word])"
      if (k == 0) { if (shift == 0) w else s"($w >> $shift)" }
      else s"($w << ${32 * k - shift})"
    }
    val raw = if (parts.length == 1) parts.head else parts.mkString("(", " | ", ")")
    val value = if (t.width == 64) raw else s"($raw & ${hex((BigInt(1) << t.width) - 1)})"
    if (t.signed && t.width < 64) {
      val sign = hex(BigInt(1) << (t.width - 1))
      s"${cType(t)}(int64_t(($value ^ $sign) - $sign))"
    } else s"${cType(t)}($value)"
  }

  /** `v` as a hexadecimal `unsigned long long` literal. */
  private def hex(v: BigInt): String = s"0x${v.toString(16)}ull"

  /** `s` escaped for a C++ string literal, with control characters as octal escapes. */
  private def cString(s: String): String = s.flatMap {
    case '"'                  => "\\\""
    case '\\'                 => "\\\\"
    case c if c < ' ' || c == 127 => f"\\${c.toInt}%03o"
    case c                    => c.toString
  }

  /** `s` with each control character a space, so that it stays on its line of a C++ comment. */
  private def commentText(s: String): String = s.map(c => if (c < ' ') ' ' else c)

  private val CppKeywords = Set(
    "alignas", "alignof", "and", "and_eq", "asm", "auto", "bitand", "bitor", "bool", "break", "case", "catch",
    "char", "char8_t", "char16_t", "char32_t", "class", "compl", "concept", "const", "consteval", "constexpr",
    "constinit", "const_cast", "continue", "co_await", "co_return", "co_yield", "decltype", "default", "delete",
    "do", "double", "dynamic_cast", "else", "enum", "explicit", "export", "extern", "false", "float", "for",
    "friend", "goto", "if", "inline", "int", "long", "mutable", "namespace", "new", "noexcept", "not", "not_eq",
    "nullptr", "operator", "or", "or_eq", "private", "protected", "public", "register", "reinterpret_cast",
    "requires", "return", "short", "signed", "sizeof", "static", "static_assert", "static_cast", "struct",
    "switch", "template", "this", "thread_local", "throw", "true", "try", "typedef", "typeid", "typename",
    "union", "unsigned", "using", "virtual", "void", "volatile", "wchar_t", "while", "xor", "xor_eq"
  )
}
