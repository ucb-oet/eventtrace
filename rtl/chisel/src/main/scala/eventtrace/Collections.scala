/* Collections: a set, a queue, a ROB, and a map, the operations each offers annotations, and their declarations as
 * checks and generation read them. */
package eventtrace

import chisel3._
import chisel3.experimental.{BaseModule, SourceInfo}

/** A collection declared in a module: a set of objects that records the order in which its members joined.
  *
  * {{{
  * val active = EventTrace.collection(new Instruction)
  * when (retire) {
  *   val i = active.head
  *   i.event("retire") { active.remove(i); i.complete() }
  * }
  * }}}
  *
  * A collection is itself a view in join order. `add` and `remove` are effects, legal only inside an event block on
  * the object they name.
  */
final class Collection[T <: ObjectType] private[eventtrace] (info: CollectionInfo, gen: () => T)
    extends View[T](ViewExpr.Source(info), gen) {

  /** The subject joins this collection, last in join order, when the open event fires. */
  def add(handle: T)(implicit sourceInfo: SourceInfo): Unit =
    Sites.effect(Effect.Add(info, None), handle, s"${info.valName}.add", sourceInfo)

  /** The subject leaves this collection when the open event fires. */
  def remove(handle: T)(implicit sourceInfo: SourceInfo): Unit =
    Sites.effect(Effect.Remove(info), handle, s"${info.valName}.remove", sourceInfo)
}

/** What a queue and a ROB share: members leave from the head, through [[pop]], or all at once, through [[clear]]. A
  * queue is itself a view, oldest member first.
  */
sealed abstract class QueueBase[T <: ObjectType] private[eventtrace] (
  private[eventtrace] val info: CollectionInfo,
  gen: () => T) extends View[T](ViewExpr.Source(info), gen) {

  /** The head, which leaves when the one event declared on it fires; or, for the `k`-th of a cycle's pops counting
    * from 0, member `k`. The pops of one cycle must take the first members, as many as there are pops; anything else
    * is a runtime violation. The handle is a chooser's, valid anywhere, and takes exactly one event; `pop` itself is
    * called outside any event block.
    */
  def pop(k: Int = 0)(implicit sourceInfo: SourceInfo): T = {
    val what = if (k == 0) s"${info.valName}.pop()" else s"${info.valName}.pop($k)"
    if (k < 0) Sites.elaborationError(s"$what needs a position of at least 0", sourceInfo)
    val handle = if (k == 0) head else at(k)
    EventTrace.popping(handle, info, what, sourceInfo)
    handle
  }

  /** Every member leaves. `body` runs once at elaboration with a handle standing for every member, as an `iter` block
    * does, and must hold exactly one event on it, which carries the member's removal.
    */
  def clear(body: T => Unit)(implicit sourceInfo: SourceInfo): Unit =
    EventTrace.leaving(ViewExpr.Source(info), gen(), s"${info.valName}.clear", sourceInfo)(body)
}

/** A FIFO declared with [[EventTrace.queue]]: members join at the tail and leave from the head, all at once, or from
  * the tail as its youngest members.
  *
  * {{{
  * val fetchBuf = EventTrace.queue(new Insn, entries = 16)
  * EventTrace.create(new Insn, event = "fetch") { i => i.pc := pc; fetchBuf.add(i) }
  * val h = fetchBuf.pop()
  * h.event("decode") {}
  * fetchBuf.clear { i => i.event("squash") { i.abort() } }
  * fetchBuf.dropYoungest(nkill) { i => i.event("squash") { i.abort() } }
  * }}}
  */
final class Queue[T <: ObjectType] private[eventtrace] (info: CollectionInfo, gen: () => T) extends QueueBase[T](info, gen) {

  /** The subject joins the tail when the open event fires. */
  def add(handle: T)(implicit sourceInfo: SourceInfo): Unit =
    Sites.effect(Effect.Add(info, None), handle, s"${info.valName}.add", sourceInfo)

  /** The `k` youngest members leave, `k` being the hardware's count of them, as when a squash keeps a queue's older
    * members. `body` runs as [[clear]]'s does. A `k` above the number of members is a runtime violation.
    */
  def dropYoungest(k: UInt)(body: T => Unit)(implicit sourceInfo: SourceInfo): Unit = {
    val what = s"${info.valName}.dropYoungest"
    EventTrace.leaving(ViewExpr.Youngest(info, Queries.count(k, what, sourceInfo)), gen(), what, sourceInfo)(body)
  }
}

/** A queue whose tail allocates keys, as a reorder buffer's tail allocates tags, declared with [[EventTrace.rob]].
  * Members are found by key, leave from the head, and leave from the tail on a rollback.
  *
  * {{{
  * val rob = EventTrace.rob(new Insn, entries = 16, keys = 32)
  * i.event("issue") { rob.add(stag, i) }
  * rob(cmplStag).event("complete") { ... }
  * val h = rob.pop()
  * h.event("commit") { h.complete() }
  * rob.rollback(stagFirst) { i => i.event("squash") { i.abort() } }
  * }}}
  */
