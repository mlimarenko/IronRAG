use uuid::Uuid;

use crate::domains::content::{ContentSourceAccess, ContentSourceAccessKind};

const DOCUMENT_SOURCE_ROUTE_PREFIX: &str = "/v1/content/documents";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContentSourceDescriptor {
    pub access: Option<ContentSourceAccess>,
    pub file_name: String,
}

/// The revision-level fields that determine a content source's display name and
/// whether it can be downloaded. A persisted revision carries these together,
/// so they travel as one unit rather than as five positional arguments.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ContentSourceInputs<'a> {
    pub content_source_kind: &'a str,
    pub source_uri: Option<&'a str>,
    pub storage_key: Option<&'a str>,
    pub title: Option<&'a str>,
    pub external_key: &'a str,
}

#[must_use]
pub(crate) fn describe_content_source(
    document_id: Uuid,
    revision_id: Option<Uuid>,
    inputs: ContentSourceInputs<'_>,
) -> ContentSourceDescriptor {
    let ContentSourceInputs { content_source_kind, source_uri, storage_key, title, external_key } =
        inputs;
    let file_name =
        derive_revision_source_file_name(content_source_kind, source_uri, title, external_key);
    let access = if content_source_kind.trim() == "web_page" {
        normalize_external_source_uri(source_uri)
            .map(|href| ContentSourceAccess { kind: ContentSourceAccessKind::ExternalUrl, href })
    } else if has_stored_document_source(content_source_kind, storage_key) {
        Some(ContentSourceAccess {
            kind: ContentSourceAccessKind::StoredDocument,
            href: document_source_download_path(document_id, revision_id),
        })
    } else {
        None
    };

    ContentSourceDescriptor { access, file_name }
}

#[must_use]
pub(crate) fn derive_content_source_file_name(
    source_uri: Option<&str>,
    title: Option<&str>,
    fallback: &str,
) -> String {
    preferred_content_source_file_name(source_uri, title)
        .unwrap_or_else(|| sanitize_download_file_name(fallback, "download"))
}

#[must_use]
pub(crate) fn derive_storage_backed_content_file_name(
    content_source_kind: &str,
    source_uri: Option<&str>,
    title: Option<&str>,
) -> Option<String> {
    match content_source_kind.trim() {
        "upload" | "replace" | "append" => preferred_content_source_file_name(source_uri, title),
        "edit" => preferred_edited_markdown_file_name(source_uri, title),
        _ => None,
    }
}

pub(crate) fn sanitize_download_file_name(value: &str, fallback: &str) -> String {
    let sanitized = value
        .split(['/', '\\'])
        .next_back()
        .unwrap_or(value)
        .chars()
        .map(|character| if character.is_ascii_control() { '_' } else { character })
        .collect::<String>()
        .replace('"', "")
        .trim()
        .trim_matches('.')
        .to_string();
    if sanitized.is_empty() {
        fallback
            .split(['/', '\\'])
            .next_back()
            .unwrap_or(fallback)
            .trim()
            .trim_matches('.')
            .to_string()
    } else {
        sanitized
    }
}

fn preferred_content_source_file_name(
    source_uri: Option<&str>,
    title: Option<&str>,
) -> Option<String> {
    file_name_from_source_uri(source_uri)
        .or_else(|| normalized_non_empty(title))
        .and_then(|value| sanitized_candidate_file_name(&value))
}

fn derive_revision_source_file_name(
    content_source_kind: &str,
    source_uri: Option<&str>,
    title: Option<&str>,
    fallback: &str,
) -> String {
    derive_storage_backed_content_file_name(content_source_kind, source_uri, title)
        .unwrap_or_else(|| derive_content_source_file_name(source_uri, title, fallback))
}

fn preferred_edited_markdown_file_name(
    source_uri: Option<&str>,
    title: Option<&str>,
) -> Option<String> {
    let base_name = file_name_from_source_uri(source_uri)
        .or_else(|| normalized_non_empty(title))
        .and_then(|value| sanitized_candidate_file_name(&value))?;
    Some(ensure_markdown_extension(&base_name))
}

