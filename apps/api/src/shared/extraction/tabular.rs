use std::{ffi::OsStr, io::Cursor, path::Path};

use anyhow::{Context, Result};
use calamine::{Data, Range, Reader, Sheets, Table, Xlsx};
use zip::ZipArchive;

use crate::shared::extraction::{
    ExtractionOutput, ExtractionSourceMetadata, RawExtractionPage, build_text_layout,
    file_extract::ExtractionFailureClass, table_markdown::render_markdown_table,
};

/// ZIP local-file-header magic (`PK\x03\x04`): OOXML (`xlsx`, `xlsb`) and ODF
/// (`ods`) workbooks are ZIP containers.
const ZIP_CONTAINER_MAGIC: [u8; 4] = [b'P', b'K', 0x03, 0x04];
/// OLE2 compound-file magic: legacy `.xls` workbooks are OLE containers.
const OLE_CONTAINER_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
/// The most a workbook container may declare in uncompressed member bytes
/// before the bytes are refused unopened. A ZIP bomb stays small in transfer
/// form, so the bound is on the declared expansion: uploads are already
/// capped in megabytes by `upload_max_size_mb`, and a workbook that expands
/// beyond a gibibyte is not something this path will decompress. The refusal
/// is operational — a bigger bound or a different attempt could still read
/// it — and never a content verdict.
const MAX_WORKBOOK_UNCOMPRESSED_BYTES: u64 = 1 << 30;

#[derive(Debug, thiserror::Error)]
pub enum TabularExtractError {
    #[error("{0}")]
    Decode(anyhow::Error),
    #[error("{0}")]
    Parse(anyhow::Error),
    #[error("{0}")]
    Workbook(anyhow::Error),
}

impl TabularExtractError {
    /// The verdict the extraction producer hands to the upload gate. Only a
    /// delimited-text byte verdict (undecodable bytes or a parser failure on
    /// proven text) can prove the payload unsupported; a workbook backend
    /// failure says nothing conclusive about the bytes and is operational.
    pub const fn failure_class(&self) -> ExtractionFailureClass {
        match self {
            Self::Decode(_) | Self::Parse(_) => ExtractionFailureClass::ContentInvalid,
            Self::Workbook(_) => ExtractionFailureClass::OperationalTerminal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabularFormat {
    Csv,
    Tsv,
    Xls,
    Xlsx,
    Xlsb,
    Ods,
}

impl TabularFormat {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Xls => "xls",
            Self::Xlsx => "xlsx",
            Self::Xlsb => "xlsb",
            Self::Ods => "ods",
        }
    }

    const fn is_delimited(self) -> bool {
        matches!(self, Self::Csv | Self::Tsv)
    }
}

#[derive(Debug, Clone)]
struct ExtractedTable {
    sheet_name: String,
    table_name: Option<String>,
    caption: Option<String>,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    header_policy: String,
    source_kind: String,
}

impl ExtractedTable {
    fn column_count(&self) -> usize {
        self.headers.len().max(self.rows.iter().map(Vec::len).max().unwrap_or(0))
    }

