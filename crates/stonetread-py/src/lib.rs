//! StoneTread's Python bindings: the extension module `stonetread._native`.
//!
//! The pure Python package `stonetread` (`python/stonetread/`) wraps it: the `Runtime` class,
//! the `@tool` decorator, the records and the exceptions are Python; everything that holds Rust
//! state is a native class here. One tokio runtime per process runs every facade `Runtime`; the
//! application's asyncio loop runs the Python hooks (`bridge`).

mod agent;
mod bridge;
mod convert;
mod definition;
mod errors;
mod files;
mod hooks;
mod messages;
mod policy;
mod provider;
mod question;
mod results;
mod rt;
mod runtime;
mod store;
mod stream;
mod task_graph;
mod tasks;
mod testing;
mod tool;
mod toolset;

use pyo3::prelude::*;

/// Every error code of core, in order (the tests check each has its class).
#[pyfunction]
fn error_codes() -> Vec<&'static str> {
    stonetread::ErrorCode::ALL
        .iter()
        .map(|code| code.as_str())
        .collect()
}

/// The stderr log of the engine's `tracing` output, filtered by `STONETREAD_LOG` (an `EnvFilter`
/// directive; default `warn`; `off` turns it off), unless a global subscriber is set already.
fn install_log() {
    use tracing_subscriber::EnvFilter;
    let (filter, bad) = match std::env::var("STONETREAD_LOG") {
        Ok(directive) => match EnvFilter::try_new(&directive) {
            Ok(filter) => (filter, None),
            Err(error) => (EnvFilter::new("warn"), Some((directive, error))),
        },
        Err(_) => (EnvFilter::new("warn"), None),
    };
    let installed = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init()
        .is_ok();
    if let (true, Some((directive, error))) = (installed, bad) {
        tracing::warn!(%directive, %error, "STONETREAD_LOG is not a filter; logging warnings");
    }
}

#[pymodule(name = "_native", gil_used = false)]
fn native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(rt::check_process, m)?)?;
    install_log();

    m.add_function(wrap_pyfunction!(error_codes, m)?)?;
    m.add_function(wrap_pyfunction!(bridge::claim_home_loop, m)?)?;
    m.add_function(wrap_pyfunction!(bridge::release_home_loop, m)?)?;
    m.add_function(wrap_pyfunction!(bridge::live_runtimes, m)?)?;
    m.add_function(wrap_pyfunction!(bridge::call_soon, m)?)?;
    m.add_function(wrap_pyfunction!(rt::finalize, m)?)?;
    messages::register(m)?;
    files::register(m)?;
    results::register(m)?;
    agent::register(m)?;
    definition::register(m)?;
    policy::register(m)?;
    provider::register(m)?;
    question::register(m)?;
    runtime::register(m)?;
    store::register(m)?;
    stream::register(m)?;
    task_graph::register(m)?;
    tasks::register(m)?;
    testing::register(m)?;
    tool::register(m)?;
    toolset::register(m)?;
    Ok(())
}
