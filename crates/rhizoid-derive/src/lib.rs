//! `#[derive(Root)]` for **rhizoid-io**.
//!
//! Use it through `rhizoid_io` (feature `derive`, on by default), which
//! re-exports it next to the trait of the same name:
//!
//! ```ignore
//! use rhizoid_io::{Root, objects::Named};
//!
//! #[derive(Root)]
//! #[root(class = "UserEvent", version = 3, rename_all = "root")]
//! struct UserEvent {
//!     #[root(base)]
//!     named: Named,
//!     run: i32,                       // int fRun
//!     p: [f64; 4],                    // double fP[4]
//!     n: i32,                         // int fN
//!     #[root(count = n)]
//!     pt: Vec<f32>,                   // float* fPt; //[fN]
//!     tag: String,                    // TString fTag
//!     #[root(std_string)]
//!     label: String,                  // std::string fLabel
//!     hits: Vec<Hit>,                 // std::vector<Hit> fHits
//! }
//!
//! #[derive(Root)]
//! struct Hit {
//!     id: i32,
//!     e: [f32; 3],
//!     seed: Seed,
//! }
//!
//! #[derive(Root)]
//! enum Seed {                         // std::variant<float, std::string>
//!     Radius(f32),
//!     Label(String),
//! }
//! ```
//!
//! Generated code names the crate `rhizoid_io`; where it is renamed or
//! re-exported, add `#[root(crate = "path")]`.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{
    Data, DataEnum, DataStruct, DeriveInput, Expr, ExprLit, ExprPath, Fields, Ident, Lit, LitInt,
    LitStr, Type, parse_macro_input,
};

/// Collects every error of one expansion.
#[derive(Default)]
struct Errors(Vec<syn::Error>);

impl Errors {
    fn push(&mut self, span: Span, message: impl std::fmt::Display) {
        self.0.push(syn::Error::new(span, message));
    }

    fn finish(self) -> Result<(), TokenStream2> {
        let mut all = self.0.into_iter();
        match all.next() {
            None => Ok(()),
            Some(mut first) => {
                for e in all {
                    first.combine(e);
                }
                Err(first.to_compile_error())
            }
        }
    }
}

