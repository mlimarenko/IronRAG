fn main() {
    utoipa_config::Config::new().alias_for("Timestamp", "time::OffsetDateTime").write_to_file();
}
