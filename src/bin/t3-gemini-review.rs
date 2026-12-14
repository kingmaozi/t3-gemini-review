use serde_json::json;
use std::process::ExitCode;
use t3_gemini_review::relay;
fn main() -> ExitCode {
    match relay::execute(std::env::args().skip(1)) {
        Ok((code, value)) => {
            println!("{value:#}");
            ExitCode::from(code)
        }
        Err(e) => {
            eprintln!("{}", json!({"error":e.1}));
            ExitCode::from(e.0)
        }
    }
}