final class Rob[T <: ObjectType] private[eventtrace] (info: CollectionInfo, gen: () => T) extends QueueBase[T](info, gen) {

  /** The subject joins the tail with `key`, the hardware's tag, when the open event fires. The key must be the one
    * the tail allocates next, counting modulo the ROB's keys; the first addition sets where allocation starts.
    */
  def add(key: UInt, handle: T)(implicit sourceInfo: SourceInfo): Unit = {
    val what = s"${info.valName}.add"
    Sites.effect(Effect.Add(info, Some(Queries.key(info, key, what, sourceInfo))), handle, what, sourceInfo)
  }

  /** The live member with `key`; a runtime violation if there is none. */
  def apply(key: UInt)(implicit sourceInfo: SourceInfo): T = Queries.byKey(info, key, gen, sourceInfo)

  /** Moves the tail back to `newTail`, the value the hardware writes into its tail pointer: the members from the one
    * with key `newTail` through the youngest leave, and allocation continues from `newTail`. `newTail` may also be
    * the key the tail allocates next, which removes nothing; any other key is a runtime violation. `body` runs as
    * [[clear]]'s does.
    */
  def rollback(newTail: UInt)(body: T => Unit)(implicit sourceInfo: SourceInfo): Unit = {
    val what = s"${info.valName}.rollback"
    EventTrace.leaving(ViewExpr.From(info, Queries.key(info, newTail, what, sourceInfo)), gen(), what, sourceInfo)(body)
  }
}

/** Members under keys the hardware chooses, as from a free list, declared with [[EventTrace.map]]. Its views follow
  * join order.
  *
  * {{{
  * val rs = EventTrace.map(new Uop, entries = 24)
  * u.event("insert") { rs.add(slot, u) }
  * rs(pickSlot).event("issue") { ... }
  * }}}
  */
final class MapCollection[T <: ObjectType] private[eventtrace] (info: CollectionInfo, gen: () => T)
    extends View[T](ViewExpr.Source(info), gen) {

  /** The subject joins under `key` when the open event fires. The key must be below the map's entries and free once
    * the cycle's removals apply.
    */
  def add(key: UInt, handle: T)(implicit sourceInfo: SourceInfo): Unit = {
    val what = s"${info.valName}.add"
    Sites.effect(Effect.Add(info, Some(Queries.key(info, key, what, sourceInfo))), handle, what, sourceInfo)
  }

  /** The subject leaves when the open event fires. */
  def remove(handle: T)(implicit sourceInfo: SourceInfo): Unit =
    Sites.effect(Effect.Remove(info), handle, s"${info.valName}.remove", sourceInfo)

  /** The member under `key`; a runtime violation if there is none. */
  def apply(key: UInt)(implicit sourceInfo: SourceInfo): T = Queries.byKey(info, key, gen, sourceInfo)
}

/** What kind of collection a declaration made, with the sizes its checks use. */
private[eventtrace] sealed trait CollectionKind

/** The four kinds of collection. */
private[eventtrace] object CollectionKind {

  /** Members that join and leave in any order, with no capacity; declared with [[EventTrace.collection]]. */
  case object Set extends CollectionKind

  /** A FIFO; `entries` of 0 sets no capacity. */
  final case class Queue(entries: Int) extends CollectionKind

  /** A queue whose tail allocates keys, which count modulo `keys`. */
  final case class Rob(entries: Int, keys: Int) extends CollectionKind

  /** Members under keys below `entries`. */
  final case class Map(entries: Int) extends CollectionKind
}

/** A collection's declaration: its kind, its object type and, for diagnostics, its module instance and `val` name. */
private[eventtrace] final class CollectionInfo(
  val index:    Int,
  val typeName: String,
  val module:   BaseModule,
  val valName:  String,
  val kind:     CollectionKind) {

  /** The declaring module's instance path and the `val` name, such as `Core.active`; valid once elaboration has
    * finished.
    */
  def name: String = s"${module.pathName}.$valName"
}

/** A state change made by an event, applied when the cycle's records have all been handled. */
private[eventtrace] sealed trait Effect

/** The effects an event can have on its subject. */
private[eventtrace] object Effect {

  /** The subject joins `collection`, under `key` for a ROB or a map. */
  final case class Add(collection: CollectionInfo, key: Option[Operand]) extends Effect

  /** The subject leaves a set or a map. */
  final case class Remove(collection: CollectionInfo) extends Effect

  /** The subject, which `pop` returned, leaves the head of a queue or a ROB. */
  final case class Pop(collection: CollectionInfo) extends Effect

  /** The subject leaves a queue or a ROB through the rollback, clear, or dropYoungest whose block holds the event. */
  final case class Drop(collection: CollectionInfo) extends Effect

  /** The subject's life ends, by `complete` or `abort`. */
  case object Destroy extends Effect
}
