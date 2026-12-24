/* Designs breaking a rule of collections, queries, tests, events, or fields, each of which must fail to elaborate with
 * its own error. */
package eventtrace.tests.collections

import chisel3._
import circt.stage.ChiselStage
import eventtrace.EventTrace
import eventtrace.EventTrace.syntax._

/** The stage an instruction is in, which its `stage` field holds. */
object Stage extends ChiselEnum {
  val Decode, Execute, Writeback = Value
}

/** An instruction, with a field of each property: its PC and whether it is odd, const; its stage, mutable; and its
  * result, setOnce.
  */
class Instruction extends EventTrace.ObjectType("instruction") {
  val pc     = const(UInt(8.W))
  val odd    = const(Bool())
  val stage  = mutable(Stage())
  val result = setOnce(UInt(8.W))
}

/** A request, which keeps the ID of the instruction that issued it as its parent. */
class Request extends EventTrace.ObjectType("request") {
  val insn = parent(new Instruction)
}

/** A second object type, so that a query can compare IDs of two types. */
class Token extends EventTrace.ObjectType("token") {
  val slot = const(UInt(4.W))
}

/** An object type declaring two parents, which elaboration rejects: a type has at most one. */
class TwoParents extends EventTrace.ObjectType("two_parents") {
  val a = parent(new Instruction)
  val b = parent(new Instruction)
}

/** A design whose body runs inside one module with an 8-bit input `a`, a signed one `s`, and a collection. */
class Case(body: (UInt, SInt, EventTrace.Collection[Instruction]) => Unit) extends Module {
  val a = IO(Input(UInt(8.W)))
  val s = IO(Input(SInt(4.W)))
  val active = EventTrace.collection(new Instruction)
  body(a, s, active)
}

/** A child module that builds a query on its own input, for a parent to use. */
class Chooser(active: EventTrace.Collection[Instruction]) extends Module {
  val pc = IO(Input(UInt(8.W)))
  val chosen = active.where(_.pc === pc).only
  val matching = active.where(_.pc === pc).size
}

/** Passes only if each design fails to elaborate with its expected error. */
object Rejects extends App {
  EventTrace.enable()
  /** A case's design: a [[Case]] running `body`, built only when the case elaborates it. */
  private def design(body: (UInt, SInt, EventTrace.Collection[Instruction]) => Unit): () => RawModule =
    () => new Case(body)

