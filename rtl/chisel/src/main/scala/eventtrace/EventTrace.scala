/* The EventTrace object: the annotation API that designs call. Sites.scala holds the elaboration that turns their
 * blocks into sites, sinks, the manifest, and the generated C++. */
package eventtrace

import chisel3._
import chisel3.experimental.SourceInfo

/** The EventTrace frontend: events with primitive and enum fields, objects, collections, and queries.
  *
  * {{{
  * import eventtrace.EventTrace.syntax._
  * when (fire) {
  *   EventTrace.event("tick") { "count" := count }
  * }
  * when (enterDecode) {
  *   EventTrace.create(new Instruction, event = "decode") { i => i.pc := pc; i.stage := Stage.Decode; active.add(i) }
  * }
  * when (retire) {
  *   val i = active.head
  *   i.event("retire") { active.remove(i); i.complete() }
  * }
  * }}}
  *
  * Scala decides which sites exist, Chisel when a site fires and what it captures, and the runtime, through queries,
  * `iter`, and [[test]], which objects an event acts on and whether a record is kept.
  */
object EventTrace {
  import Sites._

  type ObjectType = eventtrace.ObjectType
  type Collection[T <: eventtrace.ObjectType] = eventtrace.Collection[T]
  type Queue[T <: eventtrace.ObjectType] = eventtrace.Queue[T]
  type Rob[T <: eventtrace.ObjectType] = eventtrace.Rob[T]
  type MapCollection[T <: eventtrace.ObjectType] = eventtrace.MapCollection[T]

  /** Each field decodes into a C++ scalar, so it is at most this wide; a payload may span any number of words. */
  val MaxFieldBits = 64

  /** The runtime marks the fields assigned to an object in one cycle in a 64-bit mask. */
  val MaxObjectFields = 64

  /** Every record already has these keys, so no field may use them. */
  val ReservedFieldNames: Set[String] = Set("cycle", "event_id", "site_id", "subject")


  private[eventtrace] var tracing = false

  /** The design's name, which names its manifest's file, or `None` for the elaborated top module's name. */
  private[eventtrace] var designName: Option[String] = None

  /** Turns tracing on, or off with `on = false`, for what is elaborated next.
    *
    * Tracing is off until a flow turns it on, so generators can carry annotations at no cost to builds that do not
    * trace: event and create blocks are not even run, and no sink is built, so mistakes inside them surface only in
    * traced builds. Collections, object types, and queries built outside an event block are still declared and
    * checked. In Chipyard, a config with `WithEventTrace` turns tracing on.
    *
    * `design` names the design: the runtime writes its manifest beside each trace as `<design>.eventtrace.json`. It
    * must name a file, without a `/`. Left empty, it is the elaborated top module's name.
    */
  def enable(on: Boolean = true, design: String = ""): Unit = {
    require(!design.contains('/'), s"""EventTrace.enable(design = "$design"): a design's name has no /""")
    tracing = on
    designName = Option.when(design.nonEmpty)(design)
  }

  /** Emits a record on every clock edge at which the enclosing `when` conditions hold. */
  def event(name: String)(body: => Unit)(implicit sourceInfo: SourceInfo): Unit = if (tracing) {
    val what = s"""EventTrace.event("$name")"""
    checkEventName(what, name, sourceInfo)
    if (CppGen.ReservedEventNames.contains(name))
      elaborationError(s"$what: the name is reserved in the generated C++", sourceInfo)
    if (objectTypes.contains(name))
      elaborationError(
        s"$what: an object type is also named $name, and the generated C++ would give both one name",
        sourceInfo
      )
    site(what, name, None, created = false, sourceInfo)(body)
  }

  /** Declares a collection of objects of `gen`'s type in the current module. Each elaborated declaration is its own
    * collection; modules share one by passing it, as a constructor parameter or through a `Parameters` key bound in
    * the parent.
    */
  def collection[T <: ObjectType](gen: => T)(implicit name: sourcecode.Name, sourceInfo: SourceInfo): Collection[T] =
    new Collection(declare(gen, CollectionKind.Set, name.value, sourceInfo), () => gen)

