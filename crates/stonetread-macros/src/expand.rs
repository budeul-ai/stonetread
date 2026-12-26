//! The expansion of `#[tool]` (api.md "도구", "`#[tool]`이 만드는 것").

mod approval;
mod arguments;
pub(crate) mod job;
pub(crate) mod toolset;

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{
    Attribute, Error, Expr, ExprLit, GenericArgument, Ident, ItemFn, Lit, Meta, PathArguments,
    Token, Type, Visibility,
};

// Cargo permits renaming the SDK dependency. Inside the SDK itself (and in the
// expansion tests), use its existing `extern crate self as stonetread` path.
fn sdk_crate() -> Ident {
    match proc_macro_crate::crate_name("stonetread") {
        Ok(proc_macro_crate::FoundCrate::Name(name)) => {
            syn::parse_str(&name).unwrap_or_else(|_| Ident::new_raw(&name, Span::call_site()))
        }
        _ => format_ident!("stonetread"),
    }
}

/// Where a developer goes when a type is not one `#[tool]` describes.
const FUNCTION_HINT: &str = "write the tool with `Tool::builder(name).description(text).input_schema(schema).function(f)` and its schema by hand";

/// The options of `#[tool(..)]`.
#[derive(Default)]
struct Options {
    approval: Option<approval::Approval>,
    open: bool,
    idempotent: bool,
    gate: Option<syn::Path>,
    name: Option<syn::LitStr>,
    factory: Option<Ident>,
}

