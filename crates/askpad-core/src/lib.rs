//! Requests, collections, variables and HTTP for askpad. Contains no UI code.

pub mod built_ins;
pub mod bundle;
pub mod capture;
pub mod certificates;
pub mod codegen;
pub mod cookies;
pub mod decode;
pub mod deletion;
pub mod document;
pub mod export;
mod files;
pub mod filter;
pub mod folding;
pub mod history;
pub mod http;
pub mod import;
pub mod json;
pub mod key_store;
pub mod library;
pub mod local;
pub mod locate;
pub mod log;
pub mod model;
pub mod oauth;
pub mod picture;
pub mod prepare;
pub mod proxy;
pub mod resolve;
pub mod sent;
pub mod socket;
mod sse;
pub mod state;
pub mod storage;
pub mod stream;
pub mod sync;
pub mod trash;
pub mod typed;
pub mod updates;
pub mod url;
pub mod variables;
pub mod vault;

/// Release version. The release workflow sets `ASKPAD_VERSION` from the git tag;
/// other builds fall back to the version in `Cargo.toml`.
pub const VERSION: &str = match option_env!("ASKPAD_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

#[cfg(test)]
mod tests {
    use super::VERSION;

    #[test]
    fn version_has_three_numeric_parts() {
        let parts: Vec<_> = VERSION.split('.').map(str::parse::<u32>).collect();
        assert_eq!(parts.len(), 3, "unexpected version {VERSION}");
        assert!(
            parts.iter().all(Result::is_ok),
            "unexpected version {VERSION}"
        );
    }
}
