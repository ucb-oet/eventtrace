//! `#[derive(Enum)]`, which makes a fieldless enum a field type, named in the manifest by its Rust name or by
//! `#[enum_name = "..."]`.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Error, Expr, ExprLit, Fields, Lit, Meta, Result};

/// Implements `Enum` and `Value` for a fieldless enum, its variants' values from their discriminants.
pub fn expand_enum(input: DeriveInput) -> Result<TokenStream> {
    let Data::Enum(data) = &input.data else {
        return Err(Error::new_spanned(&input.ident, "#[derive(Enum)] is for an enum"));
    };
    if !input.generics.params.is_empty() {
        return Err(Error::new_spanned(&input.generics, "a traced enum has no generics"));
    }
    let name = &input.ident;
    let mut label = name.to_string();
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("enum_name")) {
        match &attr.meta {
            Meta::NameValue(nv) => match &nv.value {
                Expr::Lit(ExprLit { lit: Lit::Str(s), .. }) => label = s.value(),
                other => {
                    return Err(Error::new_spanned(
                        other,
                        "give the name as a string: #[enum_name = \"...\"]",
                    ));
                }
            },
            _ => return Err(Error::new_spanned(attr, "give the name as #[enum_name = \"...\"]")),
        }
    }
    let mut variants = Vec::new();
    for v in &data.variants {
        if !matches!(v.fields, Fields::Unit) {
            return Err(Error::new_spanned(v, "a traced enum's variants hold no fields"));
        }
        variants.push(&v.ident);
    }
    let labels = variants.iter().map(|v| v.to_string());
    Ok(quote! {
        impl ::eventtrace_rs::Enum for #name {
            const DECL: &'static ::eventtrace_rs::__private::EnumDecl = {
                const VARIANTS: &[(&str, u64)] = &[#((#labels, #name::#variants as u64)),*];
                &::eventtrace_rs::__private::EnumDecl {
                    name: #label,
                    variants: VARIANTS,
                    width: ::eventtrace_rs::__private::enum_width(VARIANTS),
                }
            };

            fn value(&self) -> u64 {
                match self {
                    #(#name::#variants => #name::#variants as u64),*
                }
            }
        }

        impl ::eventtrace_rs::Value for #name {
            const TY: ::eventtrace_rs::__private::Ty =
                ::eventtrace_rs::__private::Ty::Enum(<#name as ::eventtrace_rs::Enum>::DECL);

            fn encode(&self, _: u32) -> Option<u64> {
                Some(::eventtrace_rs::Enum::value(self))
            }
        }
    })
}