/// Consumes the `= value` of an unknown key, so that one mistake gives one
/// error.
fn skip_value(m: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<()> {
    if m.input.peek(syn::Token![=]) {
        let _: proc_macro2::TokenTree = m.value()?.parse()?;
    }
    Ok(())
}

/// `run` → `fRun`, `event_number` → `fEventNumber`.
fn root_name(ident: &str) -> String {
    let mut out = String::from("f");
    for part in ident
        .trim_start_matches("r#")
        .split('_')
        .filter(|p| !p.is_empty())
    {
        let mut chars = part.chars();
        if let Some(c) = chars.next() {
            out.extend(c.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

/// The crate path the generated code names: `rhizoid_io`, or `crate = …`.
fn crate_tokens(path: Option<&LitStr>) -> TokenStream2 {
    if let Some(p) = path {
        let path: syn::Path = p.parse().unwrap_or_else(|_| syn::parse_quote!(rhizoid_io));
        quote!(use #path as _rhizoid;)
    } else {
        quote!(
            use ::rhizoid_io as _rhizoid;
        )
    }
}

/// What a field of a struct is.
#[derive(Clone, PartialEq)]
enum Role {
    Base,
    Member,
    /// An `int` counting other fields, the first of them at this index.
    Counter(usize),
    /// A list counted under a name.
    Counted(String),
    StdString,
    Skip,
}

struct Field {
    ident: Ident,
    ty: Type,
    /// The on-disk name (of a base, `:_N`).
    name: String,
    aliases: Vec<String>,
    /// `Default` when what is read lacks it.
    default: bool,
    role: Role,
}

/// The attributes of a struct or an enum.
struct Container {
    vis: syn::Visibility,
    class: String,
    version: i16,
    rename_all: bool,
    krate: TokenStream2,
}

/// Derives [`Root`], for a struct with named fields or an enum whose
/// variants hold one value each.
///
/// A struct is a row of a tree or an `RNTuple`, a record inside another,
/// and a ROOT class; an enum is a `std::variant`.
///
/// Of a struct, `#[root(…)]`: `class = "Name"` (default: the struct's
/// name), `version = N` (1 to `0x3FFF`, default 1), `rename_all = "root"`
/// (`run` → `fRun`). Of both: `crate = "path"`.
///
/// Of a field, `#[root(…)]`: `rename = "fX"`; `alias = "fOld"` (read also
/// from that name; repeatable); `base` (a base class: `Object`, `Named`,
/// or another struct that derives `Root`; read from any depth of the
/// bases); `count = n` (a `Vec` counted by
/// the `i32` field `n`, or in a tree by a branch of that name: fields that
/// name the same one share it, and must have as many values); `std_string`
/// (in a class, a `std::string` rather than a `TString`); `default`
/// (`Default` when what is read does not have it: a branch, a field or a
/// member of other versions); `skip` (not stored; `Default` when read).
///
/// A field is read from the member of its name in the class, then in each
/// base in turn, its own members before its bases; the first found is read
/// (a derived class's member hides a base's, as in C++). It is written as a
/// member of the class: where the file or ROOT has that member in a base of
/// the class, writing is refused; model the base with `base`. A `base`
/// field is refused in turn where the file has the class with that base's
/// members as its own.
///
/// A type cannot hold itself (`Vec<Self>`, `Owned<Self>`): its fields would
/// nest without end, and the derive says so. Types that hold one another
/// in a cycle are refused by the compiler (E0275, "overflow evaluating the
/// requirement").
#[proc_macro_derive(Root, attributes(root))]
pub fn derive_root(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match root(&input) {
        Ok(t) | Err(t) => t.into(),
    }
}

fn root(input: &DeriveInput) -> Result<TokenStream2, TokenStream2> {
    let mut errors = Errors::default();
    if !input.generics.params.is_empty() {
        errors.push(
            input.generics.span(),
            "a type in a ROOT file cannot be generic: give each instantiation its own",
        );
    }
    let container = container(input, &mut errors);
    let types: Vec<&Type> = match &input.data {
        Data::Struct(data) => data.fields.iter().map(|f| &f.ty).collect(),
        Data::Enum(data) => data
            .variants
            .iter()
            .flat_map(|v| v.fields.iter().map(|f| &f.ty))
            .collect(),
        Data::Union(_) => Vec::new(),
    };
    for span in types.into_iter().filter_map(|ty| itself(ty, &input.ident)) {
        errors.push(
            span,
            "a type in a ROOT file cannot hold itself: its fields would nest without end",
        );
    }
    match &input.data {
        Data::Struct(data) => structure(&input.ident, data, &container, errors),
        Data::Enum(data) => variant(&input.ident, data, &container, errors),
        Data::Union(_) => {
            errors.push(
                input.ident.span(),
                "#[derive(Root)] needs a struct or an enum",
            );
            errors.finish()?;
            Err(TokenStream2::new())
        }
    }
}

/// Where a field's type names the type being derived (`Self`, or its
/// name as a path of one segment): its field type would be made without
/// end. `other::Node` and `Self::LEN` are other things; a type that holds
/// itself through another type is not seen.
fn itself(ty: &Type, me: &Ident) -> Option<Span> {
    use proc_macro2::TokenTree;
    fn walk(tokens: TokenStream2, me: &Ident) -> Option<Span> {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let colon =
            |t: Option<&TokenTree>| matches!(t, Some(TokenTree::Punct(p)) if p.as_char() == ':');
        tokens.iter().enumerate().find_map(|(at, t)| match t {
            TokenTree::Ident(i) if *i == *me || i == "Self" => {
                let before = at.checked_sub(1).and_then(|b| tokens.get(b));
                let after = tokens.get(at + 1);
                (!colon(before) && !colon(after)).then(|| i.span())
            }
            TokenTree::Group(g) => walk(g.stream(), me),
            _ => None,
        })
    }
    walk(quote!(#ty), me)
}

/// The name an attribute gives, which is not empty.
fn name(m: &syn::meta::ParseNestedMeta<'_>, errors: &mut Errors) -> syn::Result<String> {
    let lit: LitStr = m.value()?.parse()?;
    if lit.value().is_empty() {
        errors.push(lit.span(), "a name is not empty");
    }
    Ok(lit.value())
}

fn container(input: &DeriveInput, errors: &mut Errors) -> Container {
    let (mut class, mut version, mut rename_all, mut krate) =
        (input.ident.to_string(), 1_i64, false, None::<LitStr>);
    let is_enum = matches!(input.data, Data::Enum(_));
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("root")) {
        let parsed = attr.parse_nested_meta(|m| {
            if m.path.is_ident("crate") {
                krate = Some(m.value()?.parse()?);
            } else if is_enum {
                errors.push(m.path.span(), "unknown attribute: expected crate");
                skip_value(&m)?;
            } else if m.path.is_ident("class") {
                class = name(&m, errors)?;
            } else if m.path.is_ident("version") {
                let lit: LitInt = m.value()?.parse()?;
                version = lit.base10_parse()?;
                if !(1..=0x3FFF).contains(&version) {
                    errors.push(lit.span(), "a class version is 1 to 0x3FFF (16383)");
                }
            } else if m.path.is_ident("rename_all") {
                let lit: LitStr = m.value()?.parse()?;
                match lit.value().as_str() {
                    "root" => rename_all = true,
                    "none" => rename_all = false,
                    _ => errors.push(
                        lit.span(),
                        "rename_all is \"root\" (fCamelCase) or \"none\"",
                    ),
                }
            } else {
                errors.push(
                    m.path.span(),
                    "unknown attribute: expected class, version, rename_all or crate",
                );
                skip_value(&m)?;
            }
            Ok(())
        });
        if let Err(e) = parsed {
            errors.0.push(e);
        }
    }
    Container {
        vis: input.vis.clone(),
        class,
        version: i16::try_from(version).unwrap_or(1),
        rename_all,
        krate: crate_tokens(krate.as_ref()),
    }
}

/// The name a `count = …` gives: an identifier's, or a string's.
fn count_name(e: &Expr) -> Option<String> {
    match e {
        Expr::Path(ExprPath { path, .. }) => path.get_ident().map(ToString::to_string),
        Expr::Lit(ExprLit {
            lit: Lit::Str(s), ..
        }) => Some(s.value()),
        _ => None,
    }
}

/// The fields of a struct, with their attributes.
fn fields(named: &syn::FieldsNamed, container: &Container, errors: &mut Errors) -> Vec<Field> {
    let mut out: Vec<Field> = Vec::new();
    for f in &named.named {
        let Some(ident) = f.ident.clone() else {
            continue;
        };
        let plain = ident.to_string().trim_start_matches("r#").to_owned();
        let mut field = Field {
            name: if container.rename_all {
                root_name(&plain)
            } else {
                plain
            },
            ident,
            ty: f.ty.clone(),
            aliases: Vec::new(),
            default: false,
            role: Role::Member,
        };
        for attr in f.attrs.iter().filter(|a| a.path().is_ident("root")) {
            let parsed = attr.parse_nested_meta(|m| {
                if m.path.is_ident("base") {
                    field.role = Role::Base;
                } else if m.path.is_ident("rename") {
                    field.name = name(&m, errors)?;
                } else if m.path.is_ident("alias") {
                    field.aliases.push(name(&m, errors)?);
                } else if m.path.is_ident("count") {
                    let given: Expr = m.value()?.parse()?;
                    match count_name(&given) {
                        Some(name) => field.role = Role::Counted(name),
                        None => errors.push(given.span(), "`count` names a field or a branch"),
                    }
                } else if m.path.is_ident("std_string") {
                    field.role = Role::StdString;
                } else if m.path.is_ident("skip") {
                    field.role = Role::Skip;
                } else if m.path.is_ident("default") {
                    field.default = true;
                } else {
                    errors.push(
                        m.path.span(),
                        "unknown attribute: expected base, rename, alias, default, count, std_string or skip",
                    );
                    skip_value(&m)?;
                }
                Ok(())
            });
            if let Err(e) = parsed {
                errors.0.push(e);
            }
        }
        out.push(field);
    }
    out
}

/// Resolves what `count` names: an earlier field, which becomes a counter
/// and is counted under its name on disk, or else a name of its own.
fn resolve_counts(fields: &mut [Field], errors: &mut Errors) {
    for i in 0..fields.len() {
        let Role::Counted(given) = fields[i].role.clone() else {
            continue;
        };
        match fields.iter().position(|f| f.ident == given) {
            Some(j) if j < i && matches!(fields[j].role, Role::Member | Role::Counter(_)) => {
                if fields[j].role == Role::Member {
                    fields[j].role = Role::Counter(i);
                }
                fields[i].role = Role::Counted(fields[j].name.clone());
            }
            Some(_) => errors.push(
                fields[i].ident.span(),
                format!("`count = {given}` must name an earlier `i32` field"),
            ),
            None => {}
        }
    }
}

#[expect(clippy::too_many_lines, reason = "one generator, read top to bottom")]
fn structure(
    ident: &Ident,
    data: &DataStruct,
    container: &Container,
    mut errors: Errors,
) -> Result<TokenStream2, TokenStream2> {
    let Fields::Named(named) = &data.fields else {
        errors.push(ident.span(), "#[derive(Root)] needs named fields");
        errors.finish()?;
        return Err(TokenStream2::new());
    };
    let mut fields = fields(named, container, &mut errors);
    resolve_counts(&mut fields, &mut errors);
    for (i, f) in fields
        .iter_mut()
        .filter(|f| f.role == Role::Base)
        .enumerate()
    {
        f.name = format!(":_{i}");
    }
    let mut seen: Vec<&str> = Vec::new();
    for f in fields.iter().filter(|f| f.role != Role::Skip) {
        if seen.contains(&f.name.as_str()) {
            errors.push(
                f.ident.span(),
                format!("two fields are stored as `{}`", f.name),
            );
        }
        seen.push(&f.name);
    }
    if seen.is_empty() {
        errors.push(ident.span(), "a struct needs at least one stored field");
    }
    errors.finish()?;

    let Container {
        vis,
        class,
        version,
        krate,
        ..
    } = container;
    let builder = format_ident!("{ident}Builder");

    // The record type, the builder, the columns: one line a field.
    let (mut record, mut slots, mut pushes, mut sizes, mut takes) =
        (vec![], vec![], vec![], vec![], vec![]);
    let (mut counts, mut checks, mut lens) = (vec![], vec![], vec![]);
    // Objects: written and read member by member.
    let (mut to_dyn, mut from_dyn, mut missing) = (vec![], vec![], vec![]);
    // Columns read: an iterator a field, and a record of their items.
    let (mut reads, mut items) = (vec![], vec![]);
    // The bases' columns last: a member's field may read from them first.
    let mut base_reads = vec![];
    for (i, f) in fields.iter().enumerate() {
        let (fi, ty, name) = (&f.ident, &f.ty, &f.name);
        let slot = format_ident!("f{i}");
        if f.role == Role::Skip {
            let default = quote!(#fi: ::core::default::Default::default(),);
            from_dyn.push(default.clone());
            missing.push(default.clone());
            items.push(default);
            continue;
        }
        let stored_as: Vec<&str> = core::iter::once(name.as_str())
            .chain(f.aliases.iter().map(String::as_str))
            .collect();
        let element = quote!(<#ty as _p::Element>);
        // What is stored: a counter's number is the length of what it
        // counts, whatever the field says.
        let mut stored = quote!(&item.#fi);
        let mut value = quote!(#element::to_value(&self.#fi));
        match &f.role {
            Role::Base => record.push(quote!(.base(#element::field_type()))),
            Role::StdString => {
                record.push(quote!(.std_string(#name)));
                checks.push(quote!(let _: fn(&#ident) -> &::std::string::String = |s| &s.#fi;));
            }
            Role::Counter(of) => {
                record.push(quote!(.counter(#name)));
                checks.push(quote_spanned!(ty.span()=>
                    let _: fn(&#ident) -> &i32 = |s| &s.#fi;
                ));
                let counted = &fields[*of].ident;
                stored = quote!(&_p::counter(item.#counted.len()));
                value = quote!(_p::Element::to_value(&_p::counter(self.#counted.len())));
            }
            Role::Counted(count) => {
                record.push(quote!(.counted(#name, #element::field_type(), #count)));
                // A block, for a struct of several counted fields.
                checks.push(quote!({
                    fn counted<T>(_: &::std::vec::Vec<T>) {}
                    let _: fn(&#ident) = |s| counted(&s.#fi);
                }));
            }
            _ => record.push(quote!(.member(#name, #element::field_type()))),
        }
        if f.default || !f.aliases.is_empty() {
            let (aliases, default) = (&f.aliases, f.default);
            record.push(quote!(.also(&[#(#aliases),*], #default)));
        }
        // A counter that is no `i32` is reported by its check alone.
        let built = if matches!(f.role, Role::Counter(_)) {
            quote!(i32)
        } else {
            quote!(#ty)
        };
        slots.push(quote!(#slot: <#built as _p::Element>::Builder));
        pushes.push(quote!(_p::Builder::push(&mut self.#slot, #stored);));
        sizes.push(quote!(_p::Builder::bytes(&self.#slot)));
        takes.push(quote!((#name, _p::Builder::take(&mut self.#slot))));
        lens.push(quote!(_p::Builder::len(&self.#slot)));
        counts.push(quote!(out.push(_p::Element::count(&self.#fi));));
        if f.role == Role::Base {
            to_dyn.push(quote!(_p::push_base(&mut o, #value);));
            from_dyn.push(quote!(#fi: _p::base::<#ty>(object)?,));
        } else {
            to_dyn.push(quote!(_p::push_member(&mut o, #name, #value);));
            from_dyn.push(if f.default {
                quote_spanned!(ty.span()=> #fi: _p::member_or::<#ty>(
                    object, &[#(#stored_as),*], ::core::default::Default::default,
                )?,)
            } else {
                quote!(#fi: _p::member::<#ty>(object, &[#(#stored_as),*])?,)
            });
        }
        let read = if f.default {
            missing.push(quote!(#fi: ::core::default::Default::default(),));
            quote_spanned!(ty.span()=> let mut #slot = fields.take_or::<#ty>(
                &[#(#stored_as),*], ::core::default::Default::default,
            )?;)
        } else {
            missing.push(quote!(#fi: #element::missing(),));
            quote!(let mut #slot = fields.take::<#ty>(&[#(#stored_as),*])?;)
        };
        if f.role == Role::Base {
            base_reads.push(read);
        } else {
            reads.push(read);
        }
        items.push(quote!(#fi: match _p::Iterator::next(&mut #slot) {
            _p::Some(v) => v,
            _p::None => break,
        },));
    }
    let len = &lens[0];
    let bases = base_reads.len();
    let bounds = bounds(
        fields
            .iter()
            .filter(|f| f.role != Role::Skip)
            .map(|f| &f.ty),
    );

    Ok(quote! {
        #[doc(hidden)]
        #[allow(non_upper_case_globals, private_bounds, trivial_bounds, unused_attributes, unused_qualifications, clippy::all, clippy::pedantic)]
        const _: () = {
            #krate
            use _rhizoid::__private as _p;

            /// The columns of the fields.
            #[derive(Default)]
            #vis struct #builder where #bounds { #(#slots,)* }

            #[automatically_derived]
            impl _p::Builder for #builder where #bounds {
                type Item = #ident;
                fn push(&mut self, item: &#ident) {
                    #(#pushes)*
                }
                fn len(&self) -> usize {
                    #len
                }
                fn bytes(&self) -> usize {
                    0 #(+ #sizes)*
                }
                fn take(&mut self) -> _p::Column {
                    let len = #len;
                    _p::record_column(#class, len, _p::Vec::from([#(#takes),*]))
                }
            }

            #[automatically_derived]
            impl _p::Element for #ident where #bounds {
                type Builder = #builder;
                fn field_type() -> _p::FieldType {
                    _p::FieldType::Record(
                        _p::Record::new(#class).version(#version) #(#record)*
                    )
                }
                fn from_column(column: _p::Column) -> _rhizoid::Result<_p::Vec<Self>> {
                    let mut fields = match _p::records(column, #class)? {
                        _p::Records::Fields(fields) => fields,
                        _p::Records::Values(values) => {
                            let mut out = _p::Vec::with_capacity(values.len());
                            for value in &values {
                                out.push(<Self as _p::Element>::from_value(value)?);
                            }
                            return _p::Ok(out);
                        }
                    };
                    let len = fields.len();
                    let mut out = _p::Vec::with_capacity(len);
                    fields.bases(#bases);
                    #(#reads)*
                    #(#base_reads)*
                    while out.len() < len {
                        out.push(Self { #(#items)* });
                    }
                    _p::Ok(out)
                }
                fn to_value(&self) -> _p::Value {
                    _p::Value::Object(_p::Box::new(_p::ToDyn::to_dyn(self)))
                }
                fn from_value(value: &_p::Value) -> _rhizoid::Result<Self> {
                    _p::object_from(value, #class)
                }
                fn missing() -> Self {
                    Self { #(#missing)* }
                }
            }

            #[automatically_derived]
            impl _p::Row for #ident where #bounds {
                fn counts(&self, out: &mut _p::Vec<usize>) {
                    #(#counts)*
                }
            }

            #[automatically_derived]
            impl _p::Root for #ident where #bounds {}

            #[automatically_derived]
            impl _p::RootClass for #ident where #bounds {
                const CLASS_NAME: &'static str = #class;
            }

            #[automatically_derived]
            impl _p::ToDyn for #ident where #bounds {
                fn to_dyn(&self) -> _p::DynObject {
                    static DESCRIPTIONS: _p::OnceLock<_p::Descriptions> = _p::OnceLock::new();
                    #(#checks)*
                    let mut o = _p::object(#class, #version);
                    #(#to_dyn)*
                    _p::attach(&mut o, DESCRIPTIONS.get_or_init(_p::descriptions::<Self>));
                    o
                }
            }

            #[automatically_derived]
            impl _p::FromDyn for #ident where #bounds {
                fn from_dyn(object: &_p::DynObject) -> _rhizoid::Result<Self> {
                    _p::expect_class(object, #class)?;
                    _p::Ok(Self { #(#from_dyn)* })
                }
            }
        };
    })
}

/// The variants of an enum, and the type of the one value each holds.
fn alternatives<'a>(data: &'a DataEnum, errors: &mut Errors) -> Vec<(&'a Ident, &'a Type)> {
    let mut alternatives: Vec<_> = Vec::new();
    for v in &data.variants {
        match &v.fields {
            Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
                if let Some(field) = fields.unnamed.first() {
                    alternatives.push((&v.ident, &field.ty));
                }
            }
            _ => errors.push(
                v.span(),
                "a variant holds one value: write it as `Name(Type)`",
            ),
        }
    }
    alternatives
}

fn variant(
    ident: &Ident,
    data: &DataEnum,
    container: &Container,
    mut errors: Errors,
) -> Result<TokenStream2, TokenStream2> {
    if data.variants.is_empty() {
        errors.push(ident.span(), "an enum needs at least one variant");
    }
    let alternatives = alternatives(data, &mut errors);
    errors.finish()?;

    let Container { vis, krate, .. } = container;
    let builder = format_ident!("{ident}Builder");
    let (name, count) = (ident.to_string(), alternatives.len());
    let slots: Vec<Ident> = (0..count).map(|i| format_ident!("f{i}")).collect();
    let types: Vec<&Type> = alternatives.iter().map(|(_, ty)| *ty).collect();
    let variants: Vec<&Ident> = alternatives.iter().map(|(v, _)| *v).collect();
    let tags: Vec<u32> = (1..).take(count).collect();
    let bounds = bounds(types.iter().copied());
    let first = types[0];
    let first_variant = variants[0];
    Ok(quote! {
        #[doc(hidden)]
        #[allow(non_upper_case_globals, private_bounds, trivial_bounds, unused_qualifications, clippy::all, clippy::pedantic)]
        const _: () = {
            #krate
            use _rhizoid::__private as _p;

            /// Which variant each entry is, and a column for each.
            #[derive(Default)]
            #vis struct #builder where #bounds {
                tags: _p::Vec<u32>,
                #(#slots: <#types as _p::Element>::Builder,)*
            }

            #[automatically_derived]
            impl _p::Builder for #builder where #bounds {
                type Item = #ident;
                fn push(&mut self, item: &#ident) {
                    match item {
                        #(#ident::#variants(value) => {
                            self.tags.push(#tags);
                            _p::Builder::push(&mut self.#slots, value);
                        })*
                    }
                }
                fn len(&self) -> usize {
                    self.tags.len()
                }
                fn bytes(&self) -> usize {
                    12 * self.tags.len() #(+ _p::Builder::bytes(&self.#slots))*
                }
                fn take(&mut self) -> _p::Column {
                    _p::tags_column(
                        &mut self.tags,
                        _p::Vec::from([#(_p::Builder::take(&mut self.#slots)),*]),
                    )
                }
            }

            #[automatically_derived]
            impl _p::Element for #ident where #bounds {
                type Builder = #builder;
                fn field_type() -> _p::FieldType {
                    _p::FieldType::Variant(_p::Vec::from([
                        #(<#types as _p::Element>::field_type()),*
                    ]))
                }
                fn from_column(column: _p::Column) -> _rhizoid::Result<_p::Vec<Self>> {
                    let (tags, mut columns) = _p::variants(column, #name)?;
                    #(let mut #slots = _p::alternative::<#types>(
                        _p::Iterator::next(&mut columns),
                    )?;)*
                    let mut out = _p::Vec::with_capacity(tags.len());
                    for tag in tags {
                        let entry = match tag {
                            #(#tags => _p::Option::map(
                                _p::Iterator::next(&mut #slots),
                                Self::#variants,
                            ),)*
                            _ => _p::None,
                        };
                        match entry {
                            _p::Some(entry) => out.push(entry),
                            _p::None => return _p::Err(_p::no_variant(tag, #name, #count)),
                        }
                    }
                    _p::Ok(out)
                }
                fn to_value(&self) -> _p::Value {
                    match self {
                        #(Self::#variants(value) => _p::Element::to_value(value),)*
                    }
                }
                fn from_value(value: &_p::Value) -> _rhizoid::Result<Self> {
                    _p::Err(_p::not_a_variant(value, #name))
                }
                fn missing() -> Self {
                    Self::#first_variant(<#first as _p::Element>::missing())
                }
            }
        };
    })
}

/// What every field must be. A field that is not one is then an error where
/// it is declared, and only there.
fn bounds<'a>(types: impl Iterator<Item = &'a Type>) -> TokenStream2 {
    let mut out = TokenStream2::new();
    for ty in types {
        out.extend(quote_spanned!(ty.span()=> #ty: _p::Element,));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The expansion of `#[derive(Root)]` on `input`, as text, whether it
    /// is code or errors.
    fn expand(input: &DeriveInput) -> String {
        match root(input) {
            Ok(t) | Err(t) => t.to_string(),
        }
    }

    const HOLDS_ITSELF: &str = "cannot hold itself";

    #[test]
    fn a_type_that_holds_itself_is_refused() {
        // By its name, inside angle brackets (punctuation, not a group).
        let by_name = expand(&syn::parse_quote! { struct Node { next: Vec<Node> } });
        assert!(by_name.contains(HOLDS_ITSELF), "{by_name}");
        // As `Self`.
        let by_self = expand(&syn::parse_quote! { struct Node { next: Vec<Self> } });
        assert!(by_self.contains(HOLDS_ITSELF), "{by_self}");
        // Inside a group: the brackets of an array.
        let in_array = expand(&syn::parse_quote! { struct Node { next: [Node; 2] } });
        assert!(in_array.contains(HOLDS_ITSELF), "{in_array}");
    }

    #[test]
    fn paths_through_the_type_are_not_the_type_itself() {
        // `Self::LEN` after a `;`, and `other::Node`: other things.
        let constant = expand(&syn::parse_quote! { struct Node { x: [f32; Self::LEN] } });
        assert!(!constant.contains(HOLDS_ITSELF), "{constant}");
        let other = expand(&syn::parse_quote! { struct Node { x: Vec<other::Node> } });
        assert!(!other.contains(HOLDS_ITSELF), "{other}");
        // A type that holds nothing of itself.
        let plain = expand(&syn::parse_quote! { struct Node { x: Vec<f32> } });
        assert!(!plain.contains(HOLDS_ITSELF), "{plain}");
    }

    const NOT_EARLIER: &str = "must name an earlier `i32` field";

    #[test]
    fn count_names_an_earlier_member() {
        // A later field: refused, though it is a plain member.
        let later = expand(&syn::parse_quote! {
            struct S {
                #[root(count = n)]
                v: Vec<f32>,
                n: i32,
            }
        });
        assert!(later.contains(NOT_EARLIER), "{later}");
        // An earlier field that is not stored: refused, though it is earlier.
        let skipped = expand(&syn::parse_quote! {
            struct S {
                #[root(skip)]
                n: i32,
                #[root(count = n)]
                v: Vec<f32>,
            }
        });
        assert!(skipped.contains(NOT_EARLIER), "{skipped}");
        // An earlier member: its counter.
        let earlier = expand(&syn::parse_quote! {
            struct S {
                n: i32,
                #[root(count = n)]
                v: Vec<f32>,
            }
        });
        assert!(!earlier.contains(NOT_EARLIER), "{earlier}");
        assert!(earlier.contains("counter (\"n\")"), "{earlier}");
    }

    #[test]
    fn skipped_fields_are_not_bound_to_be_elements() {
        let out = expand(&syn::parse_quote! {
            struct S {
                x: f32,
                #[root(skip)]
                cache: Cache,
            }
        });
        assert!(out.contains("f32 : _p :: Element"), "{out}");
        assert!(!out.contains("Cache : _p :: Element"), "{out}");
    }

    #[test]
    fn a_variant_holds_one_value() {
        const ONE_VALUE: &str = "a variant holds one value";
        let two = expand(&syn::parse_quote! { enum E { A(f32, i32) } });
        assert!(two.contains(ONE_VALUE), "{two}");
        let one = expand(&syn::parse_quote! { enum E { A(f32), B(i32) } });
        assert!(!one.contains(ONE_VALUE), "{one}");
    }

    /// Every error of an expansion is given, in one compile error each.
    #[test]
    fn errors_are_all_given() {
        assert!(Errors::default().finish().is_ok());
        let mut errors = Errors::default();
        errors.push(Span::call_site(), "the first mistake");
        errors.push(Span::call_site(), "the second mistake");
        let out = errors.finish().expect_err("two errors").to_string();
        assert_eq!(out.matches("compile_error").count(), 2, "{out}");
        assert!(out.contains("the first mistake"), "{out}");
        assert!(out.contains("the second mistake"), "{out}");
    }

    /// `rename_all = "none"` keeps the fields' names, after a `"root"` too,
    /// and is no mistake.
    #[test]
    fn rename_all_none_keeps_the_names() {
        let input: DeriveInput = syn::parse_quote! {
            #[root(rename_all = "root")]
            #[root(rename_all = "none")]
            struct S { x: f32 }
        };
        let mut errors = Errors::default();
        let c = container(&input, &mut errors);
        assert!(!c.rename_all);
        assert!(errors.0.is_empty());
        let renamed: DeriveInput = syn::parse_quote! {
            #[root(rename_all = "root")]
            struct S { x: f32 }
        };
        let mut errors = Errors::default();
        assert!(container(&renamed, &mut errors).rename_all);
        assert!(errors.0.is_empty());
    }
}
