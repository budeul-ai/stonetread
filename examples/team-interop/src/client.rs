//! Minimal JSON-RPC caller for the loopback example.
use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

pub struct Client {
    http: reqwest::Client,
    origin: String,
    token: String,
}

impl Client {
    pub fn new(addr: SocketAddr, token: &str) -> Result<Self> {
        ensure!(addr.ip().is_loopback(), "expected a loopback address");
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            http,
            origin: format!("http://{addr}"),
            token: token.into(),
        })
    }

    pub async fn card(&self) -> Result<Value> {
        Ok(self
            .http
            .get(format!("{}{}", self.origin, super::CARD))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    /// Returns the complete JSON-RPC reply so callers can inspect protocol errors.
    pub async fn call(&self, id: u64, method: &str, params: Value) -> Result<Value> {
        let body: Value = self
            .http
            .post(format!("{}/rpc", self.origin))
            .bearer_auth(&self.token)
            .header("A2A-Version", "1.0")
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(
            body["jsonrpc"] == "2.0" && body["id"] == id,
            "unexpected reply"
        );
        Ok(body)
    }
}