/// One model parameter: its name and type, and its schema as `json!` input.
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
pub(crate) fn expand(attr: TokenStream, item: TokenStream) -> syn::Result<TokenStream> {
    let options = parse_options(attr)?;
    let sdk = sdk_crate();
    let mut body: ItemFn = syn::parse2(item)?;
    let ToolBinding {
        definition,
        expression,
        ..
    } = bind(&mut body.sig, &body.attrs, &body.vis, &options, None)?;
    let (outer_attrs, body_attrs): (Vec<_>, Vec<_>) =
        body.attrs.iter().cloned().partition(stays_outside);
    let vis = body.vis.clone();
    let name = options.factory.as_ref().unwrap_or(&body.sig.ident).clone();
    let lint: Attribute =
        syn::parse_quote!(#[allow(clippy::unused_async, clippy::too_many_arguments)]);
    let (original_item, inner_item) = if options.factory.is_some() {
        if body.sig.ident.unraw() == name.unraw() {
            return Err(Error::new(
                name.span(),
                "the factory needs a different name from the async function",
            ));
        }
        body.attrs.push(lint);
        (quote!(#body), TokenStream::new())
    } else {
        body.attrs = vec![lint];
        body.attrs.extend(body_attrs);
        body.vis = Visibility::Inherited;
        body.sig.ident = body_ident();
        (TokenStream::new(), quote!(#body))
    };
    Ok(quote! {
        #definition
        #original_item
        #(#outer_attrs)*
        #[must_use]
        #vis fn #name() -> ::#sdk::Tool {
            #inner_item
            #expression
        }
    })
}

fn body_ident() -> Ident {
    Ident::new("__tool_body", Span::mixed_site())
}

struct ToolBinding {
    definition: TokenStream,
    expression: TokenStream,
    name: String,
}

/// A free function and a method share all the model-facing and typed argument handling.
/// Only the method captures an Arc and needs a receiver when calling the original code.
#[allow(clippy::too_many_lines)]
fn bind(
    sig: &mut syn::Signature,
    attrs: &[Attribute],
    vis: &Visibility,
    options: &Options,
    owner: Option<&Ident>,
) -> syn::Result<ToolBinding> {
    check_signature(sig, owner.is_some())?;
    let output = tool_output(sig)?;
    let arguments::Signature {
        takes_cx,
        data,
        input,
        parameters,
    } = arguments::read(sig)?;
    let original = &sig.ident;
    let doc_attrs: Vec<_> = attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .collect();
    let cfg_attrs = attrs.iter().filter(|attr| attr.path().is_ident("cfg"));
    let description = description(&doc_attrs).ok_or_else(|| {
        Error::new(
            original.span(),
            "a #[tool] needs a doc comment: it is the description the model reads",
        )
    })?;
    let description = match description {
        Description::Text(text) => quote! { #text },
        Description::Built(tokens) => tokens,
    };

    let rust_name = original.unraw().to_string();
    let tool_name = options
        .name
        .as_ref()
        .map_or_else(|| rust_name.clone(), syn::LitStr::value);
    let prefix = owner.map_or_default(|ident| ident.unraw().to_string());
    let args_name = format_ident!(
        "{}{}Args",
        prefix,
        pascal_case(&rust_name),
        span = original.span()
    );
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

    let sdk = sdk_crate();
    // Locals of the generated code: hygienic, so they never meet the application's names.
    let cx = Ident::new(
        if takes_cx || !data.is_empty() {
            "cx"
        } else {
            "_cx"
        },
        Span::mixed_site(),
    );
    let args = Ident::new(
        if input.is_none() && parameters.is_empty() {
            "_args"
        } else {
            "args"
        },
        Span::mixed_site(),
    );

    let service = toolset::service_ident();
    let body_name = if owner.is_some() {
        quote!(Self::#original)
    } else if options.factory.is_some() {
        quote!(#original)
    } else {
        let ident = body_ident();
        quote!(#ident)
    };
    let receiver = owner.map(|_| quote!(&#service,));
    let clone_service = owner.map(|_| quote!(let #service = ::std::sync::Arc::clone(&#service);));
    let passed_cx = takes_cx.then(|| quote! { &#cx, });
    let dependencies = data.iter().map(|ty| quote! { .requires_data::<#ty>() });
    let injected = data
        .iter()
        .map(|ty| quote! { ::#sdk::Data::<#ty>::from_context(&#cx)? });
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
                return ::core::result::Result::Err(::#sdk::ToolError::new(#refused));
            }
        })
    });

    // The result type must be one a tool returns: `ToolReturn::into_output`, spanned at the
    // return type, is the one place a wrong type is reported.
    let into_output = quote_spanned! { output.span()=>
        .map(::#sdk::__private::ToolReturn::into_output)
    };

    let approval = options
        .approval
        .as_ref()
        .map(|policy| policy.tool(input.is_none().then_some(&parameters[..])))
        .transpose()?;
    let open = options.open.then(|| quote!(.open()));
    let idempotent = options.idempotent.then(|| quote! { .idempotent() });
    let gate = options.gate.as_ref().map_or_else(
        || quote! { ::core::option::Option::None },
        |path| quote_spanned! { path.span()=> ::core::option::Option::Some(#path) },
    );
    let (args_type, model_inputs) = if let Some(ty) = &input {
        (quote!(::#sdk::Input<#ty>), quote!(#args))
    } else {
        (quote!(#args_name), quote!(#(#passed),*))
    };
    let invoke = quote! {
        move |#cx: ::#sdk::ToolContext, #args: #args_type| {
            #clone_service
            async move {
                #body_name(#receiver #passed_cx #(#injected,)* #model_inputs).await #into_output
            }
        }
    };
    let (definition, binding) = if input.is_some() {
        (TokenStream::new(), quote!(.input_function(#gate, #invoke)))
    } else {
        let serde_path = format!("::{sdk}::__private::serde");
        (
            quote! {
                #(#cfg_attrs)*
                #[doc = #args_doc]
                #[derive(
                    ::core::fmt::Debug,
                    ::core::clone::Clone,
                    ::#sdk::__private::serde::Deserialize,
                )]
                #[serde(
                    crate = #serde_path,
                    deny_unknown_fields,
                    expecting = "an object with the tool's arguments"
                )]
                #vis struct #args_name {
                    #(#fields,)*
                }
            },
            quote! {
                .input_schema(::#sdk::__private::serde_json::json!({
                    "type": "object",
                    "properties": { #(#properties),* },
                    "required": [ #(#required),* ],
                    "additionalProperties": false
                }))
                .named_function::<#args_name, _, _>(
                    #gate,
                    |#args: &#args_name| {
                        #(#finite)*
                        ::core::result::Result::Ok(())
                    },
                    #invoke,
                )
            },
        )
    };
    let expression = quote! {
        ::#sdk::Tool::builder(#tool_name)
            .description(#description)
            #binding
            #(#dependencies)*
            #open
            #approval
            #idempotent
    };
    Ok(ToolBinding {
        definition,
        expression,
        name: tool_name,
    })
}

/// The `T` of the function's `ToolResult<T>` (or `Result<T, ToolError>`); anything else is one
/// error at the return type that says what a tool returns.
fn tool_output(sig: &syn::Signature) -> syn::Result<Type> {
    const RETURNS: &str = "a #[tool] returns `ToolResult<T>`, where T is `String`, `&'static str`, `serde_json::Value` or `ToolOutput`; fail with `Err(ToolError::new(..))`";
    let syn::ReturnType::Type(_, ty) = &sig.output else {
        return Err(Error::new(sig.ident.span(), RETURNS));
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

/// Each option may occur at most once.
fn parse_options(attr: TokenStream) -> syn::Result<Options> {
    let metas = Punctuated::<Meta, Token![,]>::parse_terminated.parse2(attr)?;
    let mut options = Options::default();
    for meta in metas {
        let path = meta.path();
        if path.is_ident("approval") {
            if options.approval.is_some() {
                return Err(repeated(&meta));
            }
            options.approval = Some(approval::Approval::from_meta(meta)?);
        } else if path.is_ident("open") || path.is_ident("idempotent") {
            let Meta::Path(_) = meta else {
                return Err(Error::new(
                    meta.span(),
                    "`open` and `idempotent` take no value",
                ));
            };
            let flag = if path.is_ident("open") {
                &mut options.open
            } else {
                &mut options.idempotent
            };
            if *flag {
                return Err(repeated(&meta));
            }
            *flag = true;
        } else if path.is_ident("name") {
            let Meta::NameValue(pair) = &meta else {
                return Err(Error::new_spanned(&meta, "expected name = \"tool_name\""));
            };
            let Expr::Lit(ExprLit {
                lit: Lit::Str(name),
                ..
            }) = &pair.value
            else {
                return Err(Error::new_spanned(
                    &pair.value,
                    "expected a string literal for the tool name",
                ));
            };
            if name.value().trim().is_empty() {
                return Err(Error::new_spanned(name, "the tool name cannot be empty"));
            }
            if options.name.replace(name.clone()).is_some() {
                return Err(repeated(&meta));
            }
        } else if path.is_ident("factory") {
            let Meta::NameValue(pair) = &meta else {
                return Err(Error::new_spanned(&meta, "expected factory = tool_factory"));
            };
            let ident = match &pair.value {
                Expr::Path(expr) => expr.path.get_ident(),
                _ => None,
            }
            .ok_or_else(|| {
                Error::new_spanned(&pair.value, "expected a plain identifier for the factory")
            })?;
            if options.factory.replace(ident.clone()).is_some() {
                return Err(repeated(&meta));
            }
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
                    "unknown #[tool] option `{}`: expected `open`, `approval`, `gate = path`, `idempotent`, `name` or `factory`",
                    quote!(#path).to_string().replace(' ', "")
                ),
            ));
        }
    }
    if options.open && (options.gate.is_some() || options.approval.is_some()) {
        return Err(Error::new(
            Span::call_site(),
            "open cannot be combined with approval or gate",
        ));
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

fn check_signature(sig: &syn::Signature, method: bool) -> syn::Result<()> {
    if sig.asyncness.is_none() {
        return Err(Error::new(
            sig.fn_token.span(),
            "a #[tool] must be an `async fn`",
        ));
    }
    if method {
        if !sig
            .receiver()
            .is_some_and(|r| matches!(r.kind, syn::ReceiverKind::Reference(_, _, None)))
        {
            return Err(Error::new_spanned(
                &sig.inputs,
                "a #[toolset] method must take `&self` first",
            ));
        }
    } else if let Some(receiver) = sig.receiver() {
        return Err(Error::new(
            receiver.span(),
            "a #[tool] cannot be a method outside a #[toolset] impl",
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
fn schema(ty: &Type, opts: &arguments::Attributes) -> syn::Result<TokenStream> {
    let description = &opts.description;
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
                "String" if bare => Ok(quote! { { #description "type": "string" } }),
                "bool" if bare => Ok(quote! { { #description "type": "boolean" } }),
                // Every integer type carries its bounds.
                "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize"
                    if bare =>
                {
                    Ok(opts.integer(ident))
                }
                "f32" | "f64" if bare => Ok(quote! { { #description "type": "number" } }),
                "Value" if bare => Ok(quote! { {#description} }),
                "Vec" => {
                    let inner = single_argument(path).ok_or_else(|| unsupported(ty))?;
                    if matches!(strip(inner), Type::Path(inner) if last_ident(inner).as_deref() == Some("Option"))
                    {
                        return Err(unsupported(ty));
                    }
                    let items = schema(inner, &arguments::Attributes::default())?;
                    Ok(quote! { { #description "type": "array", "items": #items } })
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
    fn public_name_factory_and_rust_args_are_independent() {
        let out = expanded(
            quote!(name = "search", factory = register_search, gate = check),
            quote! {
                /// Search.
                pub async fn search_minutes(
                    cx: &ToolContext,
                    shop: Data<Shop>,
                    index: stonetread::Data<SearchIndex>,
                    /// Text to find.
                    query: String,
                    #[arg(description = "Result count", default = 5, min = 1, max = 100)]
                    limit: usize,
                ) -> ToolResult<String> { Ok(query) }
            },
        );
        for token in [
            "pub async fn search_minutes",
            "pub fn register_search ()",
            "Tool :: builder (\"search\")",
            "pub struct SearchMinutesArgs",
            "\"description\" : \"Text to find.\"",
            "\"description\" : \"Result count\"",
            "\"required\" : [\"query\"]",
            "\"default\"",
            ". requires_data :: < Shop >",
            ". requires_data :: < SearchIndex >",
            "Data :: < Shop > :: from_context (& cx)",
            "Option :: Some (check)",
        ] {
            assert!(out.contains(token), "{token} in {out}");
        }
        for token in [
            "# [arg",
            "pub shop",
            "pub index",
            "pub cx",
            "struct SearchArgs",
        ] {
            assert!(!out.contains(token), "{token} in {out}");
        }
    }

    #[test]
    fn typed_input_can_follow_injected_data() {
        let out = expanded(
            quote!(),
            quote! {
                /// Tool.
                async fn search(shop: Data<Shop>, Input(q): Input<Query>) -> ToolResult<String> { Ok(q.text) }
            },
        );
        assert!(out.contains(". input_function ("), "{out}");
        assert!(out.contains("from_context (& cx) ? , args"), "{out}");
        assert!(!out.contains("pub shop"), "{out}");
    }

    #[test]
    fn name_and_factory_need_one_value_of_the_right_kind() {
        for (attrs, expected) in [
            (quote!(name = 42), "string literal"),
            (quote!(name = " "), "cannot be empty"),
            (quote!(name = "a", name = "b"), "given twice"),
            (quote!(factory = transfer), "different name"),
            (quote!(factory = module::make), "plain identifier"),
            (quote!(factory = a, factory = b), "given twice"),
        ] {
            assert!(error_of(attrs, transfer()).contains(expected), "{expected}");
        }
    }

    #[test]
    fn integer_literals_cover_signed_minimum_and_unsigned_maximum() {
        let out = expanded(
            quote!(),
            quote! {
                /// Tool.
                async fn narrow(
                    #[arg(min = -128, default = -1, max = 0)] small: i8,
                    #[arg(default = -9223372036854775808)] least: i64,
                    #[arg(max = 18446744073709551615u64)] big: u64
                ) -> ToolResult<String> { todo!() }
            },
        );
        assert!(out.contains("\"required\" : [\"big\"]"), "{out}");
        assert!(out.contains("18446744073709551615"), "{out}");
        assert!(out.contains("9223372036854775808"), "{out}");
    }

    #[test]
    fn invalid_argument_options_are_diagnosed_at_expansion() {
        for (inputs, expected) in [
            (quote!(#[arg(default = 1)] cx: &ToolContext), "model fields"),
            (quote!(#[arg(min = 1)] q: Input<Query>), "model fields"),
            (quote!(#[arg(max = 1)] db: Data<Db>), "model fields"),
            (quote!(query: String, db: Data<Db>), "must precede"),
            (quote!(db: Data), "one application type"),
            (
                quote!(#[arg(default = 1)] size: Option<u32>),
                "plain integer",
            ),
            (quote!(#[arg(min = 1)] size: Vec<u32>), "plain integer"),
            (quote!(#[arg(max = 1)] size: f64), "plain integer"),
            (quote!(#[arg(default = 1)] size: String), "plain integer"),
            (quote!(#[arg(min = -1)] n: u32), "out of range"),
            (quote!(#[arg(default = 256)] n: u8), "out of range"),
            (quote!(#[arg(min = -129)] n: i8), "out of range"),
            (quote!(#[arg(max = 3, min = 4)] n: u16), "cannot be less"),
            (quote!(#[arg(default = -9, min = 1)] n: i16), "outside"),
            (quote!(#[arg(default = 9, max = 7)] n: u16), "outside"),
            (quote!(#[arg(default = f())] n: u16), "integer literal"),
            (quote!(#[arg(min = 1, min = 2)] n: u16), "twice"),
            (quote!(#[arg(max = 1)] #[arg(max = 2)] n: u16), "twice"),
            (quote!(#[arg(step = 1)] n: u16), "expected one of"),
            (quote!(#[arg(description = 1)] n: u16), "string literal"),
            (
                quote!(#[doc = "A"] #[arg(description = "B")] n: u16),
                "one description",
            ),
        ] {
            let error = error_of(
                quote!(),
                quote! {
                    /// Tool.
                    async fn search(#inputs) -> ToolResult<String> { todo!() }
                },
            );
            assert!(error.contains(expected), "{error} for {inputs}");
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
    fn approval_declarations_reject_conflicts_unknown_fields_and_bad_durations() {
        for options in [
            quote!(approval(remember = "a:{missing}")),
            quote!(open, approval),
            quote!(open, gate = gate),
            quote!(approval(remember, remember)),
            quote!(approval(remember, upto = "global")),
            quote!(approval(any_requester)),
            quote!(approval(expires_in = "1day")),
            quote!(approval(expires_in = "0d")),
            quote!(approval(expires_in = "18446744073709551615h")),
            quote!(approval(unknown)),
        ] {
            assert!(expand(options, transfer()).is_err());
        }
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
        assert!(out.contains(". named_function ::"), "{out}");
        assert!(!out.contains("Tool :: function"), "{out}");
    }

    #[test]
    fn options_combine() {
        let out = expanded(
            quote!(approval, gate = checks::transfer_gate, idempotent),
            transfer(),
        );
        assert!(
            out.contains("Option :: Some (checks :: transfer_gate)"),
            "{out}"
        );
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
