//! The expansion of `#[tool]` (api.md "도구", "`#[tool]`이 만드는 것").

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{
    Attribute, Error, Expr, ExprLit, FnArg, GenericArgument, Ident, ItemFn, Lit, Meta, Pat,
    PathArguments, Token, Type, Visibility,
};

/// Where a developer goes when a type is not one `#[tool]` describes.
const FUNCTION_HINT: &str = "write the tool with `Tool::builder(name).description(text).input_schema(schema).function(f)` and its schema by hand";

/// The options of `#[tool(..)]`.
#[derive(Default)]
struct Options {
    approval: bool,
    idempotent: bool,
    gate: Option<syn::Path>,
}

/// One parameter after `cx`: its name and type, and its schema as `json!` input.
struct Parameter {
    name: Ident,
    ty: Type,
    schema: TokenStream,
    required: bool,
}

/// What the model reads: the doc comment's text, or, when a line is not a literal (`#[doc =
/// include_str!("search.md")]`), an expression that builds it.
enum Description {
    Text(String),
    Built(TokenStream),
}

/// Attributes that belong on the function the application wrote, which is `fn name() -> Tool`
/// after the expansion: a deprecation warns where the tool is named, lint levels
/// also cover the body nested in it, and `cfg` removes the whole tool.
fn stays_outside(attr: &Attribute) -> bool {
    [
        "doc",
        "deprecated",
        "allow",
        "warn",
        "deny",
        "expect",
        "forbid",
        "cfg",
    ]
    .iter()
    .any(|name| attr.path().is_ident(name))
}