  /** Declares a queue of objects of `gen`'s type in the current module, with no capacity: members join at the tail
    * and leave from the head, or all at once. It is shared as a collection is.
    */
  def queue[T <: ObjectType](gen: => T)(implicit name: sourcecode.Name, sourceInfo: SourceInfo): Queue[T] =
    new Queue(declare(gen, CollectionKind.Queue(0), name.value, sourceInfo), () => gen)

  /** Declares a queue that holds at most `entries` members at the end of each cycle. */
  def queue[T <: ObjectType](gen: => T, entries: Int)(implicit name: sourcecode.Name, sourceInfo: SourceInfo): Queue[T] = {
    if (entries < 1) elaborationError(s"queue ${name.value} has $entries entries; a queue has at least 1", sourceInfo)
    new Queue(declare(gen, CollectionKind.Queue(entries), name.value, sourceInfo), () => gen)
  }

  /** Declares a ROB of objects of `gen`'s type in the current module: a queue of at most `entries` members whose tail
    * allocates keys, as a reorder buffer's tail allocates tags. Keys count modulo `keys`, the size of the tag space:
    * 32 for 16 entries tagged with a wrap bit, or `entries` for tags without one.
    */
  def rob[T <: ObjectType](gen: => T, entries: Int, keys: Int)(implicit name: sourcecode.Name, sourceInfo: SourceInfo)
    : Rob[T] = {
    if (entries < 1) elaborationError(s"ROB ${name.value} has $entries entries; a ROB has at least 1", sourceInfo)
    if (keys < entries)
      elaborationError(s"ROB ${name.value} has $keys keys for $entries entries; it needs a key for each entry", sourceInfo)
    new Rob(declare(gen, CollectionKind.Rob(entries, keys), name.value, sourceInfo), () => gen)
  }

  /** Declares a map of objects of `gen`'s type in the current module: members under keys below `entries` that the
    * hardware chooses, as from a free list.
    */
  def map[T <: ObjectType](gen: => T, entries: Int)(implicit name: sourcecode.Name, sourceInfo: SourceInfo)
    : MapCollection[T] = {
    if (entries < 1) elaborationError(s"map ${name.value} has $entries entries; a map has at least 1", sourceInfo)
    new MapCollection(declare(gen, CollectionKind.Map(entries), name.value, sourceInfo), () => gen)
  }

  /** Registers a collection of `kind` holding objects of `gen`'s type, declared as `valName` in the current module. */
  private def declare(gen: => ObjectType, kind: CollectionKind, valName: String, sourceInfo: SourceInfo): CollectionInfo = {
    val module = Module.currentModule.getOrElse(
      elaborationError(
        s"collection $valName is declared outside a module; declare it in a module and pass it to the others",
        sourceInfo
      )
    )
    // An object type builds Chisel types, so it is constructed only once the declaration is known to be in a module.
    val sample = gen
    registerObjectType(sample, sourceInfo)
    val info = new CollectionInfo(collections.length, sample.typeName, module, valName, kind)
    collections += info
    info
  }

  /** Creates an object of `gen`'s type on every clock edge at which the enclosing `when` conditions hold, as the create
    * event named after the type and `event`, such as `packet.arrive`. The block receives the new object's handle, which
    * exists only inside it, initializes its fields, and may add it to collections:
    *
    * {{{
    * EventTrace.create(new Packet, event = "arrive") { p => p.seq := count; arrivals.add(p) }
    * }}}
    */
  def create[T <: ObjectType](gen: => T, event: String)(body: T => Unit)(implicit sourceInfo: SourceInfo): Unit =
    if (tracing) {
      val handle = gen
      val what = s"""create of "${handle.typeName}.$event""""
      checkEventName(what, event, sourceInfo)
      registerObjectType(handle, sourceInfo)
      handle.binding = Binding.Created(open = true)
      try site(what, event, Some(handle), created = true, sourceInfo)(body(handle))
      finally handle.binding = Binding.Created(open = false)
    }

  /** Runs an event block whose subject is an existing object; see [[ObjectType.event]]. */
  private[eventtrace] def objectEvent(handle: ObjectType, event: String, sourceInfo: SourceInfo)(body: => Unit): Unit = if (tracing) {
    val what = s"""${handle.typeName}.event("$event")"""
    checkEventName(what, event, sourceInfo)
    checkHandle(what, handle, sourceInfo)
    registerObjectType(handle, sourceInfo)
    site(what, event, Some(handle), created = false, sourceInfo)(body)
  }

