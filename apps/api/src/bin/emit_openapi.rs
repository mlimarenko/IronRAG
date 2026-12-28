//! `make openapi-emit` writes the SDK input and the frontend's public copy.
//! The HTTP handler builds the same `ApiDoc` with the configured server URL.

use ironrag_backend::openapi::ApiDoc;
use std::io::Write;
use utoipa::OpenApi;

fn main() -> anyhow::Result<()> {
    ironrag_backend::bind_release_identity!();
    let yaml = ApiDoc::openapi().to_yaml()?;
    std::io::stdout().write_all(yaml.as_bytes())?;
    Ok(())
}