/// `#[tool]` on `item` with the options `attr`.
#[allow(clippy::too_many_lines)] // one quote! of the whole expansion
pub(crate) fn expand(attr: TokenStream, item: TokenStream) -> syn::Result<TokenStream> {
    let options = parse_options(attr)?;
    let function: ItemFn = syn::parse2(item)?;
    check_signature(&function)?;
    let output = tool_output(&function)?;

    let (outer_attrs, body_attrs): (Vec<&Attribute>, Vec<&Attribute>) =
        function.attrs.iter().partition(|attr| stays_outside(attr));
    let doc_attrs: Vec<&Attribute> = outer_attrs
        .iter()
        .copied()
        .filter(|attr| attr.path().is_ident("doc"))
        .collect();
    let cfg_attrs: Vec<&Attribute> = outer_attrs
        .iter()
        .copied()
        .filter(|attr| attr.path().is_ident("cfg"))
        .collect();
    let description = description(&doc_attrs).ok_or_else(|| {
        Error::new(
            function.sig.ident.span(),
            "a #[tool] needs a doc comment: it is the description the model reads",
        )
    })?;
    let description = match description {
        Description::Text(text) => quote! { #text },
        Description::Built(tokens) => tokens,
    };

    let input = structured_input(&function)?;
    let (takes_cx, parameters) = if let Some((with_context, _)) = input {
        (with_context, Vec::new())
    } else {
        parameters(&function)?
    };

    let vis = &function.vis;
    let name = &function.sig.ident;
    let tool_name = name.unraw().to_string();
    let args_name = format_ident!("{}Args", pascal_case(&tool_name), span = name.span());
    let args_doc = format!(" The arguments of the tool `{tool_name}`.");

    let fields = parameters.iter().map(|parameter| {
        let (field, ty) = (&parameter.name, &parameter.ty);
        quote! { pub #field: #ty }
    });

    let properties = parameters.iter().map(|parameter| {
        let key = parameter.name.unraw().to_string();
        let schema = &parameter.schema;
        quote! { #key: #schema }
    });
    let required = parameters
        .iter()
        .filter(|parameter| parameter.required)
        .map(|parameter| parameter.name.unraw().to_string());

    // Locals of the generated code: hygienic, so they never meet the application's names.
    let cx = Ident::new(if takes_cx { "cx" } else { "_cx" }, Span::mixed_site());
    let arguments = Ident::new("arguments", Span::mixed_site());
    let args = Ident::new("args", Span::mixed_site());
    let parse = Ident::new("__tool_args", Span::mixed_site());
    let body_name = Ident::new("__tool_body", Span::mixed_site());

    let mut body = function.clone();
    // `async` is what `#[tool]` requires, and each parameter is a property of the schema: neither
    // lint is the application's to fix on the body.
    body.attrs =
        vec![syn::parse_quote!(#[allow(clippy::unused_async, clippy::too_many_arguments)])];
    body.attrs.extend(body_attrs.into_iter().cloned());
    body.vis = Visibility::Inherited;
    body.sig.ident = body_name.clone();

    let passed_cx = takes_cx.then(|| quote! { &#cx, });
    let passed = parameters.iter().map(|parameter| {
        let field = &parameter.name;
        quote! { #args.#field }
    });
    // A float out of its type's range is read as infinity: refused like any argument that does
    // not fit.
    let finite = parameters.iter().filter_map(|parameter| {
        let field = &parameter.name;
        let all_finite = finite_check(&quote! { #args.#field }, &parameter.ty)?;
        let refused = format!(
            "the arguments do not fit the tool `{tool_name}`: `{}` is not a finite number of its type",
            field.unraw()
        );
        Some(quote! {
            if !(#all_finite) {
                return ::core::result::Result::Err(::stonetread::ToolError::new(#refused));
            }
        })
    });

    // Checked before the arguments are read: an unknown property and an integer out
    // of its type's range, each named in the message the model reads.
    let takes: Vec<String> = parameters
        .iter()
        .map(|parameter| parameter.name.unraw().to_string())
        .collect();
    let integers: Vec<TokenStream> = parameters
        .iter()
        .filter_map(|parameter| {
            let leaf = integer_leaf(&parameter.ty)?;
            let key = parameter.name.unraw().to_string();
            Some(quote! { (#key, #leaf) })
        })
        .collect();

    // The result type must be one a tool returns: `ToolReturn::into_output`, spanned at the
    // return type, is the one place a wrong type is reported.
    let into_output = quote_spanned! { output.span()=>
        .map(::stonetread::__private::ToolReturn::into_output)
    };

    let approval = options.approval.then(|| quote! { .approval() });
    let idempotent = options.idempotent.then(|| quote! { .idempotent() });
    if let Some((_, ty)) = input {
        let gate = options.gate.as_ref().map_or_else(
            || quote! { ::core::option::Option::None },
            |path| quote_spanned! { path.span()=> ::core::option::Option::Some(#path) },
        );
        return Ok(quote! {
            #(#outer_attrs)*
            #[must_use]
            #vis fn #name() -> ::stonetread::Tool {
                #body

                ::stonetread::Tool::builder(#tool_name)
                    .description(#description)
                    .input_function(
                        #gate,
                        |#cx: ::stonetread::ToolContext,
                         #args: ::stonetread::Input<#ty>| async move {
                            #body_name(#passed_cx #args).await #into_output
                        },
                    )
                    #approval
                    #idempotent
            }
        });
    }

    let gate = options.gate.as_ref().map(|path| {
        // The application's gate function, spanned at the attribute so a wrong signature is
        // reported there.
        let gate_fn = quote_spanned! { path.span()=> #path };
        quote! {
            .gate(|#arguments, #cx| {
                // Arguments that do not fit open the gate: the call then fails in the body's
                // reading of them, and nothing of the tool runs.
                match #parse(#arguments) {
                    ::core::result::Result::Ok(#args) => #gate_fn(&#args, #cx),
                    ::core::result::Result::Err(_) => ::stonetread::PermissionDecision::Open,
                }
            })
        }
    });

    Ok(quote! {
        #(#cfg_attrs)*
        #[doc = #args_doc]
        #[derive(
            ::core::fmt::Debug,
            ::core::clone::Clone,
            ::stonetread::__private::serde::Deserialize,
        )]
        #[serde(
            crate = "::stonetread::__private::serde",
            deny_unknown_fields,
            expecting = "an object with the tool's arguments"
        )]
        #vis struct #args_name {
            #(#fields,)*
        }

        #(#outer_attrs)*
        #[must_use]
        #vis fn #name() -> ::stonetread::Tool {
            #body

            fn #parse(#arguments: &::stonetread::__private::serde_json::Value)
                -> ::stonetread::ToolResult<#args_name>
            {
                let #args: #args_name = ::stonetread::__private::parse_arguments(
                    #tool_name, #arguments, &[#(#takes),*], &[#(#integers),*],
                )?;
                #(#finite)*
                ::core::result::Result::Ok(#args)
            }

            ::stonetread::Tool::builder(#tool_name)
                .description(#description)
                .input_schema(::stonetread::__private::serde_json::json!({
                    "type": "object",
                    "properties": { #(#properties),* },
                    "required": [ #(#required),* ],
                    "additionalProperties": false
                }))
                .function(
                    |#cx: ::stonetread::ToolContext,
                     #arguments: ::stonetread::__private::serde_json::Value| async move {
                        let #args = #parse(&#arguments)?;
                        #body_name(#passed_cx #(#passed),*).await #into_output
                    },
                )
                .with_typed_arguments()
            #gate
            #approval
            #idempotent
        }
    })
}

/// The `T` of the function's `ToolResult<T>` (or `Result<T, ToolError>`); anything else is one
/// error at the return type that says what a tool returns.
fn tool_output(function: &ItemFn) -> syn::Result<Type> {
    const RETURNS: &str = "a #[tool] returns `ToolResult<T>`, where T is `String`, `&'static str`, `serde_json::Value` or `ToolOutput`; fail with `Err(ToolError::new(..))`";
    let syn::ReturnType::Type(_, ty) = &function.sig.output else {
        return Err(Error::new(function.sig.ident.span(), RETURNS));
    };
    let Type::Path(path) = strip(ty) else {
        return Err(Error::new_spanned(ty, RETURNS));
    };
    let Some(last) = path.path.segments.last() else {
        return Err(Error::new_spanned(ty, RETURNS));
    };
    let PathArguments::AngleBracketed(arguments) = &last.arguments else {
        return Err(Error::new_spanned(ty, RETURNS));
    };
    let types: Vec<&Type> = arguments
        .args
        .iter()
        .filter_map(|argument| match argument {
            GenericArgument::Type(ty) => Some(ty),
            _ => None,
        })
        .collect();
    let tool_error = |ty: &Type| matches!(strip(ty), Type::Path(error) if last_ident(error).as_deref() == Some("ToolError"));
    let output = match (last.ident.to_string().as_str(), types.as_slice()) {
        ("ToolResult", [output]) => *output,
        ("Result", [output, error]) if tool_error(error) => *output,
        _ => return Err(Error::new_spanned(ty, RETURNS)),
    };
    // Read by name, as the parameters are; `ToolReturn` still checks the type itself.
    let named = |path: &syn::TypePath, names: &[&str]| {
        last_ident(path).is_some_and(|name| names.contains(&name.as_str()))
            && matches!(
                path.path.segments.last().map(|segment| &segment.arguments),
                Some(PathArguments::None)
            )
    };
    let returnable = match strip(output) {
        Type::Path(path) => named(path, &["String", "Value", "ToolOutput"]),
        Type::Reference(reference) => {
            reference.mutability.is_none()
                && matches!(strip(&reference.elem), Type::Path(path) if named(path, &["str"]))
        }
        _ => false,
    };
    if returnable {
        Ok(output.clone())
    } else {
        Err(Error::new_spanned(output, RETURNS))
    }
}

/// A `bool` expression, true when every float in `value` (of type `ty`) is finite; `None` when
/// the type holds no float.
fn finite_check(value: &TokenStream, ty: &Type) -> Option<TokenStream> {
    let Type::Path(path) = strip(ty) else {
        return None;
    };
    match last_ident(path).as_deref() {
        Some("f32" | "f64") => Some(quote! { #value.is_finite() }),
        Some("Option") => {
            let inner = single_argument(path)?;
            let item = Ident::new("item", Span::mixed_site());
            let check = finite_check(&quote! { #item }, inner)?;
            Some(quote! { #value.as_ref().is_none_or(|#item| #check) })
        }
        Some("Vec") => {
            let inner = single_argument(path)?;
            let item = Ident::new("item", Span::mixed_site());
            let check = finite_check(&quote! { #item }, inner)?;
            Some(quote! { #value.iter().all(|#item| #check) })
        }
        _ => None,
    }
}

/// The integer type a parameter holds, through `Option` and `Vec`: its range is checked before
/// the arguments are read, so the model is told the argument and the range.
fn integer_leaf(ty: &Type) -> Option<String> {
    let Type::Path(path) = strip(ty) else {
        return None;
    };
    let name = last_ident(path)?;
    match name.as_str() {
        "Option" | "Vec" => integer_leaf(single_argument(path)?),
        "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" => {
            Some(name)
        }
        _ => None,
    }
}

/// `approval`, `idempotent`, `gate = path`, each at most once.
fn parse_options(attr: TokenStream) -> syn::Result<Options> {
    let metas = Punctuated::<Meta, Token![,]>::parse_terminated.parse2(attr)?;
    let mut options = Options::default();
    for meta in metas {
        let path = meta.path();
        if path.is_ident("approval") || path.is_ident("idempotent") {
            let Meta::Path(_) = meta else {
                return Err(Error::new(
                    meta.span(),
                    "`approval` and `idempotent` take no value: write #[tool(approval)] or #[tool(idempotent)]",
                ));
            };
            let flag = if path.is_ident("approval") {
                &mut options.approval
            } else {
                &mut options.idempotent
            };
            if *flag {
                return Err(repeated(&meta));
            }
            *flag = true;
        } else if path.is_ident("gate") {
            let Meta::NameValue(pair) = &meta else {
                return Err(Error::new(
                    meta.span(),
                    "`gate` needs the path of a function: #[tool(gate = my_gate)], where `fn my_gate(args: &MyToolArgs, cx: &ToolContext) -> PermissionDecision`",
                ));
            };
            let Expr::Path(gate) = &pair.value else {
                return Err(Error::new(
                    pair.value.span(),
                    "`gate` needs the path of a function: #[tool(gate = my_gate)]",
                ));
            };
            if options.gate.is_some() {
                return Err(repeated(&meta));
            }
            options.gate = Some(gate.path.clone());
        } else {
            return Err(Error::new(
                path.span(),
                format!(
                    "unknown #[tool] option `{}`: the options are `approval`, `gate = path` and `idempotent`",
                    quote!(#path).to_string().replace(' ', "")
                ),
            ));
        }
    }
    Ok(options)
}

fn repeated(meta: &Meta) -> Error {
    let path = meta.path();
    Error::new(
        meta.span(),
        format!(
            "the #[tool] option `{}` is given twice",
            quote!(#path).to_string().replace(' ', "")
        ),
    )
}

/// An `async fn`, not a method, without generic parameters.
fn check_signature(function: &ItemFn) -> syn::Result<()> {
    let sig = &function.sig;
    if sig.asyncness.is_none() {
        return Err(Error::new(
            sig.fn_token.span(),
            "a #[tool] must be an `async fn`",
        ));
    }
    if let Some(receiver) = sig.receiver() {
        return Err(Error::new(
            receiver.span(),
            "a #[tool] cannot be a method: write it as a free `async fn` and read the application's state with `cx.data::<T>()`",
        ));
    }
    if !sig.generics.params.is_empty() || sig.generics.where_clause.is_some() {
        return Err(Error::new(
            sig.generics.span(),
            "a #[tool] cannot have generic parameters: the model's arguments are read into concrete types",
        ));
    }
    if let Some(variadic) = &sig.variadic {
        return Err(Error::new(variadic.span(), "a #[tool] cannot be variadic"));
    }
    Ok(())
}

/// The doc comment: each `#[doc = ".."]` line with one leading space removed, joined by `\n`,
/// trimmed. A line that is not a literal (`#[doc = include_str!("search.md")]`, `concat!(..)`)
/// makes the description an expression, `concat!(..)` of the lines, trimmed when the tool is
/// made. `None` when there is no doc comment, or it is blank.
fn description(doc_attrs: &[&Attribute]) -> Option<Description> {
    let mut lines: Vec<Result<String, &Expr>> = Vec::new();
    for attr in doc_attrs {
        let Meta::NameValue(pair) = &attr.meta else {
            // `#[doc(hidden)]` and the like: not a line of the description.
            continue;
        };
        match &pair.value {
            Expr::Lit(ExprLit {
                lit: Lit::Str(text),
                ..
            }) => {
                let line = text.value();
                lines.push(Ok(line.strip_prefix(' ').unwrap_or(&line).to_owned()));
            }
            other => lines.push(Err(other)),
        }
    }
    if lines.iter().all(Result::is_ok) {
        let text: Vec<String> = lines.into_iter().filter_map(Result::ok).collect();
        let description = text.join("\n").trim().to_owned();
        return (!description.is_empty()).then_some(Description::Text(description));
    }
    let mut parts = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            parts.push(quote! { "\n" });
        }
        parts.push(match line {
            Ok(text) => quote! { #text },
            Err(expr) => quote! { #expr },
        });
    }
    Some(Description::Built(
        quote! { <str>::trim(::core::concat!(#(#parts),*)) },
    ))
}

/// An explicit `Input<T>` owns the whole argument object. Let Rust check the gate
/// signature and the Serde and `JsonSchema` bounds on the application's type.
fn structured_input(function: &ItemFn) -> syn::Result<Option<(bool, &Type)>> {
    let inputs = &function.sig.inputs;
    let takes_cx = matches!(inputs.first(), Some(FnArg::Typed(arg)) if is_tool_context(&arg.ty));
    for arg in inputs.iter().skip(usize::from(takes_cx)) {
        if let FnArg::Typed(typed) = arg
            && let Type::Path(path) = strip(&typed.ty)
            && last_ident(path).as_deref() == Some("Input")
        {
            let Some(inner) = single_argument(path) else {
                return Err(Error::new(
                    typed.ty.span(),
                    "expected Input<T> with one object type",
                ));
            };
            if inputs.len() != usize::from(takes_cx) + 1 {
                return Err(Error::new(
                    typed.ty.span(),
                    "Input<T> takes the whole argument object and cannot be mixed with named parameters",
                ));
            }
            return Ok(Some((takes_cx, inner)));
        }
    }
    Ok(None)
}

/// Whether the first parameter is `&ToolContext`, and the other parameters.
fn parameters(function: &ItemFn) -> syn::Result<(bool, Vec<Parameter>)> {
    let mut takes_cx = false;
    let mut parameters = Vec::new();
    for (index, input) in function.sig.inputs.iter().enumerate() {
        let FnArg::Typed(typed) = input else {
            // A receiver was refused in `check_signature`.
            continue;
        };
        let name = match &*typed.pat {
            Pat::Ident(ident) if ident.by_ref.is_none() && ident.subpat.is_none() => {
                ident.ident.clone()
            }
            other => {
                return Err(Error::new(
                    other.span(),
                    "a #[tool] parameter must be a plain name (`city: String`), not a pattern: the name is the property the model fills in",
                ));
            }
        };
        if index == 0 && is_tool_context(&typed.ty) {
            takes_cx = true;
            continue;
        }
        let (schema, required) = match strip(&typed.ty) {
            Type::Path(path) if last_ident(path).as_deref() == Some("Option") => {
                let inner = single_argument(path).ok_or_else(|| unsupported(&typed.ty))?;
                if matches!(strip(inner), Type::Path(inner) if last_ident(inner).as_deref() == Some("Option"))
                {
                    return Err(unsupported(&typed.ty));
                }
                (schema(inner)?, false)
            }
            _ => (schema(&typed.ty)?, true),
        };
        parameters.push(Parameter {
            name,
            ty: (*typed.ty).clone(),
            schema,
            required,
        });
    }
    Ok((takes_cx, parameters))
}

/// `&ToolContext`, read by the type's last path segment.
fn is_tool_context(ty: &Type) -> bool {
    let Type::Reference(reference) = strip(ty) else {
        return false;
    };
    reference.mutability.is_none()
        && matches!(strip(&reference.elem), Type::Path(path) if last_ident(path).as_deref() == Some("ToolContext"))
}

/// The JSON Schema of a supported argument type. `Option` is handled by the
/// caller, at the top only.
fn schema(ty: &Type) -> syn::Result<TokenStream> {
    let stripped = strip(ty);
    match stripped {
        Type::Reference(_) => Err(Error::new(
            ty.span(),
            format!(
                "`{}`: a #[tool] parameter cannot be a reference (only the first parameter may be `cx: &ToolContext`); the arguments are owned once read, so take `String` for `&str`",
                shown(ty)
            ),
        )),
        Type::ImplTrait(_) => Err(Error::new(
            ty.span(),
            format!(
                "`{}`: a #[tool] parameter cannot be `impl Trait`; {FUNCTION_HINT}",
                shown(ty)
            ),
        )),
        Type::Path(path) if path.qself.is_none() => {
            let ident = last_ident(path).unwrap_or_default();
            let ident = ident.as_str();
            let bare = matches!(
                path.path.segments.last().map(|segment| &segment.arguments),
                Some(PathArguments::None)
            );
            match ident {
                "String" if bare => Ok(quote! { { "type": "string" } }),
                "bool" if bare => Ok(quote! { { "type": "boolean" } }),
                // Every integer type carries its bounds.
                "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize"
                    if bare =>
                {
                    let ty = Ident::new(ident, Span::call_site());
                    Ok(quote! { {
                        "type": "integer",
                        "minimum": ::core::primitive::#ty::MIN,
                        "maximum": ::core::primitive::#ty::MAX
                    } })
                }
                "f32" | "f64" if bare => Ok(quote! { { "type": "number" } }),
                "Value" if bare => Ok(quote! { {} }),
                "Vec" => {
                    let inner = single_argument(path).ok_or_else(|| unsupported(ty))?;
                    if matches!(strip(inner), Type::Path(inner) if last_ident(inner).as_deref() == Some("Option"))
                    {
                        return Err(unsupported(ty));
                    }
                    let items = schema(inner)?;
                    Ok(quote! { { "type": "array", "items": #items } })
                }
                _ => Err(unsupported(ty)),
            }
        }
        _ => Err(unsupported(ty)),
    }
}

fn unsupported(ty: &Type) -> Error {
    Error::new(
        ty.span(),
        format!(
            "`{}` is not a type #[tool] can describe to the model. A parameter is String, bool, an integer, f32, f64, Vec<T>, Option<T> or serde_json::Value. For a custom object use a single Input<T> (the macro reads the type's name, so an alias is not followed); for anything else, {FUNCTION_HINT}",
            shown(ty)
        ),
    )
}

/// A type without the parentheses and invisible groups around it.
fn strip(ty: &Type) -> &Type {
    match ty {
        Type::Paren(inner) => strip(&inner.elem),
        Type::Group(inner) => strip(&inner.elem),
        other => other,
    }
}

fn last_ident(path: &syn::TypePath) -> Option<String> {
    path.path
        .segments
        .last()
        .map(|segment| segment.ident.to_string())
}

/// The one type argument of `Vec<T>` or `Option<T>`.
fn single_argument(path: &syn::TypePath) -> Option<&Type> {
    let PathArguments::AngleBracketed(arguments) = &path.path.segments.last()?.arguments else {
        return None;
    };
    if arguments.args.len() != 1 {
        return None;
    }
    match arguments.args.first()? {
        GenericArgument::Type(inner) => Some(inner),
        _ => None,
    }
}

fn shown(ty: &Type) -> String {
    quote!(#ty)
        .to_string()
        .replace(" < ", "<")
        .replace(" >", ">")
        .replace("& ", "&")
}

/// `send_mail` → `SendMail`.
fn pascal_case(name: &str) -> String {
    name.split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error_of(attr: TokenStream, item: TokenStream) -> String {
        match expand(attr, item) {
            Ok(tokens) => panic!("expected an error, got {tokens}"),
            Err(error) => error.to_string(),
        }
    }

    fn expanded(attr: TokenStream, item: TokenStream) -> String {
        expand(attr, item).unwrap().to_string()
    }

    fn transfer() -> TokenStream {
        quote! {
            /// 돈을 보낸다.
            pub async fn transfer(cx: &ToolContext, to: String, amount: u64) -> ToolResult<String> {
                Ok(String::new())
            }
        }
    }

    #[test]
    fn a_structured_input_takes_the_whole_object() {
        let out = expanded(
            quote!(gate = check),
            quote! {
                /// Doc.
                async fn search(cx: &ToolContext, Input(query): stonetread::Input<SearchArgs>)
                    -> ToolResult<String> { Ok(query.city) }
            },
        );
        assert!(out.contains(". input_function ("), "{out}");
        assert!(!out.contains("struct SearchArgs"), "{out}");
        assert!(!out.contains("with_typed_arguments"), "{out}");
        for inputs in [
            quote! { input: Input<Query>, limit: u32 },
            quote! { city: String, input: Input<Query> },
            quote! { input: Input<Query, More> },
        ] {
            let error = error_of(
                quote!(),
                quote! {
                    /// Doc.
                    async fn search(#inputs) -> ToolResult<String> { Ok(String::new()) }
                },
            );
            assert!(error.contains("Input<T>"), "{error}");
        }
    }

    #[test]
    fn a_function_that_is_not_async_is_refused() {
        let error = error_of(
            quote!(),
            quote! {
                /// Doc.
                fn search(query: String) -> ToolResult<String> { Ok(query) }
            },
        );
        assert!(error.contains("must be an `async fn`"), "{error}");
    }

    #[test]
    fn a_method_is_refused() {
        let error = error_of(
            quote!(),
            quote! {
                /// Doc.
                async fn search(&self, query: String) -> ToolResult<String> { Ok(query) }
            },
        );
        assert!(error.contains("cannot be a method"), "{error}");
    }

    #[test]
    fn generic_parameters_are_refused() {
        let error = error_of(
            quote!(),
            quote! {
                /// Doc.
                async fn search<T: Into<String>>(query: T) -> ToolResult<String> { Ok(query.into()) }
            },
        );
        assert!(error.contains("generic parameters"), "{error}");
    }

    #[test]
    fn a_lifetime_parameter_is_refused_as_generic() {
        let error = error_of(
            quote!(),
            quote! {
                /// Doc.
                async fn search<'a>(cx: &'a ToolContext) -> ToolResult<String> { Ok(String::new()) }
            },
        );
        assert!(error.contains("generic parameters"), "{error}");
    }

    #[test]
    fn a_pattern_that_is_not_a_plain_name_is_refused() {
        let error = error_of(
            quote!(),
            quote! {
                /// Doc.
                async fn search((a, b): (String, String)) -> ToolResult<String> { Ok(a) }
            },
        );
        assert!(error.contains("plain name"), "{error}");
    }

    #[test]
    fn impl_trait_is_refused() {
        let error = error_of(
            quote!(),
            quote! {
                /// Doc.
                async fn search(query: impl Into<String>) -> ToolResult<String> { Ok(query.into()) }
            },
        );
        assert!(error.contains("cannot be `impl Trait`"), "{error}");
    }

    #[test]
    fn a_reference_other_than_the_first_tool_context_is_refused() {
        let error = error_of(
            quote!(),
            quote! {
                /// Doc.
                async fn search(cx: &ToolContext, query: &str) -> ToolResult<String> { Ok(query.into()) }
            },
        );
        assert!(error.contains("`&str`"), "{error}");
        assert!(error.contains("cannot be a reference"), "{error}");
    }

    #[test]
    fn a_tool_context_that_is_not_first_is_refused() {
        let error = error_of(
            quote!(),
            quote! {
                /// Doc.
                async fn search(query: String, cx: &ToolContext) -> ToolResult<String> { Ok(query) }
            },
        );
        assert!(error.contains("cannot be a reference"), "{error}");
    }

    #[test]
    fn an_unknown_option_is_refused() {
        let error = error_of(quote!(approve), transfer());
        assert!(
            error.contains("unknown #[tool] option `approve`"),
            "{error}"
        );
    }

    #[test]
    fn a_repeated_option_is_refused() {
        let error = error_of(quote!(approval, approval), transfer());
        assert!(error.contains("`approval` is given twice"), "{error}");
        let error = error_of(quote!(idempotent, idempotent), transfer());
        assert!(error.contains("`idempotent` is given twice"), "{error}");
        let error = error_of(quote!(gate = a, gate = b), transfer());
        assert!(error.contains("`gate` is given twice"), "{error}");
    }

    #[test]
    fn gate_without_a_path_is_refused() {
        let error = error_of(quote!(gate), transfer());
        assert!(
            error.contains("`gate` needs the path of a function"),
            "{error}"
        );
        let error = error_of(quote!(gate = "transfer_gate"), transfer());
        assert!(
            error.contains("`gate` needs the path of a function"),
            "{error}"
        );
    }

    #[test]
    fn a_flag_with_a_value_is_refused() {
        let error = error_of(quote!(approval = true), transfer());
        assert!(error.contains("take no value"), "{error}");
    }

    #[test]
    fn a_missing_doc_comment_is_refused() {
        let error = error_of(
            quote!(),
            quote! {
                async fn search(query: String) -> ToolResult<String> { Ok(query) }
            },
        );
        assert_eq!(
            error,
            "a #[tool] needs a doc comment: it is the description the model reads"
        );
    }

    #[test]
    fn a_type_outside_the_table_is_refused_with_its_name_and_tool_builder() {
        for (ty, name) in [
            (quote!(char), "`char`"),
            (quote!(i128), "`i128`"),
            (quote!(u128), "`u128`"),
            (quote!((String, u32)), "`(String , u32)`"),
            (quote!([u8; 4]), "`[u8 ; 4]`"),
            (
                quote!(HashMap<String, String>),
                "`HashMap<String , String>`",
            ),
            (quote!(Box<String>), "`Box<String>`"),
            (quote!(UtcDateTime), "`UtcDateTime`"),
            (quote!(Recipient), "`Recipient`"),
            (quote!(Email), "`Email`"),
            (quote!(Option<Option<String>>), "`Option<Option<String>>`"),
            (quote!(Vec<Option<String>>), "`Vec<Option<String>>`"),
            (quote!(Vec<Recipient>), "`Recipient`"),
            (quote!(ToolContext), "`ToolContext`"),
        ] {
            let error = error_of(
                quote!(),
                quote! {
                    /// Doc.
                    async fn search(value: #ty) -> ToolResult<String> { Ok(String::new()) }
                },
            );
            assert!(error.contains(name), "{ty}: {error}");
            assert!(error.contains("Tool::builder"), "{ty}: {error}");
        }
    }

    #[test]
    fn the_plain_expansion_writes_the_args_struct_and_the_tool_function() {
        let out = expanded(quote!(), transfer());
        assert!(out.contains("pub struct TransferArgs"), "{out}");
        assert!(out.contains("pub to : String"), "{out}");
        assert!(out.contains("pub amount : u64"), "{out}");
        assert!(
            out.contains("pub fn transfer () -> :: stonetread :: Tool"),
            "{out}"
        );
        assert!(out.contains("async fn __tool_body"), "{out}");
        assert!(out.contains("\"transfer\""), "{out}");
        assert!(out.contains("\"돈을 보낸다.\""), "{out}");
        assert!(
            out.contains("\"required\" : [\"to\" , \"amount\"]"),
            "{out}"
        );
        assert!(
            out.contains("\"minimum\" : :: core :: primitive :: u64 :: MIN"),
            "{out}"
        );
        assert!(!out.contains(". approval ()"), "{out}");
        assert!(!out.contains(". idempotent ()"), "{out}");
        assert!(!out.contains(". gate"), "{out}");
        // D29: the builder, not the positional constructor.
        assert!(
            out.contains(":: stonetread :: Tool :: builder (\"transfer\")"),
            "{out}"
        );
        assert!(out.contains(". description (\"돈을 보낸다.\")"), "{out}");
        assert!(out.contains(". input_schema ("), "{out}");
        assert!(out.contains(". function ("), "{out}");
        assert!(!out.contains("Tool :: function"), "{out}");
    }

    #[test]
    fn options_combine() {
        let out = expanded(
            quote!(approval, gate = checks::transfer_gate, idempotent),
            transfer(),
        );
        assert!(out.contains(". gate ("), "{out}");
        assert!(out.contains("checks :: transfer_gate"), "{out}");
        assert!(out.contains(". approval ()"), "{out}");
        assert!(out.contains(". idempotent ()"), "{out}");
    }

    #[test]
    fn a_tool_without_cx_passes_no_context() {
        let out = expanded(
            quote!(),
            quote! {
                /// 도시의 날씨.
                async fn weather(city: String) -> ToolResult<String> { Ok(city) }
            },
        );
        assert!(out.contains("__tool_body (args . city)"), "{out}");
        assert!(
            out.contains("| _cx : :: stonetread :: ToolContext"),
            "{out}"
        );
    }

    #[test]
    fn optional_parameters_are_left_out_of_required() {
        let out = expanded(
            quote!(),
            quote! {
                /// Doc.
                async fn search(cx: &ToolContext, query: String, limit: Option<u32>) -> ToolResult<String> { Ok(query) }
            },
        );
        assert!(out.contains("\"required\" : [\"query\"]"), "{out}");
        assert!(
            out.contains("\"limit\" : { \"type\" : \"integer\" , \"minimum\" : :: core :: primitive :: u32 :: MIN , \"maximum\" : :: core :: primitive :: u32 :: MAX }"),
            "{out}"
        );
    }

    #[test]
    fn the_description_joins_the_doc_lines_and_trims() {
        let out = expanded(
            quote!(),
            quote! {
                #[doc = " First line."]
                #[doc = ""]
                #[doc = "  Indented."]
                #[doc = " "]
                async fn search(query: String) -> ToolResult<String> { Ok(query) }
            },
        );
        assert!(out.contains("\"First line.\\n\\n Indented.\""), "{out}");
    }

    #[test]
    fn lint_deprecated_and_cfg_attributes_stay_on_the_tool_function() {
        let out = expanded(
            quote!(),
            quote! {
                /// Doc.
                #[deprecated(note = "use new_search")]
                #[allow(clippy::too_many_lines)]
                #[cfg(feature = "search")]
                async fn search(query: String) -> ToolResult<String> { Ok(query) }
            },
        );
        let outer = out.find("fn search ()").unwrap();
        for attr in [
            "# [deprecated (note = \"use new_search\")]",
            "# [allow (clippy :: too_many_lines)]",
        ] {
            let at = out.find(attr).unwrap_or_else(|| panic!("{attr}: {out}"));
            assert!(at < outer, "{attr} goes on the tool function: {out}");
        }
        // `cfg` removes the arguments' struct too.
        let cfg = "# [cfg (feature = \"search\")]";
        assert_eq!(out.matches(cfg).count(), 2, "{out}");
        assert!(
            out.find(cfg).unwrap() < out.find("struct SearchArgs").unwrap(),
            "{out}"
        );
    }

    #[test]
    fn other_attributes_stay_on_the_body() {
        let out = expanded(
            quote!(),
            quote! {
                /// Doc.
                #[tracing::instrument(skip_all)]
                async fn search(query: String) -> ToolResult<String> { Ok(query) }
            },
        );
        let body = out.find("async fn __tool_body").unwrap();
        let instrument = out.find("# [tracing :: instrument (skip_all)]").unwrap();
        let outer = out.find("fn search ()").unwrap();
        assert!(outer < instrument && instrument < body, "{out}");
    }

    #[test]
    fn a_return_type_that_is_not_a_tool_result_is_refused_at_it() {
        for output in [
            quote!(-> String),
            quote!(-> anyhow::Result<String>),
            quote!(-> Result<String, std::io::Error>),
            quote!(-> ToolResult<()>),
            quote!(-> ToolResult<u32>),
            quote!(),
        ] {
            let error = error_of(
                quote!(),
                quote! {
                    /// Doc.
                    async fn search(query: String) #output { todo!() }
                },
            );
            assert!(
                error.starts_with("a #[tool] returns `ToolResult<T>`, where T is `String`"),
                "{output}: {error}"
            );
        }
    }

    #[test]
    fn a_tool_result_and_a_result_with_tool_error_are_taken_and_their_output_converted() {
        for (output, checked) in [
            (
                quote!(-> ToolResult<String>),
                ". map (:: stonetread :: __private :: ToolReturn :: into_output)",
            ),
            (
                quote!(-> stonetread::ToolResult<serde_json::Value>),
                ". map (:: stonetread :: __private :: ToolReturn :: into_output)",
            ),
            (
                quote!(-> Result<&'static str, ToolError>),
                ". map (:: stonetread :: __private :: ToolReturn :: into_output)",
            ),
            (
                quote!(-> ToolResult<ToolOutput>),
                ". map (:: stonetread :: __private :: ToolReturn :: into_output)",
            ),
        ] {
            let out = expanded(
                quote!(),
                quote! {
                    /// Doc.
                    async fn search(query: String) #output { todo!() }
                },
            );
            assert!(out.contains(checked), "{output}: {out}");
        }
    }

    #[test]
    fn unknown_arguments_are_refused() {
        let out = expanded(quote!(), transfer());
        assert!(out.contains("deny_unknown_fields"), "{out}");
        assert!(out.contains("\"additionalProperties\" : false"), "{out}");
        assert!(
            out.contains("expecting = \"an object with the tool's arguments\""),
            "{out}"
        );
    }

    #[test]
    fn a_doc_comment_that_is_not_a_literal_is_built_with_concat() {
        let out = expanded(
            quote!(),
            quote! {
                /// Searches the docs.
                #[doc = include_str!("search.md")]
                async fn search(query: String) -> ToolResult<String> { Ok(query) }
            },
        );
        assert!(
            out.contains("< str > :: trim (:: core :: concat ! (\"Searches the docs.\" , \"\\n\" , include_str ! (\"search.md\")))"),
            "{out}"
        );
    }

    #[test]
    fn floats_are_checked_to_be_finite() {
        let out = expanded(
            quote!(),
            quote! {
                /// Doc.
                async fn book(budget: f32, rate: Option<f64>, prices: Vec<f32>, hours: u8) -> ToolResult<String> { todo!() }
            },
        );
        assert!(out.contains("args . budget . is_finite ()"), "{out}");
        assert!(
            out.contains("args . rate . as_ref () . is_none_or"),
            "{out}"
        );
        assert!(out.contains("args . prices . iter () . all"), "{out}");
        assert!(!out.contains("args . hours . is_finite"), "{out}");
        assert!(
            out.contains("`budget` is not a finite number of its type"),
            "{out}"
        );
    }

    #[test]
    fn each_supported_type_has_its_schema() {
        let integer = |ty: &str| {
            format!(
                "{{ \"type\" : \"integer\" , \"minimum\" : :: core :: primitive :: {ty} :: MIN , \"maximum\" : :: core :: primitive :: {ty} :: MAX }}"
            )
        };
        let mut cases = vec![
            (quote!(String), "{ \"type\" : \"string\" }".to_owned()),
            (quote!(bool), "{ \"type\" : \"boolean\" }".to_owned()),
            (quote!(f32), "{ \"type\" : \"number\" }".to_owned()),
            (quote!(f64), "{ \"type\" : \"number\" }".to_owned()),
            (quote!(serde_json::Value), "{ }".to_owned()),
            (quote!(Value), "{ }".to_owned()),
            (
                quote!(Vec<Vec<u8>>),
                format!(
                    "{{ \"type\" : \"array\" , \"items\" : {{ \"type\" : \"array\" , \"items\" : {} }} }}",
                    integer("u8")
                ),
            ),
            (
                quote!(Option<Vec<String>>),
                "{ \"type\" : \"array\" , \"items\" : { \"type\" : \"string\" } }".to_owned(),
            ),
        ];
        // Every integer type carries its bounds.
        for ty in [
            "i8", "i16", "i32", "i64", "isize", "u8", "u16", "u32", "u64", "usize",
        ] {
            let ident = Ident::new(ty, Span::call_site());
            cases.push((quote!(#ident), integer(ty)));
        }
        for (ty, schema) in cases {
            let out = expanded(
                quote!(),
                quote! {
                    /// Doc.
                    async fn search(value: #ty) -> ToolResult<String> { Ok(String::new()) }
                },
            );
            assert!(
                out.contains(&format!("\"value\" : {schema}")),
                "{ty}: {out}"
            );
        }
    }

    #[test]
    fn the_args_struct_is_named_in_pascal_case() {
        assert_eq!(pascal_case("send_mail"), "SendMail");
        assert_eq!(pascal_case("push"), "Push");
        assert_eq!(pascal_case("memory_read_2"), "MemoryRead2");
        let out = expanded(
            quote!(),
            quote! {
                /// Doc.
                async fn send_mail(to: String) -> ToolResult<String> { Ok(to) }
            },
        );
        assert!(out.contains("struct SendMailArgs"), "{out}");
    }
}