fn ensure_markdown_extension(file_name: &str) -> String {
    let stem = file_name.rsplit_once('.').map_or(file_name, |(stem, _)| stem.trim());
    let normalized_stem = if stem.is_empty() { "document" } else { stem };
    format!("{normalized_stem}.md")
}

fn sanitized_candidate_file_name(value: &str) -> Option<String> {
    let sanitized = sanitize_download_file_name(value, "");
    (!sanitized.is_empty()).then_some(sanitized)
}

fn file_name_from_source_uri(source_uri: Option<&str>) -> Option<String> {
    source_uri
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|value| {
            reqwest::Url::parse(value)
                .ok()
                .and_then(|url| {
                    url.path_segments()
                        .and_then(|mut segments| segments.next_back())
                        .map(str::trim)
                        .filter(|segment| !segment.is_empty())
                        .map(std::string::ToString::to_string)
                })
                .or_else(|| value.split_once("://").map(|(_, rest)| rest.to_string()))
                .or_else(|| Some(value.to_string()))
        })
        .and_then(|value| {
            value
                .rsplit('/')
                .next()
                .map(str::trim)
                .filter(|item| !item.is_empty() && *item != "inline")
                .map(std::string::ToString::to_string)
        })
}

fn normalized_non_empty(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|item| !item.is_empty()).map(std::string::ToString::to_string)
}

/// Whether `/source` can serve bytes for this revision. A non-empty canonical
/// `content_revision.storage_key` is the only evidence of a stored original, so
/// `upload` and `replace` without one stay unavailable instead of advertising a
/// link the handler must 404. `edit` and `append` render their text from the
/// revision itself and do not depend on a stored blob.
fn has_stored_document_source(content_source_kind: &str, storage_key: Option<&str>) -> bool {
    storage_key.map(str::trim).is_some_and(|value| !value.is_empty())
        || matches!(content_source_kind.trim(), "edit" | "append")
}

fn normalize_external_source_uri(source_uri: Option<&str>) -> Option<String> {
    let value = source_uri.map(str::trim).filter(|item| !item.is_empty())?;
    let parsed = reqwest::Url::parse(value).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.to_string())
}

