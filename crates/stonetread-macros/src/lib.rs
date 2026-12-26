//! StoneTread's attribute macros. Applications use them through the `stonetread` crate
//! (`stonetread::tool`, also in `stonetread::prelude`), never by this crate's name.

use proc_macro::TokenStream;

mod expand;

/// Turns an `async fn` into a tool (api.md "도구").
///
/// The model reads the doc comment as the description. The tool takes its name from
/// the Rust function unless overridden by `#[tool(name = "search")]`.
/// By default the function becomes `fn name() -> stonetread::Tool` with the same
/// visibility. With `#[tool(factory = search_tool)]`, register `search_tool` and
/// keep the original async function. Calling it directly bypasses validation,
/// permissions, approvals and run tracking.
///
/// An optional first `cx: &ToolContext` and any following `Data<T>` parameters
/// are supplied by the runtime. They never appear in the model's input schema.
/// Register each required `T` through `Runtime::builder().data(value)`.
///
/// Named model fields form a `{Name}Args` struct with the original Rust function’s
/// name and visibility. Describe a field with a `///` comment or `#[arg(description = "...")]`.
/// On a plain integer, `#[arg(default = 5, min = 1, max = 100)]` lets the model omit
/// the field and sets inclusive bounds. Each option is independent. Explicit
/// `null` is accepted for `Option<T>` and rejected for a defaulted integer.
///
/// For a custom object, supply a single `input: Input<T>` or `Input(args): Input<T>`
/// after the runtime parameters. Derive `serde::Deserialize` and `schemars::JsonSchema`
/// on `T`. The schema of `T` describes the whole object, the gate receives `&T`,
/// and no `{Name}Args` is generated. Add `#[serde(deny_unknown_fields)]` to objects
/// that should reject extra fields. Use deterministic defaults, including on resume.
///
/// Combine these with `#[tool(approval)]`, `#[tool(gate = path)]` and `#[tool(idempotent)]`.
/// `#[tool(approval(remember = "push:{repo}", upto = "always"))]` offers a reusable
/// approval per repository. Without `upto`, it covers at most this execution scope.
/// Use `#[tool(open)]` to explicitly permit a call, including inside a gated group.
///
/// - **The description** is the doc comment's lines joined, trimmed. A line written as
///   `#[doc = concat!(..)]` or `#[doc = include_str!("search.md")]` is taken as well.
/// - **The types** are read by the last segment of their path: `String`, `bool`, the integer
///   and float types, `Vec<T>`, `Option<T>` and `Value` (`serde_json::Value`, any JSON). An
///   application type named like one of them (its own `enum Value`) is read as that one.
/// - **Integers** carry their type's `minimum` and `maximum` in the schema. A value out of its type's
///   range is refused with a message the model reads. A float that is not finite in its type
///   is refused.
/// - **Named arguments** are validated before permission checks. The tool rejects
///   undeclared properties. A top-level `null` is read as an empty object. The
///   tool's gate and body share the same values, including any applied defaults.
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

/// Groups the `#[tool]` methods of an inherent impl for `.tool_group(service.into_group())`.
///
/// Supply `name`, `description` and either `target = method` or `stateless`.
/// The target method returns a `ToolTarget` for the immutable account and resource
/// used by this instance. Use `stateless` only for tools with no execution target.
/// Each marked method takes `&self` and follows the same input rules as [macro@tool].
/// A method `Ops::refund` with named arguments generates `OpsRefundArgs` for its gate.
///
/// The group shares the service instance across calls. Direct method calls bypass
/// the runtime's validation, permissions and approvals. Use `flat_names = "preserve"`
/// to retain existing public names when moving free functions into a group.
#[proc_macro_attribute]
pub fn toolset(attr: TokenStream, item: TokenStream) -> TokenStream {
    match expand::toolset::expand(attr.into(), item.into()) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

/// Register an asynchronous function as a typed background job with `Jobs::on`.
/// Write `async fn f([cx: JobContext,] event: E) -> JobResult`, where the event is
/// owned, serializable and deserializable. `#[job]` uses the function name and
/// version 1. Override them with `#[job(name = "index", version = 2)]`.
/// `attempts` (default 3) includes the first execution. Set it to 1 to avoid
/// replay after a crash. `timeout_ms` defaults to 30000.
#[proc_macro_attribute]
pub fn job(attr: TokenStream, item: TokenStream) -> TokenStream {
    match expand::job::expand(attr.into(), item.into()) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}
