//! Split runtime inputs from model fields and consume parameter annotations.
use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Attribute, Error, Expr, ExprLit, FnArg, Ident, Lit, Meta, Pat, Token, Type};

use super::{
    Description, Parameter, description, is_tool_context, last_ident, schema, single_argument,
    strip, unsupported,
};

#[derive(Default)]
pub(super) struct Signature {
    pub takes_cx: bool,
    pub data: Vec<Type>,
    pub input: Option<Type>,
    pub parameters: Vec<Parameter>,
}

pub(super) fn read(sig: &mut syn::Signature) -> syn::Result<Signature> {
    let mut result = Signature::default();
    let first = usize::from(sig.receiver().is_some());
    for (index, arg) in sig.inputs.iter_mut().skip(first).enumerate() {
        let FnArg::Typed(arg) = arg else {
            continue;
        };
        let ty = &*arg.ty;
        let annotations: Vec<_> = arg
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("arg") || attr.path().is_ident("doc"))
            .collect();
        let reserved = |kind: &str| -> syn::Result<()> {
            if let Some(attr) = annotations.first() {
                return Err(Error::new_spanned(
                    attr,
                    format!("put argument annotations on model fields, not on `{kind}`"),
                ));
            }
            Ok(())
        };
        if index == 0 && is_tool_context(ty) {
            reserved("ToolContext")?;
            result.takes_cx = true;
            continue;
        }
        if let Type::Path(path) = strip(ty) {
            match last_ident(path).as_deref() {
                Some("Data") => {
                    reserved("Data<T>")?;
                    if result.input.is_some() || !result.parameters.is_empty() {
                        return Err(Error::new_spanned(
                            ty,
                            "`Data<T>` must precede the model arguments",
                        ));
                    }
                    let data = single_argument(path).ok_or_else(|| {
                        Error::new_spanned(ty, "expected Data<T> with one application type")
                    })?;
                    result.data.push(data.clone());
                    continue;
                }
                Some("Input") => {
                    reserved("Input<T>")?;
                    if result.input.is_some() || !result.parameters.is_empty() {
                        return Err(input_only(ty));
                    }
                    let input = single_argument(path).ok_or_else(|| {
                        Error::new_spanned(ty, "expected Input<T> with one object type")
                    })?;
                    result.input = Some(input.clone());
                    continue;
                }
                _ => {}
            }
        }
        if result.input.is_some() {
            return Err(input_only(ty));
        }
        let name = match &*arg.pat {
            Pat::Ident(ident) if ident.by_ref.is_none() && ident.subpat.is_none() => {
                ident.ident.clone()
            }
            other => {
                return Err(Error::new_spanned(
                    other,
                    "a #[tool] parameter must be a plain name (`city: String`), not a pattern: the name is the property the model fills in",
                ));
            }
        };
        let attrs = Attributes::parse(ty, &annotations)?;
        let (schema, required) = match strip(ty) {
            Type::Path(path) if last_ident(path).as_deref() == Some("Option") => {
                let inner = single_argument(path).ok_or_else(|| unsupported(ty))?;
                if matches!(strip(inner), Type::Path(inner) if last_ident(inner).as_deref() == Some("Option"))
                {
                    return Err(unsupported(ty));
                }
                (schema(inner, &attrs)?, false)
            }
            _ => (schema(ty, &attrs)?, attrs.default.is_none()),
        };
        result.parameters.push(Parameter {
            name,
            ty: ty.clone(),
            schema,
            required,
        });
        // Rust does not allow doc comments on function parameters after expansion.
        arg.attrs
            .retain(|a| !a.path().is_ident("arg") && !a.path().is_ident("doc"));
    }
    Ok(result)
}

fn input_only(ty: &Type) -> Error {
    Error::new_spanned(
        ty,
        "Input<T> takes the whole argument object and cannot be mixed with named parameters",
    )
}

#[derive(Default)]
pub(super) struct Attributes {
    pub description: TokenStream,
    min: Option<Integer>,
    max: Option<Integer>,
    default: Option<Integer>,
}

