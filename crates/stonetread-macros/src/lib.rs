//! StoneTread's attribute macros. Applications use them through the `stonetread` crate
//! (`stonetread::tool`, also in `stonetread::prelude`), never by this crate's name.

use proc_macro::TokenStream;

mod expand;

/// Turns an `async fn` into a tool (api.md "도구").
///
/// The doc comment is the description the model reads; the function's name is the tool's name;
/// each parameter after an optional first `cx: &ToolContext` is a property of the input schema.
/// The function is replaced by `fn name() -> stonetread::Tool` with the same visibility, and a
/// struct `{Name}Args` of the arguments is written beside it.
///
/// For a custom object, supply a single `input: Input<T>` or `Input(args): Input<T>`
/// after the optional context. Derive `serde::Deserialize` and `schemars::JsonSchema`
/// on `T`. The schema of `T` describes the whole object, the gate receives `&T`,
/// and no `{Name}Args` is generated. Add `#[serde(deny_unknown_fields)]` to objects
/// that should reject extra fields. Use deterministic defaults, including on resume.
///
/// Options, combinable: `#[tool(approval)]`, `#[tool(gate = path)]`, `#[tool(idempotent)]`.
///
/// - **The description** is the doc comment's lines joined, trimmed. A line written as
///   `#[doc = concat!(..)]` or `#[doc = include_str!("search.md")]` is taken as well.
/// - **The types** are read by the last segment of their path: `String`, `bool`, the integer
///   and float types, `Vec<T>`, `Option<T>` and `Value` (`serde_json::Value`, any JSON). An
///   application type named like one of them (its own `enum Value`) is read as that one.
/// - **Integers** carry their type's `minimum` and `maximum` in the schema. A value out of its type's
///   range is refused with a message the model reads. A float that is not finite in its type
///   is refused.
/// - **The arguments** are an object with only the tool's properties: an unknown property is
///   refused, and the message names it and the properties the tool takes. A tool without
///   parameters takes `null` as well as `{}`.
/// - **The return type** is `ToolResult<T>` (or `Result<T, ToolError>`), where `T` is
///   `String`, `&'static str`, `serde_json::Value` or `ToolOutput`.
/// - **Attributes** the application writes on the function (`#[deprecated]`, `#[allow(..)]`,
///   `#[cfg(..)]`) stay on the function it calls (`fn name() -> Tool`).
#[proc_macro_attribute]
pub fn tool(attr: TokenStream, item: TokenStream) -> TokenStream {
    match expand::expand(attr.into(), item.into()) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}
