//! `#[object]` on a model's struct: reads the object's name, its ID, and its fields (those the struct holds, marked
//! `#[field]` or `#[parent(T)]`, and the trace-only `extra_fields`), strips the markers from the struct, gives it a
//! hidden accessor for each held field, and defines the hidden `macro_rules!` that hands the fields to `#[events]`.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Error, Expr, Fields, Ident, ItemStruct, LitInt, LitStr, Path, Result, Token, Type, parenthesized};

/// A field declared in `extra_fields(name: Type, ...)`.
struct Extra {
    name: Ident,
    ty: Type,
}

impl Parse for Extra {
    /// Reads `name: Type`.
    fn parse(input: ParseStream) -> Result<Self> {
        let name = input.parse()?;
        input.parse::<Token![:]>()?;
        Ok(Extra {
            name,
            ty: input.parse()?,
        })
    }
}

/// The attribute's arguments: the object type's name, how to get its ID if no field is `#[id]`, and its extra fields.
struct Args {
    name: LitStr,
    id: Option<Expr>,
    extra: Vec<Extra>,
}

/// Reads `name = "..."`, `id = Self::method`, and `extra_fields(...)`.
fn parse_args(attr: TokenStream, item: &ItemStruct) -> Result<Args> {
    let (mut name, mut id, mut extra) = (None, None, Vec::new());
    let parser = syn::meta::parser(|meta| {
        if meta.path.is_ident("name") {
            name = Some(meta.value()?.parse::<LitStr>()?);
        } else if meta.path.is_ident("id") {
            id = Some(meta.value()?.parse::<Expr>()?);
        } else if meta.path.is_ident("extra_fields") {
            let content;
            parenthesized!(content in meta.input);
            extra.extend(Punctuated::<Extra, Token![,]>::parse_terminated(&content)?);
        } else {
            return Err(meta.error("use name = \"...\", id = Self::method, or extra_fields(name: Type, ...)"));
        }
        Ok(())
    });
    syn::parse::Parser::parse2(parser, attr)?;
    let name =
        name.ok_or_else(|| Error::new_spanned(&item.ident, "name the object type: #[object(name = \"...\")]"))?;
    Ok(Args { name, id, extra })
}

/// What kind of field the struct holds.
enum Held {
    /// `#[field]`: recorded as itself.
    Field,
    /// `#[parent(T)]`: an ID, recorded as an `Id<T>` with the parent role.
    Parent(Path),
}

/// Expands `#[object]` on `item`, with the macro's arguments `attr`.
pub fn expand(attr: TokenStream, mut item: ItemStruct) -> Result<TokenStream> {
    let args = parse_args(attr, &item)?;
    if !item.generics.params.is_empty() {
        return Err(Error::new_spanned(&item.generics, "an object type has no generics"));
    }
    let Fields::Named(fields) = &mut item.fields else {
        return Err(Error::new_spanned(&item.ident, "an object type needs named fields"));
    };
    let ident = item.ident.clone();
    let mut id_field = None;
    let mut handshake = Vec::new();
    let mut accessors = Vec::new();
    for f in fields.named.iter_mut() {
        let name = f.ident.clone().expect("named fields");
        let (mut is_id, mut held, mut width) = (false, None, None::<LitInt>);
        let mut kept = Vec::new();
        for attr in f.attrs.drain(..) {
            let path = attr.path();
            if path.is_ident("id") {
                is_id = true;
            } else if path.is_ident("field") {
                held = Some(Held::Field);
            } else if path.is_ident("parent") {
                held = Some(Held::Parent(attr.parse_args::<Path>()?));
            } else if path.is_ident("width") {
                width = Some(attr.parse_args()?);
            } else {
                kept.push(attr);
            }
        }
        f.attrs = kept;
        let ty = &f.ty;
        if is_id {
            if held.is_some() || id_field.is_some() || args.id.is_some() {
                return Err(Error::new_spanned(
                    &name,
                    "an object has one ID: one #[id] field, or id = Self::method",
                ));
            }
            id_field = Some((name.clone(), ty.clone()));
            continue;
        }
        let Some(held) = held else {
            if let Some(w) = width {
                return Err(Error::new_spanned(w, "#[width(n)] belongs on a #[field]"));
            }
            continue;
        };
        crate::check_field_name(&name)?;
        let accessor = format_ident!("__et_{}", name);
        let (kind, event_ty, ty_expr, body) = match held {
            Held::Field => {
                let ty_expr = match &width {
                    Some(w) => quote_spanned! { w.span() =>
                        ::eventtrace_rs::__private::with_width(<#ty as ::eventtrace_rs::Value>::TY, #w)
                    },
                    None => quote_spanned! { ty.span() => <#ty as ::eventtrace_rs::Value>::TY },
                };
                (
                    quote!(held),
                    quote!(#ty),
                    ty_expr,
                    quote!(::core::clone::Clone::clone(&self.#name)),
                )
            }
            Held::Parent(parent) => {
                if width.is_some() {
                    return Err(Error::new_spanned(&name, "a parent is an ID, which has no width"));
                }
                let event_ty = quote!(::eventtrace_rs::Id<#parent>);
                let ty_expr = quote!(<#event_ty as ::eventtrace_rs::Value>::TY);
                (
                    quote!(parent),
                    event_ty,
                    ty_expr,
                    quote!(::eventtrace_rs::Id::new(::core::convert::From::from(self.#name))),
                )
            }
        };
        accessors.push(quote! {
            #[doc(hidden)]
            pub fn #accessor(&self) -> #event_ty {
                #body
            }
        });
        handshake.push(quote!(#kind #name: #event_ty = { #ty_expr }));
    }
    for extra in &args.extra {
        let (name, ty) = (&extra.name, &extra.ty);
        crate::check_field_name(name)?;
        let ty_expr = quote_spanned! { ty.span() => <#ty as ::eventtrace_rs::Value>::TY };
        handshake.push(quote!(extra #name: #ty = { #ty_expr }));
    }
    // The ID's width: the bits of the #[id] field's type, at most 64, or 64 for an ID a method returns as a u64.
    let (id_body, id_width) = match (&id_field, &args.id) {
        (Some((field, ty)), None) => (
            quote_spanned! { field.span() => ::core::convert::From::from(self.#field) },
            quote!(::eventtrace_rs::__private::id_width(::core::mem::size_of::<#ty>())),
        ),
        (None, Some(method)) => (quote!((#method)(self)), quote!(64)),
        _ => {
            return Err(Error::new_spanned(
                &ident,
                "mark the field holding the object's ID #[id], or give id = Self::method",
            ));
        }
    };

    let name = &args.name;
    let macro_name = format_ident!("__eventtrace_object_{}", ident);
    Ok(quote! {
        #item

        impl ::eventtrace_rs::ObjectType for #ident {
            const NAME: &'static str = #name;
        }

        impl #ident {
            /// The object's ID, as the trace records it.
            #[doc(hidden)]
            pub fn __et_id(&self) -> u64 {
                #id_body
            }

            /// The width of the object's IDs, in bits, which an ID given to the plain handle must fit.
            #[doc(hidden)]
            pub const __ET_ID_WIDTH: u32 = #id_width;

            #(#accessors)*
        }

        #[doc(hidden)]
        macro_rules! #macro_name {
            ($($rest:tt)*) => {
                ::eventtrace_rs::__events! { name = #name, fields = [#(#handshake),*], $($rest)* }
            };
        }

        #[doc(hidden)]
        #[allow(unused_imports)]
        pub(crate) use #macro_name;
    })
}
