//! `#[events]`: reads an events trait, checks it against its object's fields, which `#[object]` hands over through its
//! hidden `macro_rules!`, and replaces it with a handle of the trait's name, whose methods record the events with
//! every field passed, its declaration for the manifest, and, for an object type, `et()` on the object, whose methods
//! read the fields the object holds and take the rest.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{
    Attribute, Error, Expr, FnArg, GenericArgument, Ident, ItemTrait, LitInt, LitStr, Pat, Path, PathArguments, Result,
    Token, TraitItem, Type, braced, bracketed,
};

/// How an object holds one of its fields.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldKind {
    /// `#[field]`: the struct holds it, and `et()` reads it.
    Held,
    /// `#[parent(T)]`: the struct holds its parent's ID, and `et()` reads it.
    Parent,
    /// In `extra_fields`: trace-only, so events take it or set it by a constant.
    Extra,
}

/// One of the object's fields, as `#[object]` hands it over.
struct ObjField {
    kind: FieldKind,
    name: Ident,
    /// The type an event's parameter of this name has.
    ty: Type,
    /// The expression of its `Ty`.
    ty_expr: TokenStream,
}

impl Parse for ObjField {
    /// Reads `held|parent|extra name: Type = { ty_expr }`.
    fn parse(input: ParseStream) -> Result<Self> {
        let kind: Ident = input.parse()?;
        let kind = match kind.to_string().as_str() {
            "held" => FieldKind::Held,
            "parent" => FieldKind::Parent,
            "extra" => FieldKind::Extra,
            _ => return Err(Error::new_spanned(kind, "unknown field kind")),
        };
        let name = input.parse()?;
        input.parse::<Token![:]>()?;
        let ty = input.parse()?;
        input.parse::<Token![=]>()?;
        let content;
        braced!(content in input);
        Ok(ObjField {
            kind,
            name,
            ty,
            ty_expr: content.parse()?,
        })
    }
}

/// What `__events` receives: the object type's name and fields, the struct's path, and the events trait.
struct ObjectInput {
    name: LitStr,
    fields: Vec<ObjField>,
    object: Path,
    item: ItemTrait,
}

impl Parse for ObjectInput {
    /// Reads `name = "...", fields = [...], object = Path, item = { trait }`.
    fn parse(input: ParseStream) -> Result<Self> {
        let keyword = |input: ParseStream, word: &str| -> Result<()> {
            let found: Ident = input.parse()?;
            if found != word {
                return Err(Error::new_spanned(found, format!("expected {word}")));
            }
            input.parse::<Token![=]>()?;
            Ok(())
        };
        keyword(input, "name")?;
        let name = input.parse()?;
        input.parse::<Token![,]>()?;
        keyword(input, "fields")?;
        let content;
        bracketed!(content in input);
        let fields = content
            .parse_terminated(ObjField::parse, Token![,])?
            .into_iter()
            .collect();
        input.parse::<Token![,]>()?;
        keyword(input, "object")?;
        let object = input.parse()?;
        input.parse::<Token![,]>()?;
        keyword(input, "item")?;
        let content;
        braced!(content in input);
        Ok(ObjectInput {
            name,
            fields,
            object,
            item: content.parse()?,
        })
    }
}

/// The object an events trait belongs to.
struct Object {
    name: LitStr,
    fields: Vec<ObjField>,
    path: Path,
}

/// A role a parameter's attribute gives it.
#[derive(Clone, Copy)]
enum Role {
    /// `#[blocked_by]`.
    BlockedBy,
    /// `#[aborted_by]`.
    AbortedBy,
}

/// A field parameter of an event method.
struct Param {
    name: Ident,
    /// The type as written, with `Option` if optional.
    ty: Type,
    /// The value's type, without `Option`.
    inner: Type,
    optional: bool,
    role: Option<Role>,
    counter: bool,
    width: Option<LitInt>,
}

/// What an event does to its subject's life.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lifecycle {
    /// `#[event(create)]`.
    Create,
    /// `#[event(complete)]`.
    Complete,
    /// `#[event(abort)]`.
    Abort,
}

/// An event method of the trait.
struct Event {
    name: Ident,
    docs: Vec<Attribute>,
    lifecycle: Option<Lifecycle>,
    blocks: bool,
    /// Fields the event sets to a constant in `#[event(...)]`.
    constants: Vec<(Ident, Expr)>,
    params: Vec<Param>,
}