  val cases = Seq[(String, () => RawModule, String)](
    ("effect on another object", design { (_, _, active) =>
      val a = active.head; val b = active.last
      a.event("r_other") { active.remove(b) }
    }, "remove acts on an object that is not the subject of the event \"instruction.r_other\""),
    ("field of another object", design { (_, _, active) =>
      val a = active.head; val b = active.last
      a.event("r_other_field") { b.stage := Stage.Decode }
    }, "instruction.stage := acts on an object that is not the subject"),
    ("effect in an event without a subject", design { (_, _, active) =>
      val a = active.head
      EventTrace.event("r_bare") { active.remove(a) }
    }, "which has no subject and so no effects"),
    ("end in a create block", design { (a, _, active) =>
      EventTrace.create(new Instruction, event = "r_flash") { i => i.pc := a; i.odd := a(0); i.complete() }
    }, "no event both creates and ends its subject"),
    ("end twice", design { (_, _, active) =>
      val a = active.head
      a.event("r_twice") { active.remove(a); a.complete(); a.abort() }
    }, "ends the subject a second time"),
    ("blocked twice", design { (_, _, active) =>
      val a = active.head
      a.event("r_block_twice") { a.blocked(); a.blocked() }
    }, "says a second time that the subject is blocked"),
    ("blocked by and aborted by in one event", design { (_, _, active) =>
      val a = active.head; val b = active.last
      a.event("r_two_bys") { active.remove(a); a.blocked(by = b); a.abort(by = b) }
    }, "instruction.abort()'s by repeats a field of the same event"),
    ("blocked on another object", design { (_, _, active) =>
      val a = active.head; val b = active.last
      a.event("r_block_other") { b.blocked() }
    }, "instruction.blocked() acts on an object that is not the subject"),
    ("namesakes giving by different roles", design { (_, _, active) =>
      val a = active.head; val b = active.last
      a.event("r_role") { a.blocked(by = b) }
      a.event("r_role") { "by" := b }
    }, "gives field by no role, but the site with the same name"),
    ("namesakes assigning and capturing one field", design { (_, _, active) =>
      val a = active.head
      a.event("r_assigns") { a.stage := Stage.Execute }
      a.event("r_assigns") { "stage" := Stage.Decode }
    }, "sites sharing an event name must agree on whether a field assigns the subject's field"),
    ("two parents", design { (_, _, _) =>
      EventTrace.create(new TwoParents, event = "r_two_parents") { t => t.a := Absent; t.b := Absent }
    }, "object type two_parents declares parents a, b; a type has at most one"),
    ("const field after creation", design { (a, _, active) =>
      val i = active.head
      i.event("r_const") { i.pc := a }
    }, "assigns a const field outside its object's create block"),
    ("effect under a nested when", design { (a, _, active) =>
      val i = active.head
      i.event("r_nested") { when (a(0)) { active.remove(i) } }
    }, "is under a `when` nested inside the event"),
    ("nested iter", design { (_, _, active) =>
      active.iter { _ => active.iter { j => j.event("r_inner") {} } }
    }, "iter is nested inside another iter block"),
    ("other event in an iter block", design { (a, _, active) =>
      active.iter { _ => EventTrace.event("r_aside") { "a" := a } }
    }, "inside an iter block, which may hold only events on its member"),
    ("iter member after its block", design { (_, _, active) =>
      var leaked: Instruction = null
      active.iter { i => leaked = i }
      leaked.event("r_leak") {}
    }, "uses an iter member after its iter block closed"),
    ("where member outside its predicate", design { (_, _, active) =>
      var leaked: Instruction = null
      active.where { i => leaked = i; i.pc === 0.U }
      leaked.event("r_member") {}
    }, "uses the member of a where or orderBy outside its predicate"),
    ("unbound handle", design { (_, _, _) =>
      (new Instruction).event("r_unbound") {}
    }, "uses an object that no create block or query produced"),
    ("create handle in a query", design { (a, _, active) =>
      EventTrace.create(new Instruction, event = "r_young") { i =>
        i.pc := a; i.odd := a(0)
        "older" := active.where(_.id < i.id).last
      }
    }, "refers to a create block's subject"),
    ("nested query", design { (_, _, active) =>
      active.where(i => i.pc === active.where(j => j.pc === i.pc).only.pc)
    }, "refers to the member of another query"),
    ("query value from another module", design { (a, _, active) =>
      val child = Module(new Chooser(active))
      child.pc := a
      child.chosen.event("r_far") {}
    }, "uses a query comparing with a hardware value from another module"),
    ("SInt compared with a UInt field", design { (_, s, active) =>
      active.where(_.pc === s)
    }, "compares an SInt value with a UInt<8> field"),
    ("ids of different types", design { (_, _, active) =>
      val tokens = EventTrace.collection(new Token)
      active.where(_.id > tokens.head.id)
    }, "compares an ID of type instruction with an ID of type token"),
    ("negative position", design { (_, _, active) =>
      active.at(-1)
    }, "at(-1) needs a position of at least 0"),
    ("orderBy on another handle", design { (_, _, active) =>
      val a = active.head
      active.orderBy(_ => a.pc)
    }, "orderBy ranks by a field or the id of the member"),
    ("size compared with Scala's ==", design { (_, _, active) =>
      if (active.size == 1) active.head.event("r_eq") {}
    }, "compare it with === inside EventTrace.test"),
    ("negative size", design { (_, _, active) =>
      EventTrace.test(active.size > -1) {}
    }, "compares a view's size with -1; a size is at least 0"),
    ("test in an event block", design { (_, _, active) =>
      val a = active.head
      a.event("r_test_inside") { EventTrace.test(active.size === 1) {} }
    }, "EventTrace.test is inside an event block"),
    ("otherwise in an event block", design { (_, _, active) =>
      val a = active.head
      val t = EventTrace.test(active.size === 1) {}
      a.event("r_otherwise_inside") { t.otherwise {} }
    }, "otherwise is inside an event block"),
    ("test in an iter block", design { (_, _, active) =>
      active.iter { i => EventTrace.test(active.size === 1) { i.event("r_test_iter") {} } }
    }, "EventTrace.test is inside an iter block"),
    ("test value from another module", design { (a, _, active) =>
      val child = Module(new Chooser(active))
      child.pc := a
      EventTrace.test(child.matching === 1) { EventTrace.event("r_far_test") {} }
    }, "uses a query comparing with a hardware value from another module"),
    ("namesakes disagreeing on how they end", design { (_, _, active) =>
      val a = active.head; val b = active.last
      a.event("r_end") { active.remove(a); a.complete() }
      b.event("r_end") { active.remove(b); b.abort() }
    }, "disagree on creating, completing, or aborting their subject"),
    ("ID field after creation", design { (_, _, active) =>
      val r = EventTrace.collection(new Request).head
      r.event("r_late") { r.insn := active.head }
    }, "request.insn := assigns a const field outside its object's create block"),
    ("ID field left Absent", design { (_, _, _) =>
      EventTrace.create(new Request, event = "r_no_insn") { r => r.insn := Absent }
    }, "does not initialize const field(s) insn; Absent does not count"),
    ("ID of another type", design { (_, _, _) =>
      val other = EventTrace.collection(new Request).head
      EventTrace.create(new Request, event = "r_wrong") { r => r.insn := other.id }
    }, "assigns the ID of an object of type request to a field holding IDs of type instruction")
  )

  val outside =
    try { EventTrace.collection(new Instruction); None }
    catch { case e: IllegalArgumentException => Some(e.getMessage) }
  val outsideOk = outside.exists(_.contains("is declared outside a module"))
  println(s"${if (outsideOk) "PASS" else "FAIL"}: collection outside a module rejected: $outside")

  val failures = cases.filterNot { case (label, gen, expected) =>
    val error =
      try { ChiselStage.emitCHIRRTL(gen()); None }
      catch { case e: Throwable => Some(e) }
    val messages = error.toSeq.flatMap { e =>
      Iterator.iterate[Throwable](e)(_.getCause).takeWhile(_ != null).flatMap(t => Option(t.getMessage)).toSeq
    }
    messages.find(_.contains(expected)) match {
      case Some(message) => println(s"PASS: $label rejected: $message"); true
      case None          => println(s"FAIL: $label: expected an error containing '$expected', got $error"); false
    }
  }
  if (failures.nonEmpty || !outsideOk)
    throw new RuntimeException(s"${failures.length + (if (outsideOk) 0 else 1)} rejection case(s) failed")
}
