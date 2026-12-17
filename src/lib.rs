pub mod cua;
pub mod diff_page;
pub mod hash;
pub mod mcp;
pub mod policy;
pub mod relay;
pub mod sandbox;
pub mod secret_scan;
pub mod staging;
pub mod store;
pub mod telemetry;

#[derive(Debug)]
pub struct Error(pub u8, pub &'static str);
pub type Result<T> = std::result::Result<T, Error>;

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self(2, "Task or file unavailable")
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self(2, "INVALID_JSON")
    }
}
pub fn setting(name: &str, default: &str) -> Result<std::path::PathBuf> {
    use std::{env, path::PathBuf};
    if let Some(path) = env::var_os(name).filter(|s| !s.is_empty()) {
        return Ok(path.into());
    }
    Ok(PathBuf::from(env::var_os("HOME").ok_or(Error(2, "HOME_UNAVAILABLE"))?).join(default))
}
