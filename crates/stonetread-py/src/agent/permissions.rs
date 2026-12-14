//! Read-only views of core's declaration inventory.
use pyo3::prelude::*;
use stonetread::{PermissionInfo, PermissionMode, PermissionSource, RememberInfo};

#[pyclass(frozen, module = "stonetread", name = "PermissionInfo", eq)]
#[derive(PartialEq)]
pub(crate) struct PyPermissionInfo(pub(crate) PermissionInfo);

#[pymethods]
impl PyPermissionInfo {
    #[getter]
    fn name(&self) -> &str {
        &self.0.name
    }

    #[getter]
    fn source(&self) -> &'static str {
        match self.0.source {
            PermissionSource::Tool => "tool",
            PermissionSource::Group(_) => "group",
            PermissionSource::Toolset(_) => "toolset",
            PermissionSource::Skill => "skill",
        }
    }

    #[getter]
    fn source_name(&self) -> &str {
        match &self.0.source {
            PermissionSource::Group(name) | PermissionSource::Toolset(name) => name,
            PermissionSource::Tool | PermissionSource::Skill => &self.0.name,
        }
    }

    #[getter]
    fn mode(&self) -> &'static str {
        match self.0.mode {
            PermissionMode::Open => "open",
            PermissionMode::Approval => "approval",
            PermissionMode::Custom => "custom",
            PermissionMode::Deny => "deny",
            PermissionMode::Undeclared => "undeclared",
        }
    }

    #[getter]
    fn inherited(&self) -> bool {
        self.0.inherited
    }

    #[getter]
    fn trust_read_only_hint(&self) -> bool {
        self.0.trust_read_only_hint
    }

    #[getter]
    fn remember(&self) -> Option<PyRememberInfo> {
        self.0.remember.clone().map(PyRememberInfo)
    }
}

#[pyclass(frozen, module = "stonetread", name = "RememberInfo", eq)]
#[derive(PartialEq)]
pub(crate) struct PyRememberInfo(RememberInfo);

#[pymethods]
impl PyRememberInfo {
    #[getter]
    fn key(&self) -> &str {
        &self.0.key
    }

    #[getter]
    fn upto(&self) -> &'static str {
        self.0.upto.into()
    }

    #[getter]
    fn any_requester(&self) -> bool {
        self.0.any_requester
    }

    #[getter]
    fn expires_in(&self) -> Option<f64> {
        self.0.expires_in.map(crate::convert::secs)
    }

    /// Return candidates for a key. The engine also checks account, requester and scope.
    fn matches_key(&self, key: &str) -> bool {
        self.0.matches_key(key)
    }
}
