/* EventTrace's elaboration: the state of the blocks open while a design elaborates, the checks on what they declare,
 * and how each site becomes a payload, a sink, and generated files. EventTrace's API calls into it. */
package eventtrace

import chisel3._
import chisel3.experimental.{BaseModule, SourceInfo, SourceLine}
import chisel3.internal.eventtrace.{Elaboration, WhenDepth}
import chisel3.util.Cat
import firrtl.transforms.BlackBoxInlineAnno

import scala.collection.mutable
import scala.util.DynamicVariable

import EventTrace.{MaxFieldBits, MaxObjectFields, ReservedFieldNames, tracing}

/** What elaborating EventTrace's blocks keeps and does: the open event, `iter` block, and tests; the current
  * elaboration's declarations; laying out each site and building its sink; and the checks behind every error.
  */
private[eventtrace] object Sites {

  /** A field's value at one site. */
  private[eventtrace] sealed trait Value

  /** Transmitted in the payload, already extended to the field's type. */
  private[eventtrace] case class Hardware(value: Data) extends Value

  /** Known at elaboration, so supplied by the decoder. */
  private[eventtrace] case class Literal(value: BigInt) extends Value

  /** Left `Absent`. */
  private[eventtrace] case object Unset extends Value

  /** The ID of the object `handle` resolves to, supplied by the runtime. */
  private[eventtrace] case class Ref(handle: ObjectType) extends Value

  /** One field written in the open event: an event-local capture, or an assignment to the subject's `field`. An
    * event-local `Absent` has no type until generation. `role` is set for the `by` field of `abort` or `blocked`.
    */
  private[eventtrace] case class Entry(
    name:  String,
    value: Value,
    tpe:   Option[FieldType],
    field: Option[ObjectField],
    role:  Option[FieldRole] = None) {

    /** Whether the entry assigns a field of the subject, rather than capturing an event-local value. */
    def objectField: Boolean = field.isDefined
  }

  /** The event whose body is running, with the module and `when` depth in which it opened; how it ends its subject,
    * `Some(true)` for `complete`; and whether it finds its subject blocked.
    */
  private[eventtrace] case class OpenEvent(
    name:      String,
    subject:   Option[ObjectType],
    created:   Boolean,
    module:    BaseModule,
    whenDepth: Int,
    entries:   mutable.ArrayBuffer[Entry],
    effects:   mutable.ArrayBuffer[Effect],
    var ends:  Option[Boolean] = None,
    var blocks: Boolean = false)

  private[eventtrace] val openEvent = new DynamicVariable[Option[OpenEvent]](None)

  /** An `iter` block whose body is running: its member handle, and for the block of a `rollback`, `clear`, or
    * `dropYoungest`, the queue its member leaves and the number of events the block has declared so far.
    */
  private[eventtrace] class OpenIter(val member: ObjectType, val leaves: Option[CollectionInfo]) {
    var events = 0
  }

  private[eventtrace] val openIter = new DynamicVariable[Option[OpenIter]](None)

  /** The tests gating the sites declared now, outermost first. */
  private[eventtrace] val openGuards = new DynamicVariable[Seq[Guard]](Seq.empty)

  /** Set while an event reads its enable from `when.cond`, which evaluates every enclosing condition again. */
  private[eventtrace] val computingEnable = new DynamicVariable(false)

  /** What one elaboration has declared. A program may elaborate several designs, as the rejection tests do; each
    * starts afresh, so its site IDs count from 0 and its generated files describe only its own sites.
    */
  private[eventtrace] class Declarations(val elaboration: AnyRef) {
    val siteLayouts = mutable.ArrayBuffer.empty[SiteLayout]

    /** Every enum used so far, by simple name, which generated C++ and the manifest use. */
    val enums = mutable.LinkedHashMap.empty[String, (ChiselEnum, EnumDef)]

    /** Every object type used so far: its fields, their signature, and where it was first used. */
    val objectTypes = mutable.LinkedHashMap.empty[String, ObjectTypeInfo]

    val collections = mutable.ArrayBuffer.empty[CollectionInfo]

    /** Every handle that `pop` returned, in order; see [[popping]]. */
    val pops = mutable.ArrayBuffer.empty[PendingPop]

    /** Whether a sink carries the generated files yet; see [[carryFiles]]. */
    var carried = false
  }

  /** A handle that `what`, a queue's or ROB's `pop`, returned: the one event declared on it carries its removal from
    * `info`, and `carrier` is that event's location once it is declared.
    */
  private[eventtrace] class PendingPop(val handle: ObjectType, val info: CollectionInfo, val what: String, val sourceInfo: SourceInfo) {
    var carrier: Option[String] = None
  }

  private[eventtrace] var latest: Option[Declarations] = None

  /** The current elaboration's declarations. */
  private[eventtrace] def declarations: Declarations = {
    val elaboration = Elaboration.current()
    latest.filter(_.elaboration eq elaboration).getOrElse {
      val fresh = new Declarations(elaboration)
      latest = Some(fresh)
      fresh
    }
  }

  /** The current elaboration's sites, in ID order. */
  private[eventtrace] def siteLayouts = declarations.siteLayouts

  /** The current elaboration's enums, by simple name. */
  private[eventtrace] def enums = declarations.enums

  /** The current elaboration's object types, by name. */
  private[eventtrace] def objectTypes = declarations.objectTypes

  /** The current elaboration's collections, in declaration order, which is their index order. */
  private[eventtrace] def collections = declarations.collections

  /** Every site of an elaboration, each event-local field left `Absent` taking its type from the other sites. A pop
    * whose member never got an event is an error here, since an event on it may follow anywhere in elaboration.
    */
  private[eventtrace] def resolvedSites(d: Declarations): Seq[SiteLayout] = {
    d.pops.find(_.carrier.isEmpty).foreach { p =>
      elaborationError(s"${p.what}'s member has no event, which would carry the pop; declare one event on it", p.sourceInfo)
    }
    EventSchema.resolve(d.siteLayouts.toSeq) match {
      case Right(typed)   => typed
      case Left(untyped) => throw new IllegalArgumentException(untyped.mkString("; "))
    }
  }

  /** The runtime and DPI adapter, shipped in Chisel OET's resources, which link to `runtime/src`. */
  private[eventtrace] val RuntimeSources = Seq("eventtrace_runtime.h", "eventtrace_runtime.cc", "eventtrace_tracker.h", "eventtrace_dpi.cc")

  /** Makes the elaboration's first sink carry everything the simulator compiles besides the RTL: the runtime sources
    * and the generated C++. firtool writes them next to the RTL, as it does any black box's files, so no step has to
    * run after elaboration, in Chipyard or elsewhere.
    *
    * The generated C++ must wait until elaboration has finished, for the same reasons as [[manifest]]. Chisel builds
    * an annotation's contents only then, when it converts the finished circuit. It carries the manifest and the
    * design's name, the one `EventTrace.enable` gave or the circuit's top module's, so that the runtime writes the
    * manifest beside each trace.
    */
  private[eventtrace] def carryFiles(sink: EventTraceSink, d: Declarations): Unit = {
    RuntimeSources.foreach(f => sink.addResource(s"/eventtrace/csrc/$f"))
    val named = EventTrace.designName
    chisel3.experimental.annotate(sink) {
      val sites = resolvedSites(d)
      val manifest = ManifestGen.json(EventSchema.fromSites(sites), sites, d.objectTypes.values.toSeq)
      val manifestSha256 = ManifestGen.sha256(manifest)
      val design = named.getOrElse(sink.toNamed.circuit.name)
      val header =
        CppGen.header(sites, d.objectTypes.values.toSeq, d.collections.toSeq, manifest, manifestSha256, design)
      Seq(BlackBoxInlineAnno(sink.toNamed, CppGen.FileName, header))
    }
  }

  /** One emission site: runs `body` as the open event, then lays out its payload and instantiates its sink. */
  private[eventtrace] def site(what: String, written: String, subject: Option[ObjectType], created: Boolean, sourceInfo: SourceInfo)(
    body: => Unit
  ): Unit = {
    if (openEvent.value.isDefined) elaborationError(s"$what is nested inside another event", sourceInfo)
    openIter.value.foreach { iter =>
      if (!subject.exists(_ eq iter.member))
        elaborationError(s"$what is inside an iter block, which may hold only events on its member", sourceInfo)
    }
    val guards = openGuards.value
    val name = SiteLayout.qualifiedName(subject.map(_.typeName), written)

    // The library call does not inherit the `when` the way a printf does; capture it explicitly. `when.cond`
    // evaluates each enclosing condition again, so a condition that builds state builds it twice; Utils' edges
    // reject being evaluated again.
    val enable = computingEnable.withValue(true)(when.cond)
    val module = Module.currentModule.getOrElse(elaborationError(s"$what is outside a module", sourceInfo))
    val open = OpenEvent(name, subject, created, module, WhenDepth(), mutable.ArrayBuffer.empty, mutable.ArrayBuffer.empty)
    // The event in the block of a rollback, clear, or dropYoungest carries its member's removal from that queue.
    openIter.value.foreach { iter =>
      iter.leaves.foreach(info => open.effects += Effect.Drop(info))
      iter.events += 1
    }
    // The one event on a member that pop returned carries its removal from the head.
    subject.flatMap(s => declarations.pops.find(_.handle eq s)).foreach { p =>
      p.carrier.foreach { first =>
        elaborationError(
          s"$what is a second event on the member ${p.what} returns; the first, at $first, carries the pop, and a " +
            "popped member takes exactly one event",
          sourceInfo
        )
      }
      p.carrier = Some(location(sourceInfo))
      open.effects += Effect.Pop(p.info)
    }
    openEvent.withValue(Some(open))(body)
    val entries = open.entries
    val lifecycle =
      if (created) Some("create") else open.ends.map(normal => if (normal) "complete" else "abort")

    if (created) subject.foreach { handle =>
      val missing = handle.fields.filter(_.property == FieldProperty.Const).map(_.name).filterNot { field =>
        entries.exists(e => e.objectField && e.name == field && e.value != Unset)
      }
      if (missing.nonEmpty)
        elaborationError(
          s"$what does not initialize const field(s) ${missing.mkString(", ")}; Absent does not count",
          sourceInfo
        )
    }

    // Transmitted fields are laid out in declaration order, starting at the least significant bit, followed by the
    // hardware values the site's queries and tests compare with.
    val refs = entries.collect { case Entry(_, Ref(handle), _, _, _) => handle }
    val tested = guards.map(_.test.view)
    val resolved = Option.when(subject.isDefined || refs.nonEmpty || guards.nonEmpty)(
      handles(what, open, subject.toSeq ++ refs ++ tested.flatMap(Queries.handles), tested, sourceInfo)
    )
    // A ROB's or map's key travels in the payload too, after the values its queries compare with.
    val keys = open.effects.toSeq.collect { case Effect.Add(_, Some(h: Operand.Hardware)) => h }
    val queryValues = resolved.toSeq.flatMap(_._2).foldLeft(Seq.empty[Operand.Hardware]) { (vs, v) =>
      if (vs.exists(_ eq v)) vs else vs :+ v
    } ++ keys
    val packed = entries.collect { case Entry(field, Hardware(value), Some(t), _, _) => (field, value, t.width) }
    val offsets = packed.map(_._1).zip(packed.scanLeft(0)(_ + _._3)).toMap
    val operandOffsets = queryValues.zip(queryValues.scanLeft(packed.map(_._3).sum)(_ + _.tpe.width))
    val payloadBits = packed.map(_._3).sum + queryValues.map(_.tpe.width).sum
    val payloadWords = (payloadBits + 31) / 32
    val fields = entries.toSeq.map { e =>
      val source = e.value match {
        case Hardware(_)    => Packed(offsets(e.name))
        case Literal(value) => Constant(value)
        case Unset          => Omitted
        case Ref(handle)    => Reference(handle)
      }
      FieldLayout(e.name, e.tpe, source, e.role, e.objectField)
    }
    checkNamesakes(what, name, lifecycle, fields, sourceInfo)

    val plan = resolved.map { case (handlePlans, _) =>
      SitePlan(
        subject.map(s => handlePlans.find(_.handle eq s).get),
        handlePlans,
        operandOffsets,
        entries.toSeq.collect { case Entry(_, value, _, Some(field), _) if value != Unset => field },
        open.effects.toSeq,
        guards
      )
    }
    val siteId = siteLayouts.length
    val sink = Module(new EventTraceSink(siteId, payloadWords)).suggestName(s"eventtrace_${name.replace('.', '_')}")
    sink.clock := Module.clock
    sink.reset := Module.reset.asBool
    sink.enable := enable
    val transmitted = packed.map(_._2.asUInt) ++ queryValues.map(_.value.asUInt)
    sink.payload.foreach(_ := Cat(transmitted.reverse.toSeq))
    val d = declarations
    if (!d.carried) {
      d.carried = true
      carryFiles(sink, d)
    }
    siteLayouts += SiteLayout(siteId, written, subject.map(_.typeName), lifecycle, open.blocks, location(sourceInfo), fields,
      payloadWords, module, plan)
  }

  /** Every handle a site resolves, starting from its subject, the handles whose IDs it captures, and the handles its
    * tests' views refer to, and following the queries they come from, in construction order; and the hardware values
    * those queries and the tested views compare with.
    */
  private[eventtrace] def handles(what: String, open: OpenEvent, roots: Seq[ObjectType], tested: Seq[ViewExpr], sourceInfo: SourceInfo)
    : (Seq[HandlePlan], Seq[Operand.Hardware]) = {
    val seen = mutable.LinkedHashMap.empty[Long, ObjectType]
    /** Adds `handle`, once, after checking it, then every handle its query refers to. */
    def visit(handle: ObjectType): Unit = if (!seen.contains(handle.serial)) {
      seen(handle.serial) = handle
      checkHandle(what, handle, sourceInfo)
      viewOf(handle).foreach(view => Queries.handles(view).foreach(visit))
    }
    roots.foreach(visit)
    val ordered = seen.values.toSeq.sortBy(_.serial)
    val values = mutable.ArrayBuffer.empty[Operand.Hardware]
    val chosenBy = ordered.flatMap(h => h.binding match {
      case Binding.Chosen(_, chooser, _) => Queries.hardware(chooser)
      case _                             => Nil
    })
    ((ordered.flatMap(viewOf) ++ tested).flatMap(Queries.hardware) ++ chosenBy).foreach { v =>
      if (!values.exists(_ eq v)) values += v
    }
    values.foreach { v =>
      if (!(v.module eq open.module))
        elaborationError(
          s"$what uses a query comparing with a hardware value from another module (at ${v.location}); a query's " +
            "hardware values count as captures of the events using it, so they must be in the event's module",
          sourceInfo
        )
    }
    (ordered.map(h => HandlePlan(h, h.binding)), values.toSeq)
  }

  /** The view a chosen handle or an `iter` member comes from; none for any other handle. */
  private[eventtrace] def viewOf(handle: ObjectType): Option[ViewExpr] = handle.binding match {
    case Binding.Chosen(view, _, _)   => Some(view)
    case Binding.IterMember(view, _) => Some(view)
    case _                            => None
  }

  /** A handle may be used where its object can be resolved: inside its create or `iter` block, or anywhere if a
    * chooser produced it.
    */
  private[eventtrace] def checkHandle(what: String, handle: ObjectType, sourceInfo: SourceInfo): Unit = handle.binding match {
    case Binding.Chosen(_, _, _) | Binding.Created(true) | Binding.IterMember(_, true) =>
    case Binding.Created(false) => elaborationError(s"$what uses a handle after its create block closed", sourceInfo)
    case Binding.IterMember(_, false) =>
      elaborationError(s"$what uses an iter member after its iter block closed", sourceInfo)
    case Binding.Member(_) =>
      elaborationError(s"$what uses the member of a where or orderBy outside its predicate", sourceInfo)
    case Binding.Unbound =>
      elaborationError(s"$what uses an object that no create block or query produced", sourceInfo)
  }

  /** A handle whose ID is a field's value must name an object that exists at the event, created in an earlier cycle,
    * so it is not the handle of an open create block, whose object exists only from the next cycle.
    */
  private[eventtrace] def checkIdValue(what: String, handle: ObjectType, sourceInfo: SourceInfo): Unit = {
    checkHandle(what, handle, sourceInfo)
    if (handle.binding == Binding.Created(true))
      elaborationError(
        s"$what names the object its create block creates, which exists only from the next cycle; an ID field names " +
          "an object created in an earlier cycle",
        sourceInfo
      )
  }

  /** Adds the event field `name`; `described` names the call in errors, `capture("name")` by default. */
  private[eventtrace] def addCapture(name: String, sourceInfo: SourceInfo, described: String = "")(entry: String => Entry): Unit = {
    val what = if (described.nonEmpty) described else s"""capture("$name")"""
    val open = openEvent.value.getOrElse(elaborationError(s"$what is outside an EventTrace.event block", sourceInfo))
    checkScope(what, open, sourceInfo)
    CppGen.identifierError(name).foreach(reason => elaborationError(s"$what: $reason", sourceInfo))
    if (ReservedFieldNames.contains(name))
      elaborationError(
        s"$what uses a reserved name; every record already has ${ReservedFieldNames.toSeq.sorted.mkString(", ")}",
        sourceInfo
      )
    open.entries.find(_.name == name).foreach { e =>
      if (e.objectField) elaborationError(s"$what has the name of a field this block assigns to its subject", sourceInfo)
      else elaborationError(s"$what repeats a field of the same event", sourceInfo)
    }
    open.entries += entry(what)
  }

  /** The entry capturing `v` as the event-local field `name`, typed from `v`, with `enumObject` for an enum value. A
    * literal is supplied by the decoder; any other value travels in the payload.
    */
  private[eventtrace] def dataEntry(what: String, name: String, v: Data, enumObject: Option[ChiselEnum], sourceInfo: SourceInfo): Entry = {
    val tpe = FieldType(knownWidth(what, v, sourceInfo), v.isInstanceOf[SInt], v.isInstanceOf[Bool],
      enumObject.map(registerEnum(_, sourceInfo)))
    Entry(name, v.litOption.map(Literal).getOrElse(Hardware(v)), Some(tpe), None)
  }

  /** Records an assignment to a field of the open event's subject; `None` is `Absent`. */
  private[eventtrace] def assignField(field: ObjectField, value: Option[Data], sourceInfo: SourceInfo): Unit = {
    val what = s"${field.owner.typeName}.${field.name} :="
    addAssignment(what, field, value.isDefined, sourceInfo)(value match {
      case None => Entry(field.name, Unset, Some(field.tpe), Some(field))
      case Some(v) =>
        val extended = extend(what, field.tpe, v, sourceInfo)
        Entry(field.name, v.litOption.map(Literal).getOrElse(Hardware(extended)), Some(field.tpe), Some(field))
    })
  }

  /** Records the ID of the object `handle` resolves to as a field of the open event's subject. */
  private[eventtrace] def assignId(field: ObjectField, handle: ObjectType, sourceInfo: SourceInfo): Unit = {
    val what = s"${field.owner.typeName}.${field.name} :="
    addAssignment(what, field, assigns = true, sourceInfo) {
      checkIdValue(what, handle, sourceInfo)
      val held = field.tpe.idOf.get
      if (handle.typeName != held)
        elaborationError(
          s"$what assigns the ID of an object of type ${handle.typeName} to a field holding IDs of type $held",
          sourceInfo
        )
      Entry(field.name, Ref(handle), Some(field.tpe), Some(field))
    }
  }

  /** Adds `entry`, an assignment to `field` of the open event's subject, once the rules for every assignment hold. */
  private[eventtrace] def addAssignment(what: String, field: ObjectField, assigns: Boolean, sourceInfo: SourceInfo)(entry: => Entry): Unit = {
    checkHandle(what, field.owner, sourceInfo)
    val open = subjectEvent(what, field.owner, sourceInfo)
    if (field.property == FieldProperty.Const && !open.created && assigns)
      elaborationError(s"$what assigns a const field outside its object's create block", sourceInfo)
    open.entries.find(_.name == field.name).foreach { e =>
      if (e.objectField) elaborationError(s"$what assigns the field a second time in one block", sourceInfo)
      else elaborationError(s"$what has the name of an event field this block captures", sourceInfo)
    }
    open.entries += entry
  }

  /** Records `add` or `remove` on the open event's subject. */
  private[eventtrace] def effect(effect: Effect, handle: ObjectType, what: String, sourceInfo: SourceInfo): Unit = {
    checkHandle(what, handle, sourceInfo)
    subjectEvent(what, handle, sourceInfo).effects += effect
  }

  /** Records the end of the open event's subject, normal for `complete` and abnormal for `abort`, and the `by` field
    * of `abort(by = ...)`: `Some(None)` for `Absent`.
    */
  private[eventtrace] def end(handle: ObjectType, normal: Boolean, by: Option[Option[ObjectType]], sourceInfo: SourceInfo)
    : Unit = if (tracing) {
    val what = s"${handle.typeName}.${if (normal) "complete" else "abort"}()"
    checkHandle(what, handle, sourceInfo)
    val open = subjectEvent(what, handle, sourceInfo)
    if (open.created)
      elaborationError(s"$what is in its subject's create block; no event both creates and ends its subject", sourceInfo)
    if (open.effects.contains(Effect.Destroy)) elaborationError(s"$what ends the subject a second time", sourceInfo)
    open.effects += Effect.Destroy
    open.ends = Some(normal)
    by.foreach(addBy(what, _, FieldRole.AbortedBy, sourceInfo))
  }

  /** Records that the open event finds its subject blocked, and the `by` field of `blocked(by = ...)`. */
  private[eventtrace] def blocked(handle: ObjectType, by: Option[Option[ObjectType]], sourceInfo: SourceInfo): Unit =
    if (tracing) {
      val what = s"${handle.typeName}.blocked()"
      checkHandle(what, handle, sourceInfo)
      val open = subjectEvent(what, handle, sourceInfo)
      if (open.blocks) elaborationError(s"$what says a second time that the subject is blocked", sourceInfo)
      open.blocks = true
      by.foreach(addBy(what, _, FieldRole.BlockedBy, sourceInfo))
    }

  /** Captures the field `by`, naming the object that aborted or blocks the subject, or `Absent` for `None`. */
  private[eventtrace] def addBy(what: String, by: Option[ObjectType], role: FieldRole, sourceInfo: SourceInfo): Unit =
    addCapture("by", sourceInfo, s"$what's by") { w =>
      by match {
        case Some(handle) =>
          checkIdValue(w, handle, sourceInfo)
          Entry("by", Ref(handle), Some(FieldType.id(handle.typeName)), None, Some(role))
        case None => Entry("by", Unset, None, None, Some(role))
      }
    }

  /** The open event, if `handle` is its subject: every effect acts on its event's subject. */
  private[eventtrace] def subjectEvent(what: String, handle: ObjectType, sourceInfo: SourceInfo): OpenEvent = {
    val open = openEvent.value.getOrElse(elaborationError(s"$what is outside an event block", sourceInfo))
    if (open.subject.isEmpty)
      elaborationError(s"""$what is in the event "${open.name}", which has no subject and so no effects""", sourceInfo)
    if (!open.subject.exists(_ eq handle))
      elaborationError(
        s"""$what acts on an object that is not the subject of the event "${open.name}"; every effect acts on """ +
          "its event's subject",
        sourceInfo
      )
    checkScope(what, open, sourceInfo)
    open
  }

  /** `value` extended to an object field's type. Truncation and mixing `UInt` with `SInt` are errors; `Bool` and
    * `UInt<1>` convert both ways. An enum field's static type already admits only its own enum.
    */
  private[eventtrace] def extend(what: String, t: FieldType, value: Data, sourceInfo: SourceInfo): Data = {
    val width = knownWidth(what, value, sourceInfo)
    /** Stops elaboration: the value is wider than the field. */
    def truncation = elaborationError(
      s"$what assigns a $width-bit value to a ${t.typeName} field; truncate it explicitly, as in x(${t.width - 1}, 0)",
      sourceInfo
    )
    /** Stops elaboration: the value is a `kind`, which the field's type does not admit. */
    def mixing(kind: String) = elaborationError(s"$what assigns a $kind value to a ${t.typeName} field", sourceInfo)
    if (t.enumDef.isDefined) value
    else if (t.isBool) value match {
      case b: Bool                => b
      case u: UInt if width == 1 => u.asBool
      case _: UInt                => truncation
      case _                      => mixing("SInt")
    }
    else if (t.signed) value match {
      case s: SInt if width <= t.width => s.pad(t.width)
      case _: SInt                     => truncation
      case _                           => mixing("UInt")
    }
    else value match {
      case u: UInt if width <= t.width => u.asUInt.pad(t.width)
      case _: UInt                     => truncation
      case _                           => mixing("SInt")
    }
  }

  /** The type of an object field declared from `gen`. */
  private[eventtrace] def typeOf(gen: Data, enumObject: Option[ChiselEnum], name: String, sourceInfo: SourceInfo): FieldType = {
    val what = checkFieldName(name, sourceInfo)
    FieldType(knownWidth(what, gen, sourceInfo), gen.isInstanceOf[SInt], gen.isInstanceOf[Bool],
      enumObject.map(registerEnum(_, sourceInfo)))
  }

  /** The type of an object field holding the ID of an object of type `objectType`. */
  private[eventtrace] def idTypeOf(objectType: String, name: String, sourceInfo: SourceInfo): FieldType = {
    checkFieldName(name, sourceInfo)
    FieldType.id(objectType)
  }

  /** Checks an object field's name, and returns how errors describe the field. */
  private[eventtrace] def checkFieldName(name: String, sourceInfo: SourceInfo): String = {
    val what = s"object field $name"
    CppGen.identifierError(name).foreach(reason => elaborationError(s"$what: $reason", sourceInfo))
    if (ReservedFieldNames.contains(name))
      elaborationError(
        s"$what uses a reserved name; every record already has ${ReservedFieldNames.toSeq.sorted.mkString(", ")}",
        sourceInfo
      )
    what
  }

  /** The type of a value compared in a query: `known` for a value of an enum field's enum, else its own. */
  private[eventtrace] def valueType(what: String, value: Data, known: Option[FieldType], sourceInfo: SourceInfo): FieldType =
    known.getOrElse(FieldType(knownWidth(what, value, sourceInfo), value.isInstanceOf[SInt], value.isInstanceOf[Bool], None))

  /** A capture or effect must be in the event's own module, and under no `when` nested inside the event. */
  private[eventtrace] def checkScope(what: String, open: OpenEvent, sourceInfo: SourceInfo): Unit = {
    // The sink lives in the event's module, so it cannot reach a value inside a child module's constructor.
    if (!Module.currentModule.exists(_ eq open.module))
      elaborationError(
        s"""$what is in a different module from the event "${open.name}", """ +
          "for example in a child module elaborated inside the event body; capture in the event's own module",
        sourceInfo
      )
    // The payload is connected in the event's own scope, so a nested `when` would not govern this field.
    if (WhenDepth() > open.whenDepth)
      elaborationError(
        s"""$what is under a `when` nested inside the event "${open.name}"; """ +
          "conditional fields and effects are not supported, so use Mux or a separate event",
        sourceInfo
      )
  }

  /** `value`'s width, which must be known and at most [[MaxFieldBits]]. */
  private[eventtrace] def knownWidth(what: String, value: Data, sourceInfo: SourceInfo): Int = {
    val width = value.widthOption.getOrElse(
      elaborationError(s"$what has an unknown width; slice or pad it to a known width", sourceInfo)
    )
    if (width > MaxFieldBits)
      elaborationError(
        s"$what is $width bits wide; a field decodes into a C++ scalar of at most $MaxFieldBits bits, " +
          "so split it into several fields",
        sourceInfo
      )
    width
  }

  /** An event's name becomes a C++ struct, so it must be a C++ identifier and not a keyword. */
  private[eventtrace] def checkEventName(what: String, name: String, sourceInfo: SourceInfo): Unit =
    CppGen.identifierError(name).foreach(reason => elaborationError(s"$what: $reason", sourceInfo))

  /** Object types become C++ namespaces, so their names follow the event-name rules; all instances of one object type
    * must declare the same fields, which matters for an object type with parameters.
    */
  private[eventtrace] def registerObjectType(handle: ObjectType, sourceInfo: SourceInfo): Unit = {
    val name = handle.typeName
    val signature = handle.fields.map(f => s"${f.name}: ${f.tpe.typeName} ${f.property}${f.role.fold("")(r => s" ${r.written}")}")
    objectTypes.get(name) match {
      case Some(known) if known.signature == signature =>
      case Some(known) =>
        elaborationError(
          s"object type $name declares [${signature.mkString(", ")}], but the instance first used at " +
            s"${known.location} declares [${known.signature.mkString(", ")}]; all instances of an object type must " +
            "declare the same fields",
          sourceInfo
        )
      case None =>
        CppGen.identifierError(name).foreach(reason => elaborationError(s"object type $name: $reason", sourceInfo))
        if (CppGen.ReservedEventNames.contains(name))
          elaborationError(s"object type $name: the name is reserved in the generated C++", sourceInfo)
        siteLayouts.find(s => s.subject.isEmpty && s.written == name).foreach { other =>
          elaborationError(
            s"""object type $name has the name of the event at ${other.location}, and the generated C++ would give """ +
              "both one name",
            sourceInfo
          )
        }
        val parents = handle.fields.filter(_.role.contains(FieldRole.Parent)).map(_.name)
        if (parents.length > 1)
          elaborationError(s"object type $name declares parents ${parents.mkString(", ")}; a type has at most one", sourceInfo)
        if (handle.fields.length > MaxObjectFields)
          elaborationError(
            s"object type $name declares ${handle.fields.length} fields; an object type has at most $MaxObjectFields",
            sourceInfo
          )
        objectTypes(name) = ObjectTypeInfo(name, handle.fields, signature, location(sourceInfo))
    }
  }

  /** Generated C++ and the manifest name an enum by its simple name, so two different enums may not share one. */
  private[eventtrace] def registerEnum(e: ChiselEnum, sourceInfo: SourceInfo): EnumDef = {
    val d = EnumDef(e)
    enums.get(d.name) match {
      case Some((other, known)) if other ne e =>
        elaborationError(
          s"two different ChiselEnums are named ${d.name}: ${known.fullName} and ${d.fullName}; enum names must be unique",
          sourceInfo
        )
      case Some((_, known)) => known
      case None =>
        CppGen.identifierError(d.name).foreach(reason => elaborationError(s"ChiselEnum ${d.fullName}: $reason", sourceInfo))
        d.variants.foreach { case (variant, _) =>
          CppGen.identifierError(variant).foreach { reason =>
            elaborationError(s"ChiselEnum ${d.fullName} variant $variant: $reason", sourceInfo)
          }
        }
        enums(d.name) = (e, d)
        d
    }
  }

  /** Sites sharing a name are one event to consumers. They must declare the same fields, in any order, with the
    * same types where both declare one, since an event-local `Absent` has none; give a field the same role, where
    * one declares a role and the other declares one too or gives the field a value; agree on whether a field assigns
    * the subject's field of its name, where one assigns it and the other gives it a value; and agree on creating,
    * completing, or aborting the subject. A site that leaves a field `Absent` as a plain capture gives it no role and
    * assigns nothing, so it agrees with the others on both.
    */
  private[eventtrace] def checkNamesakes(
    what:       String,
    name:       String,
    lifecycle:  Option[String],
    fields:     Seq[FieldLayout],
    sourceInfo: SourceInfo
  ): Unit =
    siteLayouts.filter(_.name == name).foreach { other =>
      /** Fields as `name: type`, sorted, as the error shows them. */
      def signature(fs: Seq[FieldLayout]) = fs.map(f => s"${f.name}: ${f.typeName}").sorted.mkString("[", ", ", "]")
      val conflicting = fields.map(_.name).toSet != other.fields.map(_.name).toSet || fields.exists { f =>
        other.fields.find(_.name == f.name).exists(o => f.tpe.isDefined && o.tpe.isDefined && f.tpe != o.tpe)
      }
      if (conflicting)
        elaborationError(
          s"$what declares ${signature(fields)}, but the site with the same name at ${other.location} declares " +
            s"${signature(other.fields)}; sites sharing an event name must declare exactly the same fields",
          sourceInfo
        )
      /** A field's role as the error shows it. */
      def role(f: FieldLayout) = f.role.map(_.written).getOrElse("no role")
      fields.foreach { f =>
        other.fields.find(_.name == f.name).foreach { o =>
          val disagree = (f.role, o.role) match {
            case (Some(a), Some(b)) => a != b
            case (Some(_), None)    => o.source != Omitted
            case (None, Some(_))    => f.source != Omitted
            case (None, None)       => false
          }
          if (disagree)
            elaborationError(
              s"$what gives field ${f.name} ${role(f)}, but the site with the same name at ${other.location} gives it " +
                s"${role(o)}; sites sharing an event name must give a field the same role",
              sourceInfo
            )
          /** How the site writes the field, as the error shows it. */
          def written(g: FieldLayout) = if (g.assigns) "assigns it to the subject" else "captures it"
          // A site that leaves a field Absent as a capture writes nothing, so it agrees with sites assigning it.
          val (assigning, capturing) = if (f.assigns) (f, o) else (o, f)
          if (assigning.assigns && !capturing.assigns && capturing.source != Omitted)
            elaborationError(
              s"$what ${written(f)} as field ${f.name}, but the site with the same name at ${other.location} " +
                s"${written(o)}; sites sharing an event name must agree on whether a field assigns the subject's field",
              sourceInfo
            )
        }
      }
      if (lifecycle != other.lifecycle)
        elaborationError(
          s"$what and the site with the same name at ${other.location} disagree on creating, completing, or aborting " +
            "their subject; sites sharing an event name must agree on lifecycle",
          sourceInfo
        )
    }

  /** A source location as diagnostics and the manifest show it, `file:line`. */
  private[eventtrace] def location(sourceInfo: SourceInfo): String = sourceInfo match {
    case SourceLine(file, line, _) => s"$file:$line"
    case _                         => "unknown location"
  }

  /** Stops elaboration with `message`, followed by the source location. */
  private[eventtrace] def elaborationError(message: String, sourceInfo: SourceInfo): Nothing =
    throw new IllegalArgumentException(s"$message (${location(sourceInfo)})")
}

/** An object type's declaration as first used: its fields, in declaration order, and their signature. */
private[eventtrace] case class ObjectTypeInfo(name: String, fields: Seq[ObjectField], signature: Seq[String], location: String)
