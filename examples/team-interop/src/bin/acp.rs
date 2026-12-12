//! One scripted team on an ACP stdio connection.
use stonetread::Author;
use team_interop::{acp, demo};
use tokio::io::{self, BufReader};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let runtime = demo::runtime(demo::script()).await?;
    let result = acp::serve(
        &runtime,
        &Author::user("local"),
        BufReader::new(io::stdin()),
        io::stdout(),
    )
    .await;
    runtime.shutdown().await;
    result
}
