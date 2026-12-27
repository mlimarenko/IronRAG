//! Emits fingerprints consumed by the backend runtime.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub(crate) const ANSWER_SOURCE_ROOTS: &[&str] = &[
    "src/services/query",
    "src/domains/query.rs",
    "src/domains/query_ir",
    "src/domains/query_ir.rs",
    "src/shared/ast_extraction.rs",
    "src/shared/structural_declarations.rs",
    "src/services/ingest/technical_facts.rs",
    "src/services/ingest/technical_facts",
    "src/infra/postgres/pg_document_store/document_store/chunks.rs",
    "src/services/mcp/access/documents/read.rs",
    "src/agent_runtime/tasks/query_answer.rs",
    "src/integrations/llm/types.rs",
    "src/integrations/llm/response.rs",
    "src/integrations/llm/streaming.rs",
    "src/integrations/llm/gateway_impl.rs",
    "src/integrations/llm/request.rs",
    "src/services/ai_catalog_service/runtime.rs",
    "../../crates/contracts/src/assistant/semantic_verification.rs",
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    utoipa_config::Config::new().alias_for("Timestamp", "time::OffsetDateTime").write_to_file();
    let migrations_dir = Path::new("migrations");
    let mut migration_files = Vec::new();

    collect_sql_files(migrations_dir, &mut migration_files)?;
    migration_files.sort();

    let mut stdout = io::stdout().lock();
    writeln!(stdout, "cargo:rerun-if-changed=build.rs")?;
    writeln!(stdout, "cargo:rerun-if-changed={}", migrations_dir.display())?;

    let mut hasher = Fnv64::default();
    for path in &migration_files {
        writeln!(stdout, "cargo:rerun-if-changed={}", path.display())?;
        let contents = fs::read(path)?;
        hasher.update(path.display().to_string().as_bytes());
        hasher.update(&contents.len().to_le_bytes());
        hasher.update(&contents);
    }

    writeln!(stdout, "cargo:rustc-env=IRONRAG_MIGRATIONS_FINGERPRINT={:016x}", hasher.finish())?;
    let mut files = Vec::new();
    for root in ANSWER_SOURCE_ROOTS {
        collect_answer_sources(Path::new(root), &mut files, &mut stdout)?;
    }
    files.sort();
    writeln!(
        stdout,
        "cargo:rustc-env=IRONRAG_ANSWER_SOURCES_FINGERPRINT={}",
        answer_sources_fingerprint(&files)?
    )?;
    Ok(())
}

pub(crate) fn collect_answer_sources(
    path: &Path,
    files: &mut Vec<PathBuf>,
    output: &mut impl Write,
) -> io::Result<()> {
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    if name == "tests"
        || name.ends_with("_tests")
        || name == "test_support.rs"
        || name == "tests.rs"
        || name.ends_with("_tests.rs")
    {
        return Ok(());
    }
    let kind = fs::symlink_metadata(path)?.file_type();
    if kind.is_symlink() {
        return Err(io::Error::other(format!("unexpected source symlink: {}", path.display())));
    }
    if kind.is_dir() {
        // Watch directories as well as files so additions and removals invalidate the build.
        writeln!(output, "cargo:rerun-if-changed={}", path.display())?;
        for entry in fs::read_dir(path)? {
            collect_answer_sources(&entry?.path(), files, output)?;
        }
    } else if path.extension().is_some_and(|extension| extension == "rs") {
        writeln!(output, "cargo:rerun-if-changed={}", path.display())?;
        files.push(path.to_path_buf());
    }
    Ok(())
}

pub(crate) fn answer_sources_fingerprint(files: &[PathBuf]) -> io::Result<String> {
    let mut hasher = Sha256::new();
    for path in files {
        let name = path.to_string_lossy();
        let contents = fs::read(path)?;
        hasher.update((name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        hasher.update((contents.len() as u64).to_le_bytes());
        hasher.update(contents);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn collect_sql_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), io::Error> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_sql_files(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "sql") {
            files.push(path);
        }
    }
    Ok(())
}

#[derive(Default)]
struct Fnv64(u64);

impl Fnv64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    fn update(&mut self, bytes: &[u8]) {
        if self.0 == 0 {
            self.0 = Self::OFFSET_BASIS;
        }
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
    }

    const fn finish(self) -> u64 {
        if self.0 == 0 { Self::OFFSET_BASIS } else { self.0 }
    }
}
