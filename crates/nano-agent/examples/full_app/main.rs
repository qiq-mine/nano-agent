//! Runnable end-to-end example: local provider + policy approval + MCP +
//! sub-agent + governed skill + HTTP service path.

mod scenario;

#[tokio::main]
async fn main() {
    if let Err(error) = scenario::run().await {
        eprintln!("full_app failed: {error}");
        std::process::exit(1);
    }
}