    const fn row_count(&self) -> usize {
        self.rows.len()
    }
}

#[derive(Debug, Clone)]
struct InferredTabularShape {
    caption: Option<String>,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    header_policy: String,
}

pub fn extract_tabular(
    file_name: Option<&str>,
    mime_type: Option<&str>,
    file_bytes: &[u8],
    native: Option<&crate::integrations::extraction_protocol::Extraction>,
) -> std::result::Result<ExtractionOutput, TabularExtractError> {
    let format = select_tabular_format(file_name, mime_type, file_bytes);
    let mut warnings = Vec::new();
    let tables = if format == TabularFormat::Xlsx {
        extract_workbook_tables(format, file_bytes, &mut warnings)
            .map_err(TabularExtractError::Workbook)?
    } else {
        let native = native.ok_or_else(|| {
            TabularExtractError::Workbook(anyhow::anyhow!("child tabular extraction required"))
        })?;
        project_native_tables(format, file_name, native)?
    };

    let mut paragraph_lines = Vec::new();
    for (index, table) in tables.iter().enumerate() {
        if index > 0 {
            paragraph_lines.push(String::new());
        }
        paragraph_lines.push(format!("# {}", table.sheet_name.trim()));
        if let Some(table_name) =
            table.table_name.as_deref().filter(|value| !value.trim().is_empty())
        {
            paragraph_lines.push(format!("## {}", table_name.trim()));
        }
        if let Some(caption) = table.caption.as_deref().filter(|value| !value.trim().is_empty()) {
            paragraph_lines.push(format!("Caption: {}", caption.trim()));
        }
        if let Some(markdown) = render_markdown_table(&table.headers, &table.rows) {
            paragraph_lines.extend(markdown.lines().map(str::to_string));
        }
    }

    let layout =
        build_text_layout(&[RawExtractionPage { page_number: None, lines: paragraph_lines }]);

    Ok(ExtractionOutput {
        extraction_kind: "tabular_text".into(),
        content_text: layout.content_text,
        page_count: None,
        warnings,
        source_metadata: ExtractionSourceMetadata {
            source_format: format.as_str().to_string(),
            page_count: None,
            line_count: i32::try_from(layout.structure_hints.lines.len()).unwrap_or(i32::MAX),
        },
        structure_hints: layout.structure_hints,
        source_map: serde_json::json!({
            "tabular_format": format.as_str(),
            "sheet_count": tables.iter().map(|table| table.sheet_name.as_str()).collect::<std::collections::BTreeSet<_>>().len(),
            "table_count": tables.len(),
            "tables": tables.iter().map(|table| serde_json::json!({
                "sheetName": table.sheet_name,
                "tableName": table.table_name,
                "caption": table.caption,
                "rowCount": table.row_count(),
                "columnCount": table.column_count(),
                "headerPolicy": table.header_policy,
                "sourceKind": table.source_kind,
            })).collect::<Vec<_>>(),
            "delimiter": match format {
                TabularFormat::Csv => Some(","),
                TabularFormat::Tsv => Some("\\t"),
                _ => None,
            },
        }),
        provider_kind: None,
        model_name: None,
        usage_json: serde_json::json!({}),
        extracted_images: Vec::new(),
    })
}

/// Selects the tabular parser from the payload, not from a declared name alone.
///
/// A workbook container signature is authoritative: bytes that are provably a
/// ZIP or OLE2 archive are opened by the workbook backend even when the
/// extension or MIME claims CSV/TSV. Otherwise a real `table.csv` (as web
/// ingest synthesizes from `Content-Type: text/csv`) carrying workbook bytes
/// would be decoded as UTF-8 text and wrongly reported as invalid content.
/// Without a container, a declared extension, then a declared MIME decide.
///
/// The trailing UTF-8 sniff / unknown-binary workbook attempt is the total
/// fallback for a direct [`extract_tabular`] call whose bytes carry neither a
/// container signature nor any declared tabular metadata. Upload admission
/// never produces that combination: it routes to the tabular parser only for a
/// declared tabular name/MIME or for a recognised container, so this branch is
/// reached only through the public entry point. A UTF-8 payload is delimited
/// text; anything else is attempted as a workbook, where the backend's refusal
/// is an operational fault, never [`TabularExtractError::Decode`] or
/// [`TabularExtractError::Parse`].
fn select_tabular_format(
    file_name: Option<&str>,
    mime_type: Option<&str>,
    file_bytes: &[u8],
) -> TabularFormat {
    if let Some(container) = workbook_container_format(file_bytes) {
        return container;
    }
    if let Some(format) = declared_extension_format(file_name) {
        return format;
    }
    if let Some(format) = declared_mime_format(mime_type) {
        // Browsers label CSV exports as `application/vnd.ms-excel`; when the
        // bytes are plain UTF-8 text that is a CSV, not an OLE workbook.
        if format == TabularFormat::Xls && std::str::from_utf8(file_bytes).is_ok() {
            return TabularFormat::Csv;
        }
        return format;
    }
    if std::str::from_utf8(file_bytes).is_ok() {
        return TabularFormat::Csv;
    }
    TabularFormat::Xlsx
}

/// Whether the declared file name carries a tabular extension. This is the
/// canonical membership test: `file_extract::kind` derives its spreadsheet
/// classification from it instead of keeping a second extension list.
pub(crate) fn is_tabular_extension(file_name: Option<&str>) -> bool {
    declared_extension_format(file_name).is_some()
}

/// Whether the declared MIME type is a tabular one. Canonical sibling of
/// [`is_tabular_extension`], used by `file_extract::kind` membership.
pub(crate) fn is_tabular_mime_type(mime_type: Option<&str>) -> bool {
    declared_mime_format(mime_type).is_some()
}

/// Whether the bytes carry a workbook container signature (ZIP or OLE2). The
/// signature is shared by every ZIP-based OOXML/ODF archive, so a caller must
/// keep an explicitly declared non-text document kind (PDF, image, DOCX, PPTX,
/// spreadsheet) on its own route and consult this only when the declared kind
/// is text-like, generic binary, or absent.
pub(crate) fn has_workbook_container_signature(file_bytes: &[u8]) -> bool {
    workbook_container_format(file_bytes).is_some()
}

/// The workbook container the bytes are, if any. ZIP is the default for the
/// OOXML/ODF families; OLE2 is the legacy `.xls` compound file.
fn workbook_container_format(file_bytes: &[u8]) -> Option<TabularFormat> {
    if file_bytes.starts_with(&ZIP_CONTAINER_MAGIC) {
        // A corrupt central directory remains a container-level operational
        // refusal in the XLSX owner; it must never be decoded as delimited text.
        if let Ok(archive) = ZipArchive::new(Cursor::new(file_bytes)) {
            let names = archive
                .file_names()
                .map(|name| name.map(|name| name.to_string()))
                .collect::<std::result::Result<Vec<_>, _>>();
            if let Ok(names) = names {
                if names.iter().any(|name| name == "xl/workbook.bin") {
                    return Some(TabularFormat::Xlsb);
                }
                if names.iter().any(|name| name == "content.xml")
                    && !names.iter().any(|name| name == "xl/workbook.xml")
                {
                    return Some(TabularFormat::Ods);
                }
            }
        }
        return Some(TabularFormat::Xlsx);
    }
    if file_bytes.starts_with(&OLE_CONTAINER_MAGIC) {
        return Some(TabularFormat::Xls);
    }
    None
}

/// Member names that mark a ZIP container as a workbook rather than the other
/// OOXML/ODF documents sharing the signature (`xl/workbook.xml` for xlsx,
/// `xl/workbook.bin` for xlsb, `content.xml` for ods).
fn is_workbook_part(name: &str) -> bool {
    matches!(name, "xl/workbook.xml" | "xl/workbook.bin" | "content.xml")
}

/// Refuses a workbook container that must not reach the decompressing backend:
/// a ZIP whose central directory declares more uncompressed member bytes than
/// [`MAX_WORKBOOK_UNCOMPRESSED_BYTES`], or one carrying no workbook part at all
/// (DOCX, PPTX and ODT share the ZIP signature). OLE2 compound files store
/// their members uncompressed, so the transfer limit is already their expansion
/// bound. Every refusal here is operational: the bytes may be a valid document
/// of another kind, or a workbook a later attempt with a bigger bound could
/// read.
fn guard_workbook_container(file_bytes: &[u8]) -> Result<()> {
    if !file_bytes.starts_with(&ZIP_CONTAINER_MAGIC) {
        return Ok(());
    }
    let mut archive = ZipArchive::new(Cursor::new(file_bytes))
        .context("spreadsheet container is not a readable ZIP archive")?;
    let mut declared_uncompressed_bytes: u64 = 0;
    let mut has_workbook_part = false;
    for index in 0..archive.len() {
        let entry = archive
            .by_index_raw(index)
            .context("spreadsheet container is not a readable ZIP archive")?;
        declared_uncompressed_bytes = declared_uncompressed_bytes.saturating_add(entry.size());
        has_workbook_part |= is_workbook_part(
            &entry.name().context("spreadsheet container member name is not readable")?,
        );
        if declared_uncompressed_bytes > MAX_WORKBOOK_UNCOMPRESSED_BYTES {
            break;
        }
    }
    if declared_uncompressed_bytes > MAX_WORKBOOK_UNCOMPRESSED_BYTES {
        anyhow::bail!(
            "spreadsheet container declares {declared_uncompressed_bytes} uncompressed bytes, above the {MAX_WORKBOOK_UNCOMPRESSED_BYTES}-byte workbook limit"
        );
    }
    if !has_workbook_part {
        anyhow::bail!("spreadsheet container carries no workbook part");
    }
    Ok(())
}

/// Test fixture: a hand-built ZIP whose single member `xl/workbook.xml`
/// declares `u32::MAX` uncompressed bytes while the archive itself stays tiny,
/// so the guard is exercised from central-directory metadata alone without a
/// real bomb. Shared with the `file_extract` tests that pin the failure class.
#[cfg(test)]
pub(crate) fn declared_oversized_workbook_zip_bytes() -> Vec<u8> {
    const NAME: &[u8] = b"xl/workbook.xml";
    const DECLARED_UNCOMPRESSED_BYTES: u32 = u32::MAX;
    let mut bytes = Vec::new();
    let local_header_offset = 0u32;
    // Local file header.
    bytes.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    bytes.extend_from_slice(&20u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&DECLARED_UNCOMPRESSED_BYTES.to_le_bytes());
    bytes.extend_from_slice(&(NAME.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(NAME);
    let central_directory_offset = bytes.len() as u32;
    // Central directory entry.
    bytes.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    bytes.extend_from_slice(&20u16.to_le_bytes());
    bytes.extend_from_slice(&20u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&DECLARED_UNCOMPRESSED_BYTES.to_le_bytes());
    bytes.extend_from_slice(&(NAME.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&local_header_offset.to_le_bytes());
    bytes.extend_from_slice(NAME);
    let central_directory_size = bytes.len() as u32 - central_directory_offset;
    // End of central directory.
    bytes.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&central_directory_size.to_le_bytes());
    bytes.extend_from_slice(&central_directory_offset.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes
}

fn declared_extension_format(file_name: Option<&str>) -> Option<TabularFormat> {
    let extension = file_name
        .and_then(|value| Path::new(value).extension())
        .and_then(OsStr::to_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)?;
    match extension.as_str() {
        "csv" => Some(TabularFormat::Csv),
        "tsv" => Some(TabularFormat::Tsv),
        "xls" => Some(TabularFormat::Xls),
        "xlsx" => Some(TabularFormat::Xlsx),
        "xlsb" => Some(TabularFormat::Xlsb),
        "ods" => Some(TabularFormat::Ods),
        _ => None,
    }
}

fn declared_mime_format(mime_type: Option<&str>) -> Option<TabularFormat> {
    let mime_type = mime_type.map(str::trim).filter(|value| !value.is_empty())?;
    let essence = mime_type.split(';').next().map_or(mime_type, str::trim).to_ascii_lowercase();
    match essence.as_str() {
        "text/csv" | "application/csv" => Some(TabularFormat::Csv),
        "text/tab-separated-values" => Some(TabularFormat::Tsv),
        "application/vnd.ms-excel" => Some(TabularFormat::Xls),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => {
            Some(TabularFormat::Xlsx)
        }
        "application/vnd.ms-excel.sheet.binary.macroenabled.12" => Some(TabularFormat::Xlsb),
        "application/vnd.oasis.opendocument.spreadsheet" => Some(TabularFormat::Ods),
        _ => None,
    }
}

/// The native child route; XLSX retains declared Tables and range semantics.
pub fn native_tabular_mime(
    file_name: Option<&str>,
    mime_type: Option<&str>,
    bytes: &[u8],
) -> Option<&'static str> {
    match select_tabular_format(file_name, mime_type, bytes) {
        TabularFormat::Csv => Some("text/csv"),
        TabularFormat::Tsv => Some("text/tab-separated-values"),
        TabularFormat::Xls => Some("application/vnd.ms-excel"),
        TabularFormat::Xlsb => Some("application/vnd.ms-excel.sheet.binary.macroEnabled.12"),
        TabularFormat::Ods => Some("application/vnd.oasis.opendocument.spreadsheet"),
        TabularFormat::Xlsx => None,
    }
}

fn project_native_tables(
    format: TabularFormat,
    file_name: Option<&str>,
    native: &crate::integrations::extraction_protocol::Extraction,
) -> std::result::Result<Vec<ExtractedTable>, TabularExtractError> {
    let mut output = Vec::new();
    for unit in &native.units {
        let sheet_name = unit.sheet_name.clone().unwrap_or_else(|| {
            file_name
                .and_then(|name| Path::new(name).file_stem())
                .and_then(OsStr::to_str)
                .unwrap_or("Sheet1")
                .to_owned()
        });
        let tables: Vec<xberg::types::Table> = serde_json::from_value(unit.tables.clone())
            .map_err(|error| TabularExtractError::Workbook(error.into()))?;
        if tables.is_empty() && !format.is_delimited() {
            // Keep empty sheets as real source units, not as missing sheets.
            output.push(ExtractedTable {
                sheet_name,
                table_name: None,
                caption: None,
                headers: Vec::new(),
                rows: Vec::new(),
                header_policy: "empty_sheet".into(),
                source_kind: "worksheet_range".into(),
            });
            continue;
        }
        for table in tables {
            // Public cells include the first row regardless of upstream's header
            // guess. The product alone owns the logical-table header policy.
            let inferred = infer_tabular_shape(&table.cells);
            if inferred.headers.is_empty() && format.is_delimited() {
                continue;
            }
            output.push(ExtractedTable {
                sheet_name: sheet_name.clone(),
                table_name: None,
                caption: inferred.caption,
                headers: inferred.headers,
                rows: inferred.rows,
                header_policy: inferred.header_policy,
                source_kind: if format.is_delimited() {
                    "delimited_text"
                } else {
                    "worksheet_range"
                }
                .into(),
            });
        }
    }
    Ok(output)
}

fn extract_workbook_tables(
    format: TabularFormat,
    file_bytes: &[u8],
    warnings: &mut Vec<String>,
) -> Result<Vec<ExtractedTable>> {
    guard_workbook_container(file_bytes)?;
    // Only XLSX has product-owned named Tables, declared headers and ranges.
    // All other spreadsheet parsing is owned by the isolated native child.
    let mut workbook =
        Sheets::Xlsx(Xlsx::new(Cursor::new(file_bytes)).context("failed to open XLSX workbook")?);
    if let Sheets::Xlsx(xlsx) = &mut workbook
        && let Err(error) = xlsx.load_tables()
    {
        warnings.push(format!(
            "spreadsheet table metadata unavailable; used worksheet ranges ({error})"
        ));
    }

    let sheet_names = workbook.sheet_names();
    if sheet_names.is_empty() {
        // The ZIP signature is shared by DOCX, PPTX, ODT, EPUB and JAR. calamine
        // opens some non-workbook archives as a workbook with zero sheets; a
        // container with no worksheet part carries no extractable units, but
        // that is not proof the bytes are unextractable, so it is an
        // operational fault and never a content rejection.
        anyhow::bail!("spreadsheet container has no workbook worksheets");
    }
    let mut tables = Vec::new();
    for sheet_name in &sheet_names {
        let explicit_tables = extract_explicit_sheet_tables(&mut workbook, sheet_name, warnings);
        if !explicit_tables.is_empty() {
            tables.extend(explicit_tables);
            continue;
        }

        let range = workbook.worksheet_range(sheet_name).with_context(|| {
            format!("failed to read {} worksheet '{sheet_name}'", format.as_str())
        })?;
        let rows = build_used_range_rows(&range);
        let inferred = infer_tabular_shape(&rows);
        if inferred.headers.is_empty() {
            continue;
        }
        tables.push(ExtractedTable {
            sheet_name: sheet_name.trim().to_string(),
            table_name: None,
            caption: inferred.caption,
            headers: inferred.headers,
            rows: inferred.rows,
            header_policy: inferred.header_policy,
            source_kind: "worksheet_range".to_string(),
        });
    }
    Ok(tables)
}

fn extract_explicit_sheet_tables(
    workbook: &mut Sheets<Cursor<&[u8]>>,
    sheet_name: &str,
    warnings: &mut Vec<String>,
) -> Vec<ExtractedTable> {
    let Sheets::Xlsx(xlsx) = workbook else {
        return Vec::new();
    };
    let table_names =
        xlsx.table_names_in_sheet(sheet_name).into_iter().cloned().collect::<Vec<_>>();
    table_names
        .into_iter()
        .filter_map(|table_name| match xlsx.table_by_name(&table_name) {
            Ok(table) => table_to_extracted_table(sheet_name, &table),
            Err(error) => {
                warnings.push(format!(
                    "failed to read spreadsheet table '{table_name}' in sheet '{sheet_name}'; skipped explicit table ({error})"
                ));
                None
            }
        })
        .collect()
}

fn table_to_extracted_table(sheet_name: &str, table: &Table<Data>) -> Option<ExtractedTable> {
    let rows = table
        .data()
        .rows()
        .map(|row| row.iter().map(spreadsheet_cell_to_text).collect::<Vec<_>>())
        .filter(|row| row.iter().any(|cell| !cell.trim().is_empty()))
        .collect::<Vec<_>>();
    let headers = table.columns().to_vec();
    if headers.is_empty() && rows.is_empty() {
        return None;
    }
    Some(ExtractedTable {
        sheet_name: sheet_name.trim().to_string(),
        table_name: Some(table.name().to_string()),
        caption: None,
        headers,
        rows,
        header_policy: "explicit_table_headers".to_string(),
        source_kind: "excel_table".to_string(),
    })
}

fn build_used_range_rows(range: &Range<Data>) -> Vec<Vec<String>> {
    range
        .rows()
        .map(|row| row.iter().map(spreadsheet_cell_to_text).collect::<Vec<_>>())
        .filter(|row| row.iter().any(|cell| !cell.trim().is_empty()))
        .collect()
}

fn infer_tabular_shape(rows: &[Vec<String>]) -> InferredTabularShape {
    if rows.is_empty() {
        return InferredTabularShape {
            caption: None,
            headers: Vec::new(),
            rows: Vec::new(),
            header_policy: "empty_table".to_string(),
        };
    }

    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    if width == 0 {
        return InferredTabularShape {
            caption: None,
            headers: Vec::new(),
            rows: Vec::new(),
            header_policy: "empty_table".to_string(),
        };
    }

    let normalized_rows = rows
        .iter()
        .map(|row| {
            let mut next = row.clone();
            next.resize(width, String::new());
            next
        })
        .collect::<Vec<_>>();
    let first_row = normalized_rows.first().cloned().unwrap_or_default();

    if normalized_rows.len() == 1 {
        return InferredTabularShape {
            caption: None,
            headers: synthesized_headers(width),
            rows: normalized_rows,
            header_policy: "synthetic_single_row".to_string(),
        };
    }
    if width == 1 {
        return InferredTabularShape {
            caption: None,
            headers: synthesized_headers(width),
            rows: normalized_rows,
            header_policy: "synthetic_single_column".to_string(),
        };
    }
    if normalized_rows.len() >= 3
        && is_single_cell_title_row(&first_row)
        && should_treat_first_row_as_header(&normalized_rows[1], &normalized_rows[2..])
    {
        return InferredTabularShape {
            caption: first_row_title(&first_row),
            headers: fill_blank_headers(&normalized_rows[1]),
            rows: normalized_rows.into_iter().skip(2).collect(),
            header_policy: "inferred_title_then_header".to_string(),
        };
    }
    if should_treat_first_row_as_header(&first_row, &normalized_rows[1..]) {
        return InferredTabularShape {
            caption: None,
            headers: fill_blank_headers(&first_row),
            rows: normalized_rows.into_iter().skip(1).collect(),
            header_policy: "inferred_first_row_header".to_string(),
        };
    }

    InferredTabularShape {
        caption: None,
        headers: synthesized_headers(width),
        rows: normalized_rows,
        header_policy: "synthetic_data_like_header".to_string(),
    }
}

fn is_single_cell_title_row(row: &[String]) -> bool {
    first_row_title(row).is_some()
}

fn first_row_title(row: &[String]) -> Option<String> {
    let mut non_empty_cells = row.iter().map(|cell| cell.trim()).filter(|cell| !cell.is_empty());
    let first = non_empty_cells.next()?;
    if non_empty_cells.next().is_none() && looks_like_header_label(first) {
        Some(first.to_string())
    } else {
        None
    }
}

fn should_treat_first_row_as_header(first_row: &[String], sample_rows: &[Vec<String>]) -> bool {
    let non_empty_cells = first_row
        .iter()
        .map(|cell| cell.trim())
        .filter(|cell| !cell.is_empty())
        .collect::<Vec<_>>();
    if non_empty_cells.is_empty() {
        return false;
    }

    let label_like_count =
        non_empty_cells.iter().filter(|cell| looks_like_header_label(cell)).count();
    let data_like_count = non_empty_cells.iter().filter(|cell| looks_like_data_value(cell)).count();
    if data_like_count > 0 || label_like_count.saturating_mul(2) < non_empty_cells.len() {
        return false;
    }

    let distinct_count = non_empty_cells
        .iter()
        .map(|cell| cell.to_ascii_lowercase())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    if distinct_count != non_empty_cells.len() {
        return false;
    }

    sample_rows.iter().take(4).any(|row| {
        row.iter()
            .map(|cell| cell.trim())
            .filter(|cell| !cell.is_empty())
            .any(|cell| looks_like_data_value(cell) || !looks_like_header_label(cell))
    })
}

fn looks_like_header_label(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 48 {
        return false;
    }
    if looks_like_data_value(trimmed) {
        return false;
    }
    trimmed.chars().any(char::is_alphabetic)
}

fn looks_like_data_value(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }

    let lowercase = trimmed.to_ascii_lowercase();
    let numeric_like = trimmed.chars().all(|character| {
        character.is_ascii_digit() || matches!(character, '.' | ',' | '-' | '+' | '/' | ':' | '%')
    });
    numeric_like
        || lowercase.contains('@')
        || lowercase.starts_with("http://")
        || lowercase.starts_with("https://")
        || lowercase == "true"
        || lowercase == "false"
}

fn synthesized_headers(width: usize) -> Vec<String> {
    (0..width).map(|index| format!("col_{}", index + 1)).collect()
}

fn fill_blank_headers(headers: &[String]) -> Vec<String> {
    headers
        .iter()
        .enumerate()
        .map(|(index, cell)| {
            let trimmed = cell.trim();
            if trimmed.is_empty() { format!("col_{}", index + 1) } else { trimmed.to_string() }
        })
        .collect()
}

fn spreadsheet_cell_to_text(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use zip::write::SimpleFileOptions;

    use super::declared_oversized_workbook_zip_bytes;

    fn extract_tabular(
        file_name: Option<&str>,
        mime: Option<&str>,
        bytes: &[u8],
    ) -> std::result::Result<crate::shared::extraction::ExtractionOutput, super::TabularExtractError>
    {
        let Some(native_mime) = super::native_tabular_mime(file_name, mime, bytes) else {
            return super::extract_tabular(file_name, mime, bytes, None);
        };
        if matches!(native_mime, "text/csv" | "text/tab-separated-values") {
            std::str::from_utf8(bytes)
                .map_err(|error| super::TabularExtractError::Decode(error.into()))?;
        }
        let native = (|| -> anyhow::Result<_> {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            runtime.block_on(async {
                let config = xberg::ExtractionConfig {
                    use_cache: false,
                    output_format: xberg::OutputFormat::Markdown,
                    pages: Some(xberg::core::config::PageConfig {
                        extract_pages: true,
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                let mut result = Box::pin(xberg::engine::Engine::new_default().extract(
                    xberg::ExtractInput::from_bytes(bytes.to_vec(), native_mime, None),
                    &config,
                ))
                .await?;
                anyhow::ensure!(
                    result.errors.is_empty() && result.results.len() == 1,
                    "native table result"
                );
                let document =
                    result.results.pop().ok_or_else(|| anyhow::anyhow!("native table missing"))?;
                let units = if let Some(pages) = document.pages {
                    pages
                        .into_iter()
                        .map(|page| {
                            Ok(crate::integrations::extraction_protocol::Unit {
                                ordinal: page.page_number,
                                sheet_name: page.sheet_name,
                                content: page.content,
                                tables: serde_json::to_value(page.tables)?,
                            })
                        })
                        .collect::<anyhow::Result<Vec<_>>>()?
                } else {
                    vec![crate::integrations::extraction_protocol::Unit {
                        ordinal: 1,
                        sheet_name: None,
                        content: document.content,
                        tables: serde_json::to_value(document.tables)?,
                    }]
                };
                Ok(crate::integrations::extraction_protocol::Extraction {
                    source_sha256: String::new(),
                    text_byte_limit: crate::integrations::extraction_protocol::MAX_TEXT,
                    source_unit_count: units.len() as u32,
                    unit_kind: "document".into(),
                    selected_start: 1,
                    selected_end: units.len() as u32,
                    content: String::new(),
                    units,
                    visual_inputs: Vec::new(),
                    warnings: Vec::new(),
                    html: None,
                })
            })
        })()
        .map_err(super::TabularExtractError::Parse)?;
        super::extract_tabular(file_name, mime, bytes, Some(&native))
    }

    #[test]
    fn refuses_a_container_declaring_more_than_the_workbook_limit() {
        let bytes = declared_oversized_workbook_zip_bytes();
        let error = extract_tabular(
            Some("ledger.xlsx"),
            Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
            &bytes,
        )
        .expect_err("an oversized declared expansion is refused before the backend");
        assert!(matches!(error, super::TabularExtractError::Workbook(_)));
        assert!(error.to_string().contains("uncompressed bytes"), "{error}");
        assert!(error.to_string().contains("workbook limit"), "{error}");
    }

    #[test]
    fn refuses_a_zip_container_without_a_workbook_part() {
        let mut cursor = Cursor::new(Vec::<u8>::new());
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let options = SimpleFileOptions::default();
        writer.start_file("word/document.xml", options).expect("document part");
        writer.write_all(b"<w:document/>").expect("write document");
        writer.start_file("[Content_Types].xml", options).expect("content types");
        writer.write_all(b"<Types/>").expect("write content types");
        writer.finish().expect("finish archive");
        let bytes = cursor.into_inner();

        let error = extract_tabular(
            Some("notes.docx"),
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
            &bytes,
        )
        .expect_err("a non-workbook ZIP is refused before the backend");
        assert!(matches!(error, super::TabularExtractError::Workbook(_)));
        assert!(error.to_string().contains("no workbook part"), "{error}");
    }

    #[test]
    fn extracts_csv_as_markdown_table() {
        let output = extract_tabular(
            Some("people.csv"),
            Some("text/csv"),
            b"Name,Email\nAlice,alice@example.com\nBob,bob@example.com\n",
        )
        .expect("csv extraction");

        assert_eq!(output.extraction_kind, "tabular_text");
        assert_eq!(output.source_metadata.source_format, "csv");
        assert!(output.content_text.contains("# people"));
        assert!(output.content_text.contains("| Name | Email |"));
        assert!(output.content_text.contains("| Alice | alice@example.com |"));
        assert_eq!(output.source_map["delimiter"], serde_json::json!(","));
    }

    #[test]
    fn uses_second_row_as_headers_after_title_row() {
        let output = extract_tabular(
            Some("extensions.csv"),
            Some("text/csv"),
            b"Welcome to File Extension FYI Center!\nID,Type,Description\n1,PNG,Portable Network Graphics\n2,GIF,Graphics Interchange Format\n",
        )
        .expect("csv extraction");

        assert!(output.content_text.contains("| ID | Type | Description |"));
        assert!(output.content_text.contains("Caption: Welcome to File Extension FYI Center!"));
        assert!(output.content_text.contains("| 1 | PNG | Portable Network Graphics |"));
        assert!(!output.content_text.contains("| Welcome to File Extension FYI Center! |"));
        assert_eq!(
            output.source_map["tables"][0]["caption"],
            serde_json::json!("Welcome to File Extension FYI Center!")
        );
        assert_eq!(
            output.source_map["tables"][0]["headerPolicy"],
            serde_json::json!("inferred_title_then_header")
        );
    }

    #[test]
    fn keeps_single_data_cell_before_header_as_data() {
        let output = extract_tabular(
            Some("measurements.csv"),
            Some("text/csv"),
            b"2026\nName,Value\nAcme,42\n",
        )
        .expect("csv extraction");

        assert!(output.content_text.contains("| col_1 | col_2 |"));
        assert!(output.content_text.contains("| 2026 |  |"));
        assert_eq!(
            output.source_map["tables"][0]["headerPolicy"],
            serde_json::json!("synthetic_data_like_header")
        );
    }

    #[test]
    fn keeps_single_row_sheet_as_data_with_synthetic_headers() {
        let output =
            extract_tabular(Some("single.csv"), Some("text/csv"), b"test1\n").expect("csv");

        assert!(output.content_text.contains("| col_1 |"));
        assert!(output.content_text.contains("| test1 |"));
        assert_eq!(
            output.source_map["tables"][0]["headerPolicy"],
            serde_json::json!("synthetic_single_row")
        );
    }

    #[test]
    fn keeps_numeric_first_row_as_data_for_single_column_tables() {
        let output =
            extract_tabular(Some("numbers.csv"), Some("text/csv"), b"1\n2\n3\n").expect("csv");

        assert!(output.content_text.contains("| col_1 |"));
        assert!(output.content_text.contains("| 1 |"));
        assert!(output.content_text.contains("| 2 |"));
        assert_eq!(
            output.source_map["tables"][0]["headerPolicy"],
            serde_json::json!("synthetic_single_column")
        );
    }

    #[test]
    fn extracts_xlsx_used_range_as_markdown_table() {
        let output = extract_tabular(
            Some("inventory.xlsx"),
            Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
            &build_minimal_xlsx_bytes(false),
        )
        .expect("spreadsheet extraction");

        assert_eq!(output.source_metadata.source_format, "xlsx");
        assert!(output.content_text.contains("# Sheet1"));
        assert!(output.content_text.contains("| Name | Value |"));
        assert!(output.content_text.contains("| Acme | 42 |"));
    }

    #[test]
    fn extracts_xlsx_explicit_tables_before_used_range_fallback() {
        let output = extract_tabular(
            Some("inventory.xlsx"),
            Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
            &build_minimal_xlsx_bytes(true),
        )
        .expect("spreadsheet extraction");

        assert!(output.content_text.contains("# Sheet1"));
        assert!(output.content_text.contains("## InventoryTable"));
        assert!(output.content_text.contains("| Item | Quantity |"));
        assert!(output.content_text.contains("| Widget | 7 |"));
        assert_eq!(
            output.source_map["tables"][0]["headerPolicy"],
            serde_json::json!("explicit_table_headers")
        );
    }

    #[test]
    fn extracts_multi_sheet_workbook_with_top_level_sheet_headings() {
        let output = extract_tabular(
            Some("multi-sheet.xlsx"),
            Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
            &build_two_sheet_xlsx_bytes(),
        )
        .expect("spreadsheet extraction");

        assert!(output.content_text.contains("# Sheet1"));
        assert!(output.content_text.contains("# Sheet2"));
        assert!(output.content_text.contains("| Name | Value |"));
        assert!(output.content_text.contains("| Acme | 42 |"));
        assert!(output.content_text.contains("| Status |"));
        assert!(output.content_text.contains("| Ready |"));
        assert!(!output.content_text.contains("## Sheet2"));
    }

    #[test]
    fn detects_pipe_and_tab_delimiters() {
        for (name, bytes) in [
            ("data.csv", b"name|value\nacme|42\n".as_slice()),
            ("data.tsv", b"name\tvalue\nacme\t42\n".as_slice()),
        ] {
            let output = extract_tabular(Some(name), None, bytes).expect("native delimited table");
            assert!(output.content_text.contains("acme"));
            assert!(output.content_text.contains("42"));
            assert_eq!(output.source_map["tables"][0]["columnCount"], 2);
        }
    }

    #[test]
    fn select_falls_back_to_delimited_text_for_utf8_without_declared_metadata() {
        // The public entry point is total: bytes with no container signature and
        // no declared tabular metadata are decoded as delimited text when UTF-8.
        let output = extract_tabular(Some("data"), None, b"name,value\nacme,42\n")
            .expect("UTF-8 fallback selects delimited text");
        assert_eq!(output.source_metadata.source_format, "csv");
        assert!(output.content_text.contains("| acme | 42 |"));
    }

    #[test]
    fn select_falls_back_to_workbook_attempt_for_unknown_binary() {
        // Non-UTF-8 bytes with no container signature and no declared metadata
        // are attempted as a workbook; the backend refusal is operational, not a
        // delimited-text decode/parse rejection.
        let error = extract_tabular(Some("data"), None, &[0x00, 0x01, 0xff])
            .expect_err("unknown binary cannot yield a table");
        assert!(matches!(error, super::TabularExtractError::Workbook(_)));
    }

    fn build_minimal_xlsx_bytes(include_table: bool) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::<u8>::new());
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let options = SimpleFileOptions::default();

        writer.start_file("[Content_Types].xml", options).expect("content types");
        writer.write_all(content_types_xml(include_table).as_bytes()).expect("write content types");

        writer.start_file("_rels/.rels", options).expect("rels");
        writer.write_all(root_rels_xml().as_bytes()).expect("write rels");

        writer.start_file("xl/workbook.xml", options).expect("workbook");
        writer.write_all(workbook_xml().as_bytes()).expect("write workbook");

        writer.start_file("xl/_rels/workbook.xml.rels", options).expect("workbook rels");
        writer.write_all(workbook_rels_xml().as_bytes()).expect("write workbook rels");

        writer.start_file("xl/worksheets/sheet1.xml", options).expect("sheet1");
        writer.write_all(sheet_xml(include_table).as_bytes()).expect("write sheet1");

        if include_table {
            writer.start_file("xl/worksheets/_rels/sheet1.xml.rels", options).expect("sheet1 rels");
            writer.write_all(sheet_rels_xml().as_bytes()).expect("write sheet rels");

            writer.start_file("xl/tables/table1.xml", options).expect("table xml");
            writer.write_all(table_xml().as_bytes()).expect("write table xml");
        }

        writer.finish().expect("finish xlsx");
        cursor.into_inner()
    }

    fn build_two_sheet_xlsx_bytes() -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::<u8>::new());
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let options = SimpleFileOptions::default();

        writer.start_file("[Content_Types].xml", options).expect("content types");
        writer.write_all(two_sheet_content_types_xml().as_bytes()).expect("write content types");

        writer.start_file("_rels/.rels", options).expect("rels");
        writer.write_all(root_rels_xml().as_bytes()).expect("write rels");

        writer.start_file("xl/workbook.xml", options).expect("workbook");
        writer.write_all(two_sheet_workbook_xml().as_bytes()).expect("write workbook");

        writer.start_file("xl/_rels/workbook.xml.rels", options).expect("workbook rels");
        writer.write_all(two_sheet_workbook_rels_xml().as_bytes()).expect("write workbook rels");

        writer.start_file("xl/worksheets/sheet1.xml", options).expect("sheet1");
        writer.write_all(sheet_xml(false).as_bytes()).expect("write sheet1");

        writer.start_file("xl/worksheets/sheet2.xml", options).expect("sheet2");
        writer.write_all(second_sheet_xml().as_bytes()).expect("write sheet2");

        writer.finish().expect("finish xlsx");
        cursor.into_inner()
    }

    fn content_types_xml(include_table: bool) -> String {
        let table_override = if include_table {
            r#"<Override PartName="/xl/tables/table1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.table+xml"/>"#
        } else {
            ""
        };
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  {table_override}
</Types>"#
        )
    }

