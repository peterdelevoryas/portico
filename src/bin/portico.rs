use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    portico::run_cli().await
}
