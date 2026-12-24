/* What elaboration records of each site: its fields' types and sources, its payload layout and handler plan, and
 * the schema its event shows consumers, from which the manifest and the generated C++ are written. */
package eventtrace

import chisel3.experimental.BaseModule

/** A field's type as consumers see it; `enumDef` is set for a `ChiselEnum` field, and `idOf` names the object type
  * of a captured object ID.
  */
private[eventtrace] case class FieldType(
  width:   Int,
  signed:  Boolean,
  isBool:  Boolean,
  enumDef: Option[EnumDef],
  idOf:    Option[String] = None) {

  /** The manifest's name for the field's kind: `Id`, `Enum`, `Bool`, `SInt`, or `UInt`. */
  def kind: String =
    if (idOf.isDefined) "Id" else if (enumDef.isDefined) "Enum" else if (isBool) "Bool" else if (signed) "SInt" else "UInt"

  /** What sites sharing an event name must agree on: an enum field's enum, not merely its width. */
  def typeName: String =
    idOf.map(t => s"Id<$t>").orElse(enumDef.map(_.name)).getOrElse(if (isBool) "Bool" else s"$kind<$width>")
}

/** Field types built from a name rather than from a Chisel type. */
private[eventtrace] object FieldType {

  /** The ID of an object of type `objectType`, which the runtime counts in 64 bits. */
  def id(objectType: String): FieldType = FieldType(64, signed = false, isBool = false, None, Some(objectType))
}

/** Where a field's value comes from when a record is decoded. */
private[eventtrace] sealed trait FieldSource

/** Carried in the payload, starting at this bit. */
private[eventtrace] case class Packed(offset: Int) extends FieldSource

/** Captured from a literal, so never transmitted; the decoder supplies it. */
private[eventtrace] case class Constant(value: BigInt) extends FieldSource

/** Left `Absent` at this site, so left out of its records. */
private[eventtrace] case object Omitted extends FieldSource

/** The ID of the object `handle` resolves to, which the runtime supplies. */
private[eventtrace] case class Reference(handle: ObjectType) extends FieldSource

/** One field of a site. An event-local field left `Absent` has no type until [[EventSchema.resolve]] takes it from
  * a site sharing its event name. `role` is set for the `by` field of `abort` or `blocked`. `assigns` is set for a
  * field that assigns the subject's field of its name, even to `Absent`.
  */
private[eventtrace] case class FieldLayout(
  name:    String,
  tpe:     Option[FieldType],
  source:  FieldSource,
  role:    Option[FieldRole] = None,
  assigns: Boolean = false) {

  /** The field's type; an internal error for an event-local field that [[EventSchema.resolve]] has not typed yet. */
  private def resolved: FieldType = tpe.getOrElse(throw new IllegalStateException(s"field $name has no type yet"))

  /** The type's width in bits. */
  def width: Int = resolved.width

  /** Whether the field is an `SInt`. */
  def signed: Boolean = resolved.signed

  /** The field's enum, for a `ChiselEnum` field. */
  def enumDef: Option[EnumDef] = resolved.enumDef

  /** The type's name as diagnostics and comments show it, or `Absent` while the field has no type. */
  def typeName: String = tpe.map(_.typeName).getOrElse("Absent")
}

/** One emission site, as recorded at elaboration, in the module instance that declared it. Its sink carries
  * `payloadWords` 32-bit words.
  *
  * @param written   the event name as written at the site, such as `arrive`
  * @param subject   the subject's object type, such as `packet`, for an event with a subject
  * @param lifecycle `create` for a create event, `complete` or `abort` for one that ends its subject
  * @param blocks    whether the site finds its subject blocked
  * @param plan      how the runtime handles the site's records, for an event with a subject, a captured ID, or a test
  */
private[eventtrace] case class SiteLayout(
  id:           Int,
  written:      String,
  subject:      Option[String],
  lifecycle:    Option[String],
  blocks:       Boolean,
  location:     String,
  fields:       Seq[FieldLayout],
  payloadWords: Int,
  module:       BaseModule,
  plan:         Option[SitePlan]) {

  /** The event's name as consumers see it: `packet.arrive` for an event with a subject, else as written. */
  def name: String = SiteLayout.qualifiedName(subject, written)

  /** The declaring module's Chisel instance path, such as `ChipTop.tile.dcache`; valid once elaboration has finished,
    * when every parent has named its children.
    */
  def instance: String = module.pathName
}