  /** Runs an `iter` block with `member` standing for every member of `view`; see [[View.iter]]. */
  private[eventtrace] def iter[T <: ObjectType](view: ViewExpr, member: T, sourceInfo: SourceInfo)(body: T => Unit): Unit =
    if (tracing) runIter("iter", view, member, None, sourceInfo)(body)

  /** Runs the block of a queue's `clear` or `dropYoungest` or a ROB's `rollback`, `what`, as an `iter` block over
    * `view`, the members that leave. Its one event carries each member's removal.
    */
  private[eventtrace] def leaving[T <: ObjectType](view: ViewExpr, member: T, what: String, sourceInfo: SourceInfo)(
    body: T => Unit
  ): Unit = if (tracing) {
    val iter = runIter(what, view, member, Some(view.collection), sourceInfo)(body)
    if (iter.events != 1)
      elaborationError(
        s"$what's block declares ${iter.events} events; it must hold exactly one event on its member, which carries " +
          "the member's removal",
        sourceInfo
      )
  }

  /** Records that `handle`, which `what` returned, leaves the head of `info` with the one event declared on it. */
  private[eventtrace] def popping(handle: ObjectType, info: CollectionInfo, what: String, sourceInfo: SourceInfo): Unit =
    if (tracing) {
      if (openEvent.value.isDefined)
        elaborationError(
          s"$what is inside an event block; call it outside, and the one event on the member it returns carries the pop",
          sourceInfo
        )
      declarations.pops += new PendingPop(handle, info, what, sourceInfo)
    }

  /** Runs `body` once with `member` standing for every member of `view`, as the open `iter` block, which may not be
    * nested in another or in an event. `leaves` is the collection the member leaves, for the block of a `clear`,
    * `rollback`, or `dropYoungest`. Returns the block, which has counted the events it declared.
    */
  private def runIter[T <: ObjectType](what: String, view: ViewExpr, member: T, leaves: Option[CollectionInfo],
    sourceInfo: SourceInfo)(body: T => Unit): OpenIter = {
    if (openIter.value.isDefined) elaborationError(s"$what is nested inside another iter block, which is not supported", sourceInfo)
    if (openEvent.value.isDefined)
      elaborationError(s"$what is inside an event block; put the events inside the $what block instead", sourceInfo)
    val iter = new OpenIter(member, leaves)
    member.binding = Binding.IterMember(view, open = true)
    try openIter.withValue(Some(iter))(body(member))
    finally member.binding = Binding.IterMember(view, open = false)
    iter
  }

  /** Gates the sites declared in `body` on a test of a view's size, which the runtime evaluates against the state
    * before the clock edge: a site's records are kept only when its tests hold. Hardware never sees a test, so a sink
    * still sends a packet whenever its Chisel conditions hold, and the runtime drops the packet when a test fails;
    * the Chisel conditions therefore set the bandwidth.
    *
    * {{{
    * when (take_pc_wb) {
    *   val writeback = active.where(_.stage === Stage.Writeback)
    *   EventTrace.test(writeback.size === 1) {
    *     val by = writeback.only
    *     younger.iter { i => i.event("flush") { active.remove(i); i.abort(by = by) } }
    *   }.otherwise {
    *     younger.iter { i => i.event("flush") { active.remove(i); i.abort(by = Absent) } }
    *   }
    * }
    * }}}
    *
    * Like an event block, the block runs once at elaboration and declares sites. It may hold queries, events, `iter`
    * blocks, nested tests, and Chisel `when`s around events. A Chisel connection in it would not be gated by the test,
    * so it does not belong there.
    */
  def test(t: Test)(body: => Unit)(implicit sourceInfo: SourceInfo): TestContext = {
    guarded(Guard(t, holds = true), "EventTrace.test", sourceInfo)(body)
    new TestContext(t)
  }

  /** Runs `body` with `guard` gating the sites it declares. */
  private[eventtrace] def guarded(guard: Guard, what: String, sourceInfo: SourceInfo)(body: => Unit): Unit = if (tracing) {
    if (openEvent.value.isDefined)
      elaborationError(s"$what is inside an event block; put the event inside the test instead", sourceInfo)
    if (openIter.value.isDefined)
      elaborationError(s"$what is inside an iter block; put the iter block inside the test instead", sourceInfo)
    openGuards.withValue(openGuards.value :+ guard)(body)
  }