/// One field of an event, as the trace carries it.
struct EventField<'a> {
    name: &'a Ident,
    /// The expression of its `Ty`.
    ty: TokenStream,
    /// Whether the event may leave it absent: its parameter is an `Option`.
    optional: bool,
    role: TokenStream,
}

/// Expands `#[events(...)]` on `item`: for an object type, hands the trait to the object's hidden macro, which calls
/// `__events` with its fields; for `name = "..."`, expands it as events without a subject.
pub fn attribute(attr: TokenStream, item: ItemTrait) -> Result<TokenStream> {
    let mut source = None;
    if let Ok(path) = syn::parse2::<Path>(attr.clone()) {
        let Some(last) = path.segments.last() else {
            return Err(Error::new_spanned(&path, "name the #[object] type"));
        };
        let mut handshake = path.clone();
        handshake.segments.last_mut().expect("checked").ident = format_ident!("__eventtrace_object_{}", last.ident);
        return Ok(quote! { #handshake! { object = #path, item = { #item } } });
    }
    let parser = syn::meta::parser(|meta| {
        if meta.path.is_ident("name") {
            source = Some(meta.value()?.parse::<LitStr>()?);
            Ok(())
        } else {
            Err(meta.error("use #[events(ObjectType)], or #[events(name = \"...\")] for events without a subject"))
        }
    });
    syn::parse::Parser::parse2(parser, attr)?;
    let name = source
        .ok_or_else(|| Error::new_spanned(&item.ident, "use #[events(ObjectType)] or #[events(name = \"...\")]"))?;
    expand(None, item, name)
}

/// Expands `__events`, which an object's hidden macro calls with its fields and the events trait.
pub fn from_object(input: TokenStream) -> Result<TokenStream> {
    let input: ObjectInput = syn::parse2(input)?;
    let object = Object {
        name: input.name.clone(),
        fields: input.fields,
        path: input.object,
    };
    expand(Some(object), input.item, input.name)
}

/// Expands an events trait, of the object `object` or, without one, of a source without a subject named `name`.
fn expand(object: Option<Object>, item: ItemTrait, name: LitStr) -> Result<TokenStream> {
    let events = parse_events(&item)?;
    let fields: &[ObjField] = object.as_ref().map_or(&[], |o| &o.fields);
    for event in &events {
        check_event(event, object.as_ref())?;
    }
    let handle = &item.ident;
    let vis = &item.vis;
    let docs: Vec<&Attribute> = item.attrs.iter().filter(|a| a.path().is_ident("doc")).collect();
    let methods = events
        .iter()
        .enumerate()
        .map(|(i, e)| method(i, e, fields, object.as_ref().map(|o| &o.path)));
    let declaration = declaration(&name, object.as_ref(), &events);
    let checks = checks(&events, fields);
    let object_layer = match &object {
        Some(o) => object_layer(o, &events, &item),
        None => TokenStream::new(),
    };
    Ok(quote! {
        #(#docs)*
        #[derive(Clone, Default)]
        #vis struct #handle(::eventtrace_rs::__private::Handle);

        impl #handle {
            /// A handle that records nothing, for a run that does not trace.
            pub fn off() -> Self {
                #handle(::eventtrace_rs::__private::Handle::default())
            }

            /// The handle of the writer enabled on this thread, at these events' sites in their one scope; one that
            /// records nothing when no writer is enabled.
            pub fn enabled() -> Self {
                #handle(::eventtrace_rs::__private::enabled::<#handle>(None))
            }

            /// As `enabled`, at these events' sites in `scope`, for events registered under several scopes.
            pub fn enabled_in(scope: &str) -> Self {
                #handle(::eventtrace_rs::__private::enabled::<#handle>(Some(scope)))
            }

            #(#methods)*
        }

        impl ::eventtrace_rs::__private::Declared for #handle {
            const DECLARATION: &'static ::eventtrace_rs::__private::Declaration = #declaration;

            fn bind(handle: ::eventtrace_rs::__private::Handle) -> Self {
                #handle(handle)
            }
        }

        #object_layer
        #checks
    })
}