/** What a site's handler does besides decoding its fields: test the views that gate it, resolve handles, then apply
  * effects to the subject.
  *
  * @param subject  the subject, if any: a create block's new object, a chosen object, or each member of a view
  * @param handles  every handle the site resolves, the subject among them, in construction order, so that each
  *                 comes after the handles its query refers to
  * @param operands the hardware values its queries compare with, and the bit where each starts in the payload
  * @param assigned the subject's fields this site assigns a value, which are also record fields
  * @param effects  membership changes and destruction, in the order written
  * @param guards   the tests the site's records must pass, outermost first
  */
private[eventtrace] case class SitePlan(
  subject:  Option[HandlePlan],
  handles:  Seq[HandlePlan],
  operands: Seq[(Operand.Hardware, Int)],
  assigned: Seq[ObjectField],
  effects:  Seq[Effect],
  guards:   Seq[Guard])

/** One handle a site resolves, as bound when the site was elaborated. */
private[eventtrace] case class HandlePlan(handle: ObjectType, binding: Binding) {

  /** The handle's object type, which names its struct in the generated C++. */
  def typeName: String = handle.typeName
}

/** How sites name their events. */
private[eventtrace] object SiteLayout {

  /** An event's name as consumers see it: `packet.arrive` for the event `arrive` on a `packet`, else `written`. */
  def qualifiedName(subject: Option[String], written: String): String = subject.fold(written)(s => s"$s.$written")
}

/** The format consumers see for one event name, whichever site emitted it: its fields, sorted by name, which of them
  * some site leaves `Absent`, the role some site gives a field, and which fields some site assigns to the subject.
  */
private[eventtrace] case class EventSchema(
  name:      String,
  written:   String,
  subject:   Option[String],
  lifecycle: Option[String],
  fields:    Seq[FieldLayout],
  optional:  Set[String],
  roles:     Map[String, FieldRole],
  assigns:   Set[String],
  sites:     Seq[SiteLayout])

/** Builds the event schemas of one elaboration from its sites. */
private[eventtrace] object EventSchema {

  /** Gives each event-local field left `Absent` the type its namesake sites declare. Sites sharing a name were
    * checked at elaboration to agree on every type they declare, but a site that elaborated earlier may lack one.
    *
    * @return the sites with every field typed, or the fields that no site gives a type, with their sites' locations
    */
  def resolve(sites: Seq[SiteLayout]): Either[Seq[String], Seq[SiteLayout]] = {
    val types = sites.groupBy(_.name).map { case (name, group) =>
      name -> group.flatMap(_.fields).collect { case FieldLayout(field, Some(t), _, _, _) => field -> t }.toMap
    }
    val untyped = sites.groupBy(_.name).toSeq.sortBy(_._1).flatMap { case (name, group) =>
      group.flatMap(_.fields.map(_.name)).distinct.filterNot(types(name).contains).map { field =>
        s"""field "$field" of event "$name" is Absent at every site (${group.map(_.location).mkString(", ")}), so it has no type"""
      }
    }
    if (untyped.nonEmpty) Left(untyped)
    else Right(sites.map(s => s.copy(fields = s.fields.map(f => f.copy(tpe = Some(types(s.name)(f.name)))))))
  }

  /** Builds each event's schema from sites whose fields all have types. */
  def fromSites(sites: Seq[SiteLayout]): Seq[EventSchema] =
    sites.groupBy(_.name).toSeq.sortBy(_._1).map { case (name, group) =>
      val first = group.minBy(_.id)
      val optional = group.flatMap(_.fields).collect { case FieldLayout(field, _, Omitted, _, _) => field }.toSet
      val roles = group.flatMap(_.fields).collect { case FieldLayout(field, _, _, Some(role), _) => field -> role }.toMap
      val assigns = group.flatMap(_.fields).collect { case FieldLayout(field, _, _, _, true) => field }.toSet
      EventSchema(name, first.written, first.subject, first.lifecycle, first.fields.sortBy(_.name), optional, roles,
        assigns, group.sortBy(_.id))
    }
}
