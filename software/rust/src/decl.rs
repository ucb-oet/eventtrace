//! Declarations as constants: what `#[object]`, `#[events]`, and `#[derive(Enum)]` generate, and what the writer
//! builds the manifest from. Models do not write these themselves.

/// A field's type in the trace, with its width in bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    /// One bit.
    Bool,
    /// An unsigned integer of this many bits, 1 to 64.
    UInt(u32),
    /// A signed integer of this many bits, 1 to 64, ZigZag-encoded in the trace.
    SInt(u32),
    /// A traced enum.
    Enum(&'static EnumDecl),
    /// The ID of an object of the named type.
    Id(&'static str),
}

/// A traced enum: its name in the manifest, its variants' names and values, and the width of its largest value.
#[derive(Debug, PartialEq, Eq)]
pub struct EnumDecl {
    pub name: &'static str,
    pub variants: &'static [(&'static str, u64)],
    pub width: u32,
}

/// What an `Id` field means beyond its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// An object field naming the object this one came from.
    Parent,
    /// An event field naming what its subject waits on.
    BlockedBy,
    /// An event field naming what aborted its subject.
    AbortedBy,
}

/// What an event does to its subject's life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    /// Creates the subject.
    Create,
    /// Ends the subject, having done its work.
    Complete,
    /// Ends the subject before it finished its work.
    Abort,
}

/// A field of an object type or of an event. A software producer's object fields have no properties, so none is
/// declared.
#[derive(Debug, PartialEq, Eq)]
pub struct FieldDecl {
    pub name: &'static str,
    pub ty: Ty,
    pub role: Option<Role>,
    /// Whether an event may leave the field absent.
    pub optional: bool,
}

/// An event: its name without the subject's, what it does to its subject, its fields in the trace's order (by
/// name), its counter if it is one, and where it is declared.
#[derive(Debug, PartialEq, Eq)]
pub struct EventDecl {
    pub name: &'static str,
    pub lifecycle: Option<Lifecycle>,
    /// Whether its site finds the subject blocked.
    pub blocks: bool,
    pub fields: &'static [FieldDecl],
    /// A counter's value field and its key fields, in declaration order.
    pub counter: Option<(&'static str, &'static [&'static str])>,
    /// The method's file and line.
    pub source: &'static str,
}

/// An events trait's declaration: its object type's name and fields, or a subjectless source's name, and its events in
/// declaration order, which gives their sites' order.
#[derive(Debug, PartialEq, Eq)]
pub struct Declaration {
    pub name: &'static str,
    /// An object type's fields, without its ID, in declaration order; `None` for a source without a subject.
    pub object: Option<&'static [FieldDecl]>,
    pub events: &'static [EventDecl],
}

/// The width of a field of type `ty`, in bits; an ID's is 64.
pub const fn width(ty: Ty) -> u32 {
    match ty {
        Ty::Bool => 1,
        Ty::UInt(w) | Ty::SInt(w) => w,
        Ty::Enum(e) => e.width,
        Ty::Id(_) => 64,
    }
}

/// The width of an object's IDs whose `#[id]` field takes `bytes` bytes: its bits, at most 64.
pub const fn id_width(bytes: usize) -> u32 {
    if bytes == 0 || bytes >= 8 { 64 } else { bytes as u32 * 8 }
}

/// `ty` narrowed to `width` bits by `#[width(n)]`. Fails to compile for a field that is not an integer, or a width
/// outside 1 and the type's own.
pub const fn with_width(ty: Ty, width: u32) -> Ty {
    match ty {
        Ty::UInt(native) if width >= 1 && width <= native => Ty::UInt(width),
        Ty::SInt(native) if width >= 1 && width <= native => Ty::SInt(width),
        _ => panic!("#[width(n)] needs an integer field, and n from 1 to its type's width"),
    }
}

/// The width of an enum with these variants: that of its largest value, and at least 1.
pub const fn enum_width(variants: &[(&str, u64)]) -> u32 {
    let mut max = 0u64;
    let mut i = 0;
    while i < variants.len() {
        if variants[i].1 > max {
            max = variants[i].1;
        }
        i += 1;
    }
    if max == 0 { 1 } else { 64 - max.leading_zeros() }
}

/// Whether `ty` names an object, as a role needs. Used in compile-time checks.
pub const fn is_id(ty: Ty) -> bool {
    matches!(ty, Ty::Id(_))
}

/// Whether `ty` is a number, as a counter's value needs. Used in compile-time checks.
pub const fn is_number(ty: Ty) -> bool {
    matches!(ty, Ty::UInt(_) | Ty::SInt(_))
}

/// Whether `ty` is unsigned, as an object's ID needs. Used in compile-time checks.
pub const fn is_unsigned(ty: Ty) -> bool {
    matches!(ty, Ty::UInt(_))
}