    fn two_sheet_content_types_xml() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#
    }

    fn root_rels_xml() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#
    }

    fn workbook_xml() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
 xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="Sheet1" sheetId="1" r:id="rId1"/>
  </sheets>
</workbook>"#
    }

    fn two_sheet_workbook_xml() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
 xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="Sheet1" sheetId="1" r:id="rId1"/>
    <sheet name="Sheet2" sheetId="2" r:id="rId2"/>
  </sheets>
</workbook>"#
    }

    fn workbook_rels_xml() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#
    }

    fn two_sheet_workbook_rels_xml() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
</Relationships>"#
    }

    fn sheet_xml(include_table: bool) -> String {
        let table_part = if include_table {
            r#"
  <tableParts count="1">
    <tablePart r:id="rId1"/>
  </tableParts>"#
        } else {
            ""
        };
        let rows = if include_table {
            r#"
  <sheetData>
    <row r="1">
      <c r="A1" t="inlineStr"><is><t>Item</t></is></c>
      <c r="B1" t="inlineStr"><is><t>Quantity</t></is></c>
    </row>
    <row r="2">
      <c r="A2" t="inlineStr"><is><t>Widget</t></is></c>
      <c r="B2"><v>7</v></c>
    </row>
  </sheetData>"#
        } else {
            r#"
  <sheetData>
    <row r="1">
      <c r="A1" t="inlineStr"><is><t>Name</t></is></c>
      <c r="B1" t="inlineStr"><is><t>Value</t></is></c>
    </row>
    <row r="2">
      <c r="A2" t="inlineStr"><is><t>Acme</t></is></c>
      <c r="B2"><v>42</v></c>
    </row>
  </sheetData>"#
        };
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
 xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <dimension ref="A1:B2"/>
  {rows}
  {table_part}
</worksheet>"#
        )
    }

    fn second_sheet_xml() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1">
      <c r="A1" t="inlineStr"><is><t>Status</t></is></c>
    </row>
    <row r="2">
      <c r="A2" t="inlineStr"><is><t>Ready</t></is></c>
    </row>
  </sheetData>
</worksheet>"#
    }

    fn sheet_rels_xml() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/table" Target="../tables/table1.xml"/>
</Relationships>"#
    }

    fn table_xml() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
 id="1"
 name="InventoryTable"
 displayName="InventoryTable"
 ref="A1:B2"
 totalsRowShown="0">
  <autoFilter ref="A1:B2"/>
  <tableColumns count="2">
    <tableColumn id="1" name="Item"/>
    <tableColumn id="2" name="Quantity"/>
  </tableColumns>
  <tableStyleInfo name="TableStyleMedium2" showFirstColumn="0" showLastColumn="0" showRowStripes="1" showColumnStripes="0"/>
</table>"#
    }
}
