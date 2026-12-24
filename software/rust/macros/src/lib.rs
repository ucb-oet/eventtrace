//! The macros of `eventtrace-rs`: `#[object]` makes a model's own struct an object type, `#[events]` declares the
//! events of an object type or of a source without a subject, and `#[derive(Enum)]` makes an enum a field type.
//! Models use them through `eventtrace-rs`, which re-exports them; `docs/software/rust.md` documents them.
//!
//! `#[object]` cannot see the events, nor `#[events]` the object's fields, since each macro sees only its own item. So
//! `#[object]` also defines a hidden `macro_rules!` that hands its fields to `#[events]`, through `__events`, and the
//! fields and events are checked against each other at compile time.

use proc_macro::TokenStream;
use syn::{DeriveInput, ItemStruct, ItemTrait, parse_macro_input};

mod derive;
mod events;
mod object;

/// The names every record already has, which no field of an event or an object type may take.
const RESERVED_FIELD_NAMES: [&str; 4] = ["cycle", "event_id", "site_id", "subject"];

/// Fails for a field named with a reserved name.
fn check_field_name(name: &syn::Ident) -> syn::Result<()> {
    if RESERVED_FIELD_NAMES.iter().any(|r| name == r) {
        return Err(syn::Error::new_spanned(
            name,
            format!("{name} is a reserved name: every record already has {}", RESERVED_FIELD_NAMES.join(", ")),
        ));
    }
    Ok(())
}

/// Makes the model's struct an object type: `#[object(name = "uop")]`. Its ID is the field marked `#[id]`, or what
/// `id = Self::method` returns. Its fields marked `#[field]` or `#[parent(Type)]` are the object's, which events read
/// from it, and `#[width(n)]` narrows one; unmarked fields are the model's own. Trace-only fields, which the struct
/// does not hold, are declared in the attribute, `extra_fields(stage: Stage)`, and events take them or set them by a
/// constant. The struct is otherwise unchanged.
#[proc_macro_attribute]
pub fn object(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as ItemStruct);
    object::expand(attr.into(), item)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Declares events: `#[events(Uop)]` on a trait beside the `#[object]` struct `Uop` declares its events, and
/// `#[events(name = "Registers")]` declares events without a subject. Replaces the trait with a handle of its name,
/// which records the events, and gives the object `et()` and `et_in(scope)`.
#[proc_macro_attribute]
pub fn events(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as ItemTrait);
    events::attribute(attr.into(), item)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// What `#[object]`'s hidden `macro_rules!` calls with the object's fields and the events trait. Not for models.
#[doc(hidden)]
#[proc_macro]
pub fn __events(input: TokenStream) -> TokenStream {
    events::from_object(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// `#[derive(Enum)]` on a fieldless enum makes it a field type: the manifest names it by its Rust name, or by
/// `#[enum_name = "..."]`, with its variants' names and values.
#[proc_macro_derive(Enum, attributes(enum_name))]
pub fn derive_enum(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    derive::expand_enum(input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
