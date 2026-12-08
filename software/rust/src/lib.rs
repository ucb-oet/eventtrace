//! The Rust producer, `eventtrace-rs`: records a Rust model's events as an EventTrace trace and manifest, the same
//! formats as the RTL implementations and the Python producer write (see `docs/software/rust.md`).
//!
//! A model marks its own struct `#[object]` to make it an object type, with its ID and the fields it holds, and
//! declares the type's events in a trait beside it marked `#[events(Type)]`; events without a subject go in a trait
//! marked `#[events(name = "...")]`. The macro turns the trait into a handle of its name, whose methods record the
//! events with every field passed, and gives the object `obj.et().<event>(cycle, ...)`, which reads the fields the
//! object holds and records through the writer that `Writer::enable` turned on for the thread.
//!
//! The writer follows the timing rules every software producer shares, in `docs/software/producers.md`.

mod decl;
mod manifest;
mod writer;

use std::fmt;
use std::marker::PhantomData;

#[doc(hidden)]
pub use eventtrace_rs_macros::__events;
pub use eventtrace_rs_macros::{Enum, events, object};
pub use writer::{Builder, OpenError, Writer};

/// The ID of an object of type `T`, an `#[object]` struct: a field that names another object, such as the instruction
/// a stalled one waits on.
pub struct Id<T: ?Sized> {
    /// The object's ID, as the model chose it.
    pub id: u64,
    ty: PhantomData<fn() -> T>,
}

impl<T: ?Sized> Id<T> {
    /// Names the object with ID `id`.
    pub const fn new(id: u64) -> Self {
        Id { id, ty: PhantomData }
    }
}

impl<T: ?Sized> From<u64> for Id<T> {
    /// Names the object with ID `id`.
    fn from(id: u64) -> Self {
        Id::new(id)
    }
}

impl<T: ?Sized> Clone for Id<T> {
    /// Copies the ID.
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ?Sized> Copy for Id<T> {}

impl<T: ?Sized> PartialEq for Id<T> {
    /// Whether both name the same object.
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl<T: ?Sized> Eq for Id<T> {}

impl<T: ?Sized> fmt::Debug for Id<T> {
    /// Writes the ID as `Id(42)`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Id({})", self.id)
    }
}

/// An object type's name, which `#[object]` implements for the struct, so that `Id<T>` can name the type.
pub trait ObjectType {
    /// The object type's name in the manifest.
    const NAME: &'static str;
}

/// A traced enum: `#[derive(Enum)]` on a fieldless enum. The manifest names it by its Rust name, with its variants'
/// names and values; its width is that of its largest value.
pub trait Enum {
    /// The enum's declaration.
    const DECL: &'static decl::EnumDecl;
    /// This variant's value.
    fn value(&self) -> u64;
}

/// A type that a field can have, and how the trace carries a value of it: `bool`, the unsigned and signed integers,
/// a traced enum, or an `Id`. Implemented here and by `#[derive(Enum)]`.
pub trait Value {
    /// The field's type and its full width.
    const TY: decl::Ty;
    /// The value as the trace carries it, or `None` if it does not fit `width` bits: an unsigned value as itself, a
    /// signed one ZigZag-encoded, a `bool` as 0 or 1, an enum as its value, and an `Id` as the object's ID.
    fn encode(&self, width: u32) -> Option<u64>;
}

impl Value for bool {
    const TY: decl::Ty = decl::Ty::Bool;
    /// 0 or 1.
    fn encode(&self, _: u32) -> Option<u64> {
        Some(u64::from(*self))
    }
}

/// Implements `Value` for unsigned integer types, each with its own width.
macro_rules! unsigned {
    ($($t:ty),*) => {$(
        impl Value for $t {
            const TY: decl::Ty = decl::Ty::UInt(<$t>::BITS);
            /// The value itself, if it fits `width` bits.
            fn encode(&self, width: u32) -> Option<u64> {
                let v = u64::from(*self);
                (width >= 64 || v >> width == 0).then_some(v)
            }
        }
    )*};
}

unsigned!(u8, u16, u32, u64);

/// Implements `Value` for signed integer types, each with its own width.
macro_rules! signed {
    ($($t:ty),*) => {$(
        impl Value for $t {
            const TY: decl::Ty = decl::Ty::SInt(<$t>::BITS);
            /// The value ZigZag-encoded, if it fits `width` bits as two's complement.
            fn encode(&self, width: u32) -> Option<u64> {
                let v = i64::from(*self);
                let fits = width >= 64 || (-(1i64 << (width - 1))..(1i64 << (width - 1))).contains(&v);
                fits.then_some(((v << 1) ^ (v >> 63)) as u64)
            }
        }
    )*};
}

signed!(i8, i16, i32, i64);

impl<T: ObjectType + ?Sized> Value for Id<T> {
    const TY: decl::Ty = decl::Ty::Id(T::NAME);
    /// The object's ID.
    fn encode(&self, _: u32) -> Option<u64> {
        Some(self.id)
    }
}

/// What the macros' generated code uses. Not part of the API: it may change in any release.
#[doc(hidden)]
pub mod __private {
    pub use crate::decl::*;
    pub use crate::writer::{Declared, Handle, Record, enabled};
}