#[must_use]
pub(crate) fn document_source_download_path(
    document_id: Uuid,
    revision_id: Option<Uuid>,
) -> String {
    match revision_id {
        Some(revision_id) => {
            format!("{DOCUMENT_SOURCE_ROUTE_PREFIX}/{document_id}/source?revisionId={revision_id}")
        }
        None => format!("{DOCUMENT_SOURCE_ROUTE_PREFIX}/{document_id}/source"),
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use crate::domains::content::ContentSourceAccessKind;

    use super::{
        ContentSourceInputs, derive_storage_backed_content_file_name, describe_content_source,
    };

    #[test]
    fn upload_documents_use_stable_application_download_path() {
        let document_id = Uuid::now_v7();
        let revision_id = Uuid::now_v7();
        let descriptor = describe_content_source(
            document_id,
            Some(revision_id),
            ContentSourceInputs {
                content_source_kind: "upload",
                source_uri: Some("upload://runtime-upload-check.pdf"),
                storage_key: Some("content/runtime-upload-check.pdf"),
                title: Some("Ignored title"),
                external_key: "fallback.bin",
            },
        );

        assert_eq!(descriptor.file_name, "runtime-upload-check.pdf");
        let access = descriptor.access.expect("stored uploads should expose source access");
        assert_eq!(access.kind, ContentSourceAccessKind::StoredDocument);
        assert_eq!(
            access.href,
            format!("/v1/content/documents/{document_id}/source?revisionId={revision_id}")
        );
    }

    #[test]
    fn unbacked_upload_and_replace_do_not_advertise_source_access() {
        for content_source_kind in ["upload", "replace"] {
            let descriptor = describe_content_source(
                Uuid::now_v7(),
                Some(Uuid::now_v7()),
                ContentSourceInputs {
                    content_source_kind,
                    source_uri: Some("upload://missing-original.pdf"),
                    storage_key: None,
                    title: Some("Missing original"),
                    external_key: "fallback.bin",
                },
            );

            assert!(
                descriptor.access.is_none(),
                "{content_source_kind} without a storage key must not advertise source access"
            );
        }
    }

    #[test]
    fn web_pages_use_external_source_url() {
        let document_id = Uuid::now_v7();
        let descriptor = describe_content_source(
            document_id,
            Some(Uuid::now_v7()),
            ContentSourceInputs {
                content_source_kind: "web_page",
                source_uri: Some("https://example.com/guide"),
                storage_key: Some("content/demo"),
                title: Some("Guide"),
                external_key: "fallback.bin",
            },
        );

        assert_eq!(descriptor.file_name, "guide");
        let access = descriptor.access.expect("web pages should expose their external URL");
        assert_eq!(access.kind, ContentSourceAccessKind::ExternalUrl);
        assert_eq!(access.href, "https://example.com/guide");
    }

    #[test]
    fn append_revisions_expose_generated_text_source_link() {
        let document_id = Uuid::now_v7();
        let revision_id = Uuid::now_v7();
        let descriptor = describe_content_source(
            document_id,
            Some(revision_id),
            ContentSourceInputs {
                content_source_kind: "append",
                source_uri: Some("append://inline"),
                storage_key: None,
                title: Some("Inline notes"),
                external_key: "fallback.bin",
            },
        );

        assert_eq!(descriptor.file_name, "Inline notes");
        let access = descriptor.access.expect("append revisions should expose generated source");
        assert_eq!(access.kind, ContentSourceAccessKind::StoredDocument);
        assert_eq!(
            access.href,
            format!("/v1/content/documents/{document_id}/source?revisionId={revision_id}")
        );
    }

    #[test]
    fn descriptor_sanitizes_download_file_name() {
        let descriptor = describe_content_source(
            Uuid::now_v7(),
            Some(Uuid::now_v7()),
            ContentSourceInputs {
                content_source_kind: "upload",
                source_uri: Some("upload://../../quarterly-report.pdf"),
                storage_key: Some("content/demo"),
                title: None,
                external_key: "fallback.bin",
            },
        );

        assert_eq!(descriptor.file_name, "quarterly-report.pdf");
    }

    #[test]
    fn storage_backed_file_name_uses_same_persisted_derivation() {
        let file_name = derive_storage_backed_content_file_name(
            "replace",
            Some("upload://../../quarterly-report.pdf"),
            Some("Ignored"),
        );

        assert_eq!(file_name.as_deref(), Some("quarterly-report.pdf"));
    }

    #[test]
    fn edited_documents_keep_download_access() {
        let descriptor = describe_content_source(
            Uuid::now_v7(),
            Some(Uuid::now_v7()),
            ContentSourceInputs {
                content_source_kind: "edit",
                source_uri: Some("edit://Quarterly report.md"),
                storage_key: Some("content/demo"),
                title: Some("Quarterly report"),
                external_key: "fallback.bin",
            },
        );

        assert_eq!(descriptor.file_name, "Quarterly report.md");
        assert_eq!(
            descriptor.access.expect("edited documents should expose stored download access").kind,
            ContentSourceAccessKind::StoredDocument
        );
    }

    #[test]
    fn edited_documents_rebuild_markdown_storage_file_name_from_original_title() {
        let file_name = derive_storage_backed_content_file_name(
            "edit",
            Some("edit://inline"),
            Some("Inventory.xlsx"),
        );

        assert_eq!(file_name.as_deref(), Some("Inventory.md"));
    }

    #[test]
    fn appended_documents_rebuild_storage_file_name_from_title() {
        let file_name = derive_storage_backed_content_file_name(
            "append",
            Some("append://inline"),
            Some("conversation-log.jsonl"),
        );

        assert_eq!(file_name.as_deref(), Some("conversation-log.jsonl"));
    }
}
