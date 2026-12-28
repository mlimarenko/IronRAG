use std::io::{self, Write};

fn main() -> io::Result<()> {
    // The alias is constant. Do not fingerprint the checkout's directory timestamps.
    writeln!(io::stdout().lock(), "cargo:rerun-if-changed=build.rs")?;
    utoipa_config::Config::new().alias_for("Timestamp", "time::OffsetDateTime").write_to_file();
    Ok(())
}