  /** Captures a named event-local value; equivalent to `name := value`. */
  def capture(name: String, value: Bits)(implicit sourceInfo: SourceInfo): Unit =
    addCapture(name, sourceInfo)(what => dataEntry(what, name, value, None, sourceInfo))

  /** Captures a `ChiselEnum` value; consumers see its variant names. The compiler finds its enum from its type. */
  def capture[T <: EnumType](name: String, value: T)(implicit ev: EnumOf[T], sourceInfo: SourceInfo): Unit =
    addCapture(name, sourceInfo)(what => dataEntry(what, name, value, Some(ev.enumObject), sourceInfo))

  /** Captures an object's ID, which the runtime resolves; the record prints it as `type#id`. */
  def capture(name: String, id: IdRef)(implicit sourceInfo: SourceInfo): Unit =
    addCapture(name, sourceInfo) { what =>
      checkIdValue(what, id.handle, sourceInfo)
      Entry(name, Ref(id.handle), Some(FieldType.id(id.handle.typeName)), None)
    }

  /** Captures an object's ID; equivalent to `capture(name, handle.id)`. */
  def capture(name: String, handle: ObjectType)(implicit sourceInfo: SourceInfo): Unit = capture(name, handle.id)

  /** Declares a field this site has no value for, so that it matches the sites sharing its event name. The field
    * takes the type those sites declare, and is left out of this site's records.
    */
  def capture(name: String, value: syntax.Absent.type)(implicit sourceInfo: SourceInfo): Unit =
    addCapture(name, sourceInfo)(_ => Entry(name, Unset, None, None))

  /** The manifest of the most recent elaboration, as JSON: what consumers see, for tools outside the simulator.
    *
    * It describes the design rather than being compiled into the simulator, so each flow writes it with its other
    * descriptions of the design once elaboration has finished. Chipyard registers it with rocket-chip's
    * `ElaborationArtefacts`, which builds each file after elaboration and writes it next to the `.dts`; other flows
    * write it after elaborating. Sites' instance paths, and the types of event-local fields left `Absent` at some
    * sites, are only known once elaboration has finished.
    */
  def manifest: String = {
    val sites = latest.map(resolvedSites).getOrElse(Seq.empty)
    ManifestGen.json(EventSchema.fromSites(sites), sites, latest.toSeq.flatMap(_.objectTypes.values))
  }


  /** What annotations import, as `import eventtrace.EventTrace.syntax._`: `"name" := value` and `Absent`. */
  object syntax {

    /** A string as the name of an event-local field, so that `"name" := value` captures `value` under it. */
    implicit class CaptureName(private val name: String) extends AnyVal {

      /** Captures a `Bool`, `UInt`, or `SInt` value. */
      def :=(value: Bits)(implicit sourceInfo: SourceInfo): Unit = capture(name, value)

      /** Captures a `ChiselEnum` value; consumers see its variant names. */
      def :=[T <: EnumType](value: T)(implicit ev: EnumOf[T], sourceInfo: SourceInfo): Unit = capture(name, value)

      /** Captures an object's ID. */
      def :=(value: IdRef)(implicit sourceInfo: SourceInfo): Unit = capture(name, value)

      /** Captures the ID of the object `value` resolves to. */
      def :=(value: ObjectType)(implicit sourceInfo: SourceInfo): Unit = capture(name, value)

      /** Declares the field without a value at this site, so that its records leave it out. */
      def :=(value: Absent.type)(implicit sourceInfo: SourceInfo): Unit = capture(name, value)
    }

    /** A field this site has no value for, as in `"cause" := Absent` or `inst.cause := Absent`: sites sharing an event
      * name declare the same fields, and the field is left out of this site's records. EventTrace's own word, since
      * Chisel's `DontCare` means the opposite, some value the compiler may choose.
      */
    case object Absent
  }
}

/** What [[EventTrace.test]] returns, for its `otherwise`. */
final class TestContext private[eventtrace] (t: Test) {

  /** Gates the sites declared in `body` on the opposite answer: their records are kept only when the test fails. */
  def otherwise(body: => Unit)(implicit sourceInfo: SourceInfo): Unit =
    EventTrace.guarded(Guard(t, holds = false), "otherwise", sourceInfo)(body)
}
