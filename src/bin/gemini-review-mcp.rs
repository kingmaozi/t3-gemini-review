use std::io;
fn main() -> io::Result<()> {
    t3_gemini_review::mcp::serve(io::stdin().lock(), io::stdout().lock())
}