impl Attributes {
    fn parse(ty: &Type, attrs: &[&Attribute]) -> syn::Result<Self> {
        let mut opts = Self::default();
        let docs = attrs
            .iter()
            .copied()
            .filter(|attr| attr.path().is_ident("doc"))
            .collect::<Vec<_>>();
        if let Some(doc) = description(&docs) {
            let value = match doc {
                Description::Text(text) => quote!(#text),
                Description::Built(tokens) => tokens,
            };
            opts.description = quote!("description": #value,);
        }
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("arg")) {
            let args = attr.parse_args_with(
                syn::punctuated::Punctuated::<Meta, Token![,]>::parse_terminated,
            )?;
            if args.is_empty() {
                return Err(Error::new_spanned(
                    attr,
                    "expected at least one #[arg] option",
                ));
            }
            for arg in args {
                let Meta::NameValue(kv) = &arg else {
                    return Err(Error::new_spanned(
                        arg,
                        "expected a named argument such as #[arg(min = 1)]",
                    ));
                };
                if kv.path.is_ident("description") {
                    if !opts.description.is_empty() {
                        return Err(Error::new_spanned(
                            arg,
                            "supply only one description, using either /// or #[arg(description = ...)]",
                        ));
                    }
                    let Expr::Lit(ExprLit {
                        lit: Lit::Str(text),
                        ..
                    }) = &kv.value
                    else {
                        return Err(Error::new_spanned(
                            &kv.value,
                            "expected a string literal for the argument description",
                        ));
                    };
                    let description = text.value().trim().to_owned();
                    if description.is_empty() {
                        return Err(Error::new_spanned(
                            text,
                            "an argument description cannot be empty",
                        ));
                    }
                    opts.description = quote!("description": #description,);
                    continue;
                }
                let slot = if kv.path.is_ident("min") {
                    &mut opts.min
                } else if kv.path.is_ident("max") {
                    &mut opts.max
                } else if kv.path.is_ident("default") {
                    &mut opts.default
                } else {
                    return Err(Error::new_spanned(
                        &kv.path,
                        "expected one of description, default, min or max",
                    ));
                };
                if slot.is_some() {
                    return Err(Error::new_spanned(
                        &kv.path,
                        "this #[arg] option is given twice",
                    ));
                }
                *slot = Some(Integer::parse(ty, &kv.value)?);
            }
        }
        if let (Some(low), Some(high)) = (&opts.min, &opts.max)
            && low.value > high.value
        {
            return Err(Error::new(high.span, "`max` cannot be less than `min`"));
        }
        if let Some(d) = &opts.default
            && (opts.min.as_ref().is_some_and(|min| d.value < min.value)
                || opts.max.as_ref().is_some_and(|max| d.value > max.value))
        {
            return Err(Error::new(
                d.span,
                "the default is outside the declared range",
            ));
        }
        Ok(opts)
    }

    pub(super) fn integer(&self, kind: &str) -> TokenStream {
        let ty = Ident::new(kind, Span::call_site());
        let min = self
            .min
            .as_ref()
            .map_or_else(|| quote!(::core::primitive::#ty::MIN), |n| n.tokens(&ty));
        let max = self
            .max
            .as_ref()
            .map_or_else(|| quote!(::core::primitive::#ty::MAX), |n| n.tokens(&ty));
        let default = self.default.as_ref().map(|n| {
            let value = n.tokens(&ty);
            quote!("default": #value,)
        });
        let doc = &self.description;
        quote! { {
            #doc #default
            "type": "integer",
            "minimum": #min,
            "maximum": #max
        } }
    }
}

struct Integer {
    value: i128,
    span: Span,
}

impl Integer {
    fn parse(ty: &Type, expr: &Expr) -> syn::Result<Self> {
        let error =
            || Error::new_spanned(ty, "default, min and max require a plain integer parameter");
        let Type::Path(path) = strip(ty) else {
            return Err(error());
        };
        let kind = last_ident(path).ok_or_else(error)?;
        // Check pointer-sized integers against the widest target here and the
        // actual target in the emitted constant. The host width can differ.
        let (low, high) = match kind.as_str() {
            "u8" => (0, i128::from(u8::MAX)),
            "u16" => (0, i128::from(u16::MAX)),
            "u32" => (0, i128::from(u32::MAX)),
            "u64" | "usize" => (0, i128::from(u64::MAX)),
            "i8" => (i128::from(i8::MIN), i128::from(i8::MAX)),
            "i16" => (i128::from(i16::MIN), i128::from(i16::MAX)),
            "i32" => (i128::from(i32::MIN), i128::from(i32::MAX)),
            "i64" | "isize" => (i128::from(i64::MIN), i128::from(i64::MAX)),
            _ => return Err(error()),
        };
        let (number, negative) = match expr {
            Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)) => (&*unary.expr, true),
            _ => (expr, false),
        };
        let Expr::Lit(ExprLit {
            lit: Lit::Int(lit), ..
        }) = number
        else {
            return Err(Error::new_spanned(expr, "expected an integer literal"));
        };
        if !lit.suffix().is_empty() && lit.suffix() != kind {
            return Err(Error::new_spanned(
                expr,
                "integer literal suffix must match the parameter type",
            ));
        }
        let n = lit.base10_parse::<i128>()?;
        let value = if negative { -n } else { n };
        if !(low..=high).contains(&value) {
            return Err(Error::new_spanned(
                expr,
                format!("value is out of range for `{kind}`"),
            ));
        }
        Ok(Self {
            value,
            span: expr.span(),
        })
    }

    fn tokens(&self, ty: &Ident) -> TokenStream {
        let value = self.value;
        if ty != "usize" && ty != "isize" {
            return quote_spanned!(self.span=> #value);
        }
        quote_spanned! {self.span=> (const {
            ::core::assert!(#value >= ::core::primitive::#ty::MIN as i128
                && #value <= ::core::primitive::#ty::MAX as i128, "integer does not fit the target type");
            #value
        }) }
    }
}