/// The trait's event methods, with their signatures read: `&self, cycle: u64`, then the fields.
fn parse_events(t: &ItemTrait) -> Result<Vec<Event>> {
    let mut events = Vec::new();
    for item in &t.items {
        let TraitItem::Fn(f) = item else {
            return Err(Error::new_spanned(item, "an events trait holds only event methods"));
        };
        if f.default.is_some() {
            return Err(Error::new_spanned(&f.sig.ident, "an event method has no body"));
        }
        let mut event = Event {
            name: f.sig.ident.clone(),
            docs: f.attrs.iter().filter(|a| a.path().is_ident("doc")).cloned().collect(),
            lifecycle: None,
            blocks: false,
            constants: Vec::new(),
            params: Vec::new(),
        };
        let mut marked = false;
        for attr in &f.attrs {
            if attr.path().is_ident("doc") {
                continue;
            }
            if !attr.path().is_ident("event") {
                return Err(Error::new_spanned(
                    attr,
                    "mark an event method #[event] or #[event(...)]",
                ));
            }
            marked = true;
            if matches!(attr.meta, syn::Meta::Path(_)) {
                continue;
            }
            attr.parse_nested_meta(|meta| {
                let one = |l| {
                    if event.lifecycle.is_some() {
                        Err(meta.error("give an event one lifecycle"))
                    } else {
                        Ok(Some(l))
                    }
                };
                if meta.path.is_ident("create") {
                    event.lifecycle = one(Lifecycle::Create)?;
                } else if meta.path.is_ident("complete") {
                    event.lifecycle = one(Lifecycle::Complete)?;
                } else if meta.path.is_ident("abort") {
                    event.lifecycle = one(Lifecycle::Abort)?;
                } else if meta.path.is_ident("blocks") {
                    event.blocks = true;
                } else if let Some(field) = meta.path.get_ident() {
                    event.constants.push((field.clone(), meta.value()?.parse::<Expr>()?));
                } else {
                    return Err(meta.error("use create, complete, abort, blocks, or field = value"));
                }
                Ok(())
            })?;
        }
        if !marked {
            return Err(Error::new_spanned(&f.sig.ident, "mark an event method #[event]"));
        }
        let mut inputs = f.sig.inputs.iter();
        let receiver =
            matches!(inputs.next(), Some(FnArg::Receiver(r)) if r.reference.is_some() && r.mutability.is_none());
        let cycle = matches!(inputs.next(), Some(FnArg::Typed(p))
            if matches!(&*p.pat, Pat::Ident(i) if i.ident == "cycle") && quote!(#p).to_string().ends_with(": u64"));
        if !receiver || !cycle {
            return Err(Error::new_spanned(
                &f.sig,
                "an event method starts with (&self, cycle: u64, ...)",
            ));
        }
        for input in inputs {
            let FnArg::Typed(p) = input else {
                unreachable!("only the first input is a receiver")
            };
            let Pat::Ident(name) = &*p.pat else {
                return Err(Error::new_spanned(&p.pat, "name each field parameter"));
            };
            let (mut role, mut counter, mut width) = (None, false, None);
            for attr in &p.attrs {
                if attr.path().is_ident("blocked_by") {
                    role = Some(Role::BlockedBy);
                } else if attr.path().is_ident("aborted_by") {
                    role = Some(Role::AbortedBy);
                } else if attr.path().is_ident("counter") {
                    counter = true;
                } else if attr.path().is_ident("width") {
                    width = Some(attr.parse_args::<LitInt>()?);
                } else {
                    return Err(Error::new_spanned(
                        attr,
                        "unknown marker: use #[blocked_by], #[aborted_by], #[counter], or #[width(n)]",
                    ));
                }
            }
            let inner = optional_inner(&p.ty);
            event.params.push(Param {
                name: name.ident.clone(),
                ty: (*p.ty).clone(),
                optional: inner.is_some(),
                inner: inner.unwrap_or(&p.ty).clone(),
                role,
                counter,
                width,
            });
        }
        events.push(event);
    }
    Ok(events)
}

/// The type inside `Option<T>`, if `ty` is one.
fn optional_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(p) = ty else { return None };
    let last = p.path.segments.last()?;
    if last.ident != "Option" {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    match args.args.first() {
        Some(GenericArgument::Type(inner)) if args.args.len() == 1 => Some(inner),
        _ => None,
    }
}

/// Checks an event: lifecycles and blocking on an object's events, counters on a source's, fields named once, the
/// object's fields taken without markers of their own, constants setting extra fields, a create event recording the
/// parent, and at most 64 optional fields. Type agreement with the object's fields is checked by the generated code.
fn check_event(event: &Event, object: Option<&Object>) -> Result<()> {
    if object.is_none() && event.lifecycle.is_some() {
        return Err(Error::new_spanned(
            &event.name,
            "an event without a subject has no lifecycle",
        ));
    }
    if object.is_none() && event.blocks {
        return Err(Error::new_spanned(
            &event.name,
            "an event without a subject begins no wait, so it cannot block",
        ));
    }
    let counters: Vec<&Param> = event.params.iter().filter(|p| p.counter).collect();
    if object.is_some() && !counters.is_empty() {
        return Err(Error::new_spanned(
            &counters[0].name,
            "a counter has no subject: declare it in #[events(name = \"...\")]",
        ));
    }
    if counters.len() > 1 {
        return Err(Error::new_spanned(
            &counters[1].name,
            "a counter event has one #[counter] field",
        ));
    }
    if counters.first().is_some_and(|p| p.optional) {
        return Err(Error::new_spanned(
            &counters[0].name,
            "a counter's value cannot be optional",
        ));
    }
    if event.params.iter().filter(|p| p.optional).count() > 64 {
        return Err(Error::new_spanned(
            &event.name,
            "an event has at most 64 optional fields",
        ));
    }
    let fields: &[ObjField] = object.map_or(&[], |o| &o.fields);
    for p in &event.params {
        if event.params.iter().filter(|q| q.name == p.name).count() > 1
            || event.constants.iter().any(|(n, _)| *n == p.name)
        {
            return Err(Error::new_spanned(&p.name, "a field appears once"));
        }
        if fields.iter().any(|f| f.name == p.name) && (p.width.is_some() || p.role.is_some() || p.counter) {
            return Err(Error::new_spanned(
                &p.name,
                "an object's field takes its type from the object: no markers here",
            ));
        }
    }
    for (name, _) in &event.constants {
        match fields.iter().find(|f| f.name == *name) {
            Some(f) if f.kind == FieldKind::Extra => {}
            Some(_) => {
                return Err(Error::new_spanned(
                    name,
                    "a field the object holds is read from it, not set by a constant",
                ));
            }
            None => {
                return Err(Error::new_spanned(
                    name,
                    "a constant in #[event(...)] sets one of the object's extra_fields",
                ));
            }
        }
    }
    if event.lifecycle == Some(Lifecycle::Create)
        && let Some(parent) = fields.iter().find(|f| f.kind == FieldKind::Parent)
        && !event.params.iter().any(|p| p.name == parent.name)
    {
        return Err(Error::new_spanned(
            &event.name,
            format!("the create event records the parent: add {}", parent.name),
        ));
    }
    Ok(())
}

/// The expression of a parameter's `Ty`, from its type and its `#[width(n)]`.
fn ty_expr(ty: &Type, width: &Option<LitInt>) -> TokenStream {
    let base = quote_spanned! { ty.span() => <#ty as ::eventtrace_rs::Value>::TY };
    match width {
        Some(w) => quote_spanned! { w.span() => ::eventtrace_rs::__private::with_width(#base, #w) },
        None => base,
    }
}

/// An event's fields in the trace's order, by name: its parameters and its constants, each named after one of the
/// object's fields taking that field's type and role.
fn event_fields<'a>(event: &'a Event, fields: &'a [ObjField]) -> Vec<EventField<'a>> {
    let p = quote!(::eventtrace_rs::__private);
    let field = |name: &Ident| fields.iter().find(|f| f.name == *name);
    let role_of = |name: &Ident, role: Option<Role>| match (field(name).map(|f| f.kind), role) {
        (Some(FieldKind::Parent), _) => quote!(Some(#p::Role::Parent)),
        (_, Some(Role::BlockedBy)) => quote!(Some(#p::Role::BlockedBy)),
        (_, Some(Role::AbortedBy)) => quote!(Some(#p::Role::AbortedBy)),
        _ => quote!(None),
    };
    let mut all: Vec<EventField> = event
        .params
        .iter()
        .map(|param| EventField {
            name: &param.name,
            ty: field(&param.name).map_or_else(|| ty_expr(&param.inner, &param.width), |f| f.ty_expr.clone()),
            optional: param.optional,
            role: role_of(&param.name, param.role),
        })
        .chain(event.constants.iter().map(|(name, _)| {
            EventField {
                name,
                ty: field(name)
                    .expect("checked: a constant sets an extra field")
                    .ty_expr
                    .clone(),
                optional: false,
                role: quote!(None),
            }
        }))
        .collect();
    all.sort_by_key(|f| f.name.to_string());
    all
}

/// The `Declaration`, as a constant expression.
fn declaration(name: &LitStr, object: Option<&Object>, events: &[Event]) -> TokenStream {
    let p = quote!(::eventtrace_rs::__private);
    let fields: &[ObjField] = object.map_or(&[], |o| &o.fields);
    let object_fields = match object {
        Some(o) => {
            let entries = o.fields.iter().map(|f| {
                let (n, ty) = (f.name.to_string(), &f.ty_expr);
                let role = if f.kind == FieldKind::Parent {
                    quote!(Some(#p::Role::Parent))
                } else {
                    quote!(None)
                };
                quote! { #p::FieldDecl { name: #n, ty: #ty, role: #role, optional: false } }
            });
            quote!(Some(&[#(#entries),*]))
        }
        None => quote!(None),
    };
    let events = events.iter().map(|e| {
        let n = e.name.to_string();
        let lifecycle = match e.lifecycle {
            None => quote!(None),
            Some(Lifecycle::Create) => quote!(Some(#p::Lifecycle::Create)),
            Some(Lifecycle::Complete) => quote!(Some(#p::Lifecycle::Complete)),
            Some(Lifecycle::Abort) => quote!(Some(#p::Lifecycle::Abort)),
        };
        let blocks = e.blocks;
        let entries = event_fields(e, fields).into_iter().map(|f| {
            let (n, ty, optional, role) = (f.name.to_string(), f.ty, f.optional, f.role);
            quote! { #p::FieldDecl { name: #n, ty: #ty, role: #role, optional: #optional } }
        });
        let counter = match e.params.iter().find(|p| p.counter) {
            Some(value) => {
                let v = value.name.to_string();
                let keys = e.params.iter().filter(|p| !p.counter).map(|p| p.name.to_string());
                quote!(Some((#v, &[#(#keys),*])))
            }
            None => quote!(None),
        };
        let source = quote_spanned! { e.name.span() => concat!(file!(), ":", line!()) };
        quote! {
            #p::EventDecl { name: #n, lifecycle: #lifecycle, blocks: #blocks, fields: &[#(#entries),*],
                counter: #counter, source: #source }
        }
    });
    quote! { &#p::Declaration { name: #name, object: #object_fields, events: &[#(#events),*] } }
}

/// The handle's method recording `event`, the trait's `index`-th: the cycle, the subject's ID for an object, the struct
/// at `subject`, which must fit its IDs' width, and every field.
fn method(index: usize, event: &Event, fields: &[ObjField], subject: Option<&Path>) -> TokenStream {
    let has_subject = subject.is_some();
    let name = &event.name;
    let docs = &event.docs;
    let index = index as u32;
    let params = event.params.iter().map(|p| {
        let (n, ty) = (&p.name, &p.ty);
        quote!(#n: #ty)
    });
    let id_param = if has_subject {
        quote!(id: u64,)
    } else {
        TokenStream::new()
    };
    let subject = match subject {
        Some(path) => quote!(record.subject(id, <#path>::__ET_ID_WIDTH);),
        None => TokenStream::new(),
    };
    let constants = event.constants.iter().map(|(n, value)| {
        let ty = &fields
            .iter()
            .find(|f| f.name == *n)
            .expect("checked: a constant sets an extra field")
            .ty;
        quote!(let #n: #ty = #value;)
    });
    let all = event_fields(event, fields);
    let optional: Vec<&EventField> = all.iter().filter(|f| f.optional).collect();
    let absent = if optional.is_empty() {
        TokenStream::new()
    } else {
        let bits = optional.iter().enumerate().map(|(j, f)| {
            let n = f.name;
            quote!((u64::from(#n.is_none()) << #j))
        });
        quote!(record.absent(0 #(| #bits)*);)
    };
    let values = all.iter().map(|f| {
        let (n, ty) = (f.name, &f.ty);
        let label = n.to_string();
        let width = quote!(const { ::eventtrace_rs::__private::width(#ty) });
        if f.optional {
            quote!(if let Some(value) = &#n { record.field(value, #width, #label); })
        } else {
            quote!(record.field(&#n, #width, #label);)
        }
    });
    quote! {
        #(#docs)*
        #[inline]
        pub fn #name(&self, cycle: u64, #id_param #(#params),*) {
            let Some(mut record) = self.0.record(#index, cycle) else { return };
            #subject
            #(#constants)*
            #absent
            #(#values)*
            record.finish();
        }
    }
}

/// Compile-time checks of what the types decide: a parameter named after an object's field has the field's type, a
/// role names an object, and a counter's value is a number.
fn checks(events: &[Event], fields: &[ObjField]) -> TokenStream {
    let p = quote!(::eventtrace_rs::__private);
    let mut out = Vec::new();
    for e in events {
        for param in &e.params {
            if let Some(f) = fields.iter().find(|f| f.name == param.name) {
                let (given, declared) = (&param.ty, &f.ty);
                out.push(quote_spanned! { given.span() =>
                    const _: () = {
                        #[allow(dead_code)]
                        fn same_type_as_the_objects_field(value: #given) -> #declared {
                            value
                        }
                    };
                });
                continue;
            }
            let ty = ty_expr(&param.inner, &param.width);
            if param.role.is_some() {
                out.push(quote_spanned! { param.ty.span() =>
                    const _: () = assert!(#p::is_id(#ty), "a role names an object: give the field an Id type");
                });
            }
            if param.counter {
                out.push(quote_spanned! { param.ty.span() =>
                    const _: () = assert!(#p::is_number(#ty), "a counter's value is a number");
                });
            }
        }
    }
    quote!(#(#out)*)
}

/// The object layer: `<Trait>Bound`, the object paired with the enabled writer's handle, whose methods read the fields
/// the object holds and take the rest, and `et()` and `et_in(scope)` on the object.
fn object_layer(object: &Object, events: &[Event], item: &ItemTrait) -> TokenStream {
    let handle = &item.ident;
    let vis = &item.vis;
    let bound = format_ident!("{}Bound", handle);
    let path = &object.path;
    let held = |name: &Ident| {
        object
            .fields
            .iter()
            .any(|f| f.name == *name && f.kind != FieldKind::Extra)
    };
    let methods = events.iter().map(|e| {
        let (n, docs) = (&e.name, &e.docs);
        let own = e.params.iter().filter(|p| !held(&p.name)).map(|p| {
            let (n, ty) = (&p.name, &p.ty);
            quote!(#n: #ty)
        });
        let args = e.params.iter().map(|p| {
            let n = &p.name;
            if held(n) {
                // The call is spanned to the parameter, so that a type that disagrees with the field is reported
                // there; `self` keeps the macro's own span, which resolves it.
                let accessor = format_ident!("__et_{}", n);
                let call = quote_spanned! { p.ty.span() => .#accessor() };
                quote!(self.subject #call)
            } else {
                quote!(#n)
            }
        });
        quote! {
            #(#docs)*
            #[inline]
            pub fn #n(&self, cycle: u64, #(#own),*) {
                self.events.#n(cycle, self.subject.__et_id(), #(#args),*);
            }
        }
    });
    let doc = format!(
        "An object paired with the writer enabled on this thread, as `et()` returns it: its methods record {}'s \
         events, reading the fields the object holds and taking the rest, and do nothing when no writer is enabled.",
        object.name.value()
    );
    quote! {
        #[doc = #doc]
        #vis struct #bound<'a> {
            events: #handle,
            subject: &'a #path,
        }

        impl<'a> #bound<'a> {
            #(#methods)*
        }

        impl #path {
            /// This object, paired with the EventTrace writer enabled on this thread, to record its events.
            pub fn et(&self) -> #bound<'_> {
                #bound { events: #handle::enabled(), subject: self }
            }

            /// As `et`, at the events' sites in `scope`, for events registered under several scopes.
            pub fn et_in(&self, scope: &str) -> #bound<'_> {
                #bound { events: #handle::enabled_in(scope), subject: self }
            }
        }
    }
}
