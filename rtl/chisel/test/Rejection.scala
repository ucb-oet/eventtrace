/* Runs the designs that each directory's Rejects lists, which must each fail with their own error. */
package eventtrace.tests

import chisel3.RawModule
import circt.stage.ChiselStage

object Rejection {

  /** Elaborates each case's design, which must fail with an error containing the case's text, during elaboration or
    * when Chisel builds the generated files at its end.
    */
  def check(cases: Seq[(String, () => RawModule, String)]): Unit = {
    val failures = cases.count { case (label, design, expected) =>
      !rejected(label, expected)(ChiselStage.emitCHIRRTL(design()))
    }
    if (failures > 0) throw new RuntimeException(s"$failures rejection case(s) failed")
  }

  /** Whether `body` fails with an error, or a cause of one, containing `expected`. */
  def rejected(label: String, expected: String)(body: => Any): Boolean = {
    val error = try { body; None } catch { case e: Throwable => Some(e) }
    val messages = error.toSeq.flatMap { e =>
      Iterator.iterate[Throwable](e)(_.getCause).takeWhile(_ != null).flatMap(t => Option(t.getMessage)).toSeq
    }
    messages.find(_.contains(expected)) match {
      case Some(message) => println(s"PASS: $label rejected: $message"); true
      case None          => println(s"FAIL: $label: expected an error containing '$expected', got $error"); false
    }
  }
}
