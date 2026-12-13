mod decoding;
mod media;
mod metadata;
mod rendering;

use anyhow::Result;
use reqwest::Url;
use scraper::Html;

use self::decoding::decode_html;
use self::media::{collect_outbound_resources, element_or_ancestor_hidden};
use self::metadata::{collect_outbound_links, page_title};
use self::rendering::{
    NON_CONTENT_TAGS, is_template_dominated_text, is_template_literal_container, media_blocks,
    parse_selector, select_content_root,
};
use crate::integrations::extraction_protocol::HtmlExtractionMetadata;
use crate::shared::extraction::file_extract::{detect_upload_file_kind, is_html_text_payload};
use crate::shared::extraction::{
    ExtractionOutput, ExtractionSourceMetadata, build_text_layout_from_content,
};
use crate::shared::web::url_identity::normalize_absolute_url;

const HTML_LINK_LIMIT: usize = 512;
const HTML_RESOURCE_LIMIT: usize = 128;
const HTML_CHARSET_SCAN_BYTES: usize = 4_096;
const MIN_CRAWLABLE_IMAGE_DIMENSION: u32 = 48;
// The existing DOM allocation budget is a hard refusal, never success with a
// truncated tail: dense HTML can expand to hundreds of times its source size.
const HTML_PARSE_LIMIT_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const HTML_EXTRACTION_KIND: &str = "html_main_content";

pub fn configure_html_conversion(config: &mut xberg::ExtractionConfig) {
    let options = config.html_options.get_or_insert_with(Default::default);
    // Let Xberg read JSON-LD script blocks as metadata without rendering scripts.
    // Significant images are projected separately with the selected source and caption.
    options.exclude_selectors.extend(
        NON_CONTENT_TAGS
            .iter()
            .copied()
            .filter(|tag| *tag != "script")
            .chain(["img", "picture"])
            .map(str::to_owned),
    );
    options.sup_symbol = "^".into();
    options.sub_symbol = "~".into();
}

pub struct PreparedHtml {
    pub source: String,
    metadata: HtmlExtractionMetadata,
    warnings: Vec<String>,
    media: Vec<String>,
    head_has_meta_tags: bool,
}

#[derive(Debug, Clone)]
struct DecodedHtml {
    content: String,
    charset: String,
    had_errors: bool,
}

fn parse_html(file_bytes: &[u8], mime_type: Option<&str>) -> Result<(DecodedHtml, Html)> {
    anyhow::ensure!(file_bytes.len() <= HTML_PARSE_LIMIT_BYTES, "html_parse_limit");
    let decoded = decode_html(file_bytes, mime_type);
    anyhow::ensure!(decoded.content.len() <= HTML_PARSE_LIMIT_BYTES, "html_parse_limit");
    let document = Html::parse_document(&decoded.content);
    Ok((decoded, document))
}

/// Select the product's main root and media without converting document text.
pub fn prepare_html_main_content(
    file_bytes: &[u8],
    mime_type: Option<&str>,
) -> Result<PreparedHtml> {
    let (decoded, mut document) = parse_html(file_bytes, mime_type)?;
    let root = select_content_root(&document).unwrap_or_else(|| document.root_element());
    let outbound_links = collect_outbound_links(root);
    let outbound_resources = collect_outbound_resources(root);
    let title = page_title(&document);
    let media = media_blocks(root);
    let root_id = root.id();
    let content_root_tag = root.value().name().to_owned();
    let head = parse_selector("head").and_then(|selector| document.select(&selector).next());
    let head_has_meta_tags = head.is_some_and(|head| {
        parse_selector("meta[content][name], meta[content][property]")
            .is_some_and(|selector| head.select(&selector).next().is_some())
    });
    let head = head.map_or_else(String::new, |element| element.html());
    let removals =
        root.descendants()
            .filter_map(|node| {
                if node.id() == root_id {
                    return None;
                }
                let remove = if let Some(element) = scraper::ElementRef::wrap(node) {
                    element_or_ancestor_hidden(element)
                } else {
                    node.value().as_text().is_some_and(|text| {
                        is_template_dominated_text(text)
                            && !node.ancestors().filter_map(scraper::ElementRef::wrap).any(
                                |element| is_template_literal_container(element.value().name()),
                            )
                    })
                };
                remove.then(|| node.id())
            })
            .collect::<Vec<_>>();
    for id in removals {
        if let Some(mut node) = document.tree.get_mut(id) {
            node.detach();
        }
    }
    let root = document.tree.get(root_id).and_then(scraper::ElementRef::wrap);
    let source = head + &root.map_or_else(String::new, |element| element.html());
    let mut warnings = Vec::new();
    if decoded.had_errors {
        warnings.push(format!(
            "html payload required replacement characters while decoding with {}",
            decoded.charset
        ));
    }
    if outbound_links.len() == HTML_LINK_LIMIT {
        warnings.push("outbound link collection reached the configured limit".to_string());
    }
    if outbound_resources.len() == HTML_RESOURCE_LIMIT {
        warnings.push("outbound resource collection reached the configured limit".to_string());
    }
    Ok(PreparedHtml {
        source,
        metadata: HtmlExtractionMetadata {
            title,
            charset: decoded.charset,
            content_root_tag,
            outbound_links,
            outbound_resources,
            description: None,
            open_graph: Default::default(),
            structured_data: Vec::new(),
        },
        warnings,
        media,
        head_has_meta_tags,
    })
}

impl PreparedHtml {
    /// Keep Xberg's page metadata separate from searchable text and crawl policy.
    pub fn finish(
        mut self,
        document: &xberg::types::ExtractedDocument,
    ) -> (String, HtmlExtractionMetadata, Vec<String>) {
        let mut has_generated_metadata = self.head_has_meta_tags;
        if let Some(xberg::types::FormatMetadata::Html(metadata)) = &document.metadata.format {
            has_generated_metadata |= metadata.title.is_some()
                || metadata.canonical_url.is_some()
                || metadata.base_href.is_some();
            self.metadata.description.clone_from(&metadata.description);
            self.metadata.open_graph.clone_from(&metadata.open_graph);
            self.metadata.structured_data.clone_from(&metadata.structured_data);
        }
        let body = html_markdown_body(&document.content, has_generated_metadata);
        let mut blocks = Vec::new();
        if let Some(title) = self
            .metadata
            .title
            .as_deref()
            .filter(|_| !body.trim().is_empty() || !self.media.is_empty())
        {
            blocks.push(format!("# {title}"));
        }
        blocks.push(body.to_owned());
        blocks.extend(self.media);
        let content = blocks.join("\n\n");
        if content.trim().is_empty() {
            self.warnings.push("html page did not yield readable main content".into());
        }
        (content, self.metadata, self.warnings)
    }
}

fn html_markdown_body(markdown: &str, has_generated_metadata: bool) -> &str {
    // Xberg can serialize HTML metadata both as typed fields and at the start of
    // Markdown. Discard its generated prefix, not thematic breaks in the body.
    if has_generated_metadata
        && let Some(prefix) = markdown.strip_prefix("---\n")
        && let Some((fields, body)) = prefix.split_once("\n---\n")
        && fields.lines().all(|line| {
            line.starts_with("title: ")
                || line.starts_with("base: ")
                || line.starts_with("canonical: ")
                || (line.starts_with("meta-") || line.starts_with("\"meta-")) && line.contains(": ")
        })
    {
        return body.trim_start_matches('\n');
    }
    markdown
}

fn project_html_content(
    content: &str,
    metadata: &HtmlExtractionMetadata,
) -> Result<ExtractionOutput> {
    Ok(html_output(content, serde_json::to_value(metadata)?, Vec::new()))
}

pub(super) fn html_output(
    content: &str,
    source_map: serde_json::Value,
    warnings: Vec<String>,
) -> ExtractionOutput {
    let layout = build_text_layout_from_content(content);
    ExtractionOutput {
        extraction_kind: HTML_EXTRACTION_KIND.to_owned(),
        content_text: layout.content_text,
        page_count: Some(1),
        warnings,
        source_metadata: ExtractionSourceMetadata {
            source_format: HTML_EXTRACTION_KIND.to_owned(),
            page_count: Some(1),
            line_count: i32::try_from(layout.structure_hints.lines.len()).unwrap_or(i32::MAX),
        },
        structure_hints: layout.structure_hints,
        source_map,
        provider_kind: None,
        model_name: None,
        usage_json: serde_json::json!({}),
        extracted_images: Vec::new(),
    }
}

pub(super) fn project_native_html(
    native: &crate::integrations::extraction_protocol::Extraction,
) -> Result<ExtractionOutput> {
    let metadata = native.html.as_ref().ok_or_else(|| anyhow::anyhow!("missing HTML metadata"))?;
    project_html_content(&native.content, metadata)
}

pub(crate) fn matches_html_capture_source(source_map: &serde_json::Value, checksum: &str) -> bool {
    use crate::integrations::extraction_protocol::{CONTRACT, PRODUCER, PROFILE};
    let provenance = &source_map["native_extraction"];
    checksum.strip_prefix("sha256:").is_some_and(|digest| {
        provenance["source_sha256"].as_str() == Some(digest)
            && provenance["contract"] == CONTRACT
            && provenance["producer"] == PRODUCER
            && provenance["profile"] == PROFILE
            && provenance["source_format"] == "html"
    })
}

#[derive(Default)]
pub(crate) struct HtmlCrawlTargets {
    pub(crate) preferred_url: Option<String>,
    pub(crate) outbound: Vec<String>,
}

pub(crate) fn inspect_html_crawl_targets(
    file_bytes: &[u8],
    mime_type: Option<&str>,
    base_url: &str,
    file_name: &str,
    follow_links: bool,
) -> HtmlCrawlTargets {
    if file_bytes.len() > HTML_PARSE_LIMIT_BYTES {
        return HtmlCrawlTargets::default();
    }
    let followable_html = mime_type.map_or_else(
        || {
            let prefix = &file_bytes[..file_bytes.len().min(HTML_CHARSET_SCAN_BYTES)];
            payload_looks_like_html_document(&String::from_utf8_lossy(prefix))
        },
        |mime| {
            mime.split(';').next().is_some_and(|media_type| {
                matches!(media_type.trim(), "text/html" | "application/xhtml+xml")
            })
        },
    );
    if !followable_html
        && !is_html_text_payload(
            detect_upload_file_kind(Some(file_name), mime_type, file_bytes),
            Some(file_name),
            mime_type,
            file_bytes,
        )
    {
        return HtmlCrawlTargets::default();
    }
    let Ok((_, document)) = parse_html(file_bytes, mime_type) else {
        return HtmlCrawlTargets::default();
    };
    let preferred_url = preferred_url(&document, base_url);
    let mut outbound = Vec::new();
    if follow_links && followable_html {
        let root = select_content_root(&document).unwrap_or_else(|| document.root_element());
        outbound = collect_outbound_links(root);
        let mut seen: std::collections::HashSet<_> = outbound.iter().cloned().collect();
        outbound.extend(
            collect_outbound_resources(root).into_iter().filter(|url| seen.insert(url.clone())),
        );
    }
    HtmlCrawlTargets { preferred_url, outbound }
}

fn preferred_url(document: &Html, base_url: &str) -> Option<String> {
    let selector = parse_selector("link[href]")?;
    let base = Url::parse(base_url).ok()?;

    document.select(&selector).find_map(|element| {
        let rel = element.value().attr("rel")?;
        const PREFERRED_URL_REL: &str = "canonical";
        if !rel.split_ascii_whitespace().any(|part| part.eq_ignore_ascii_case(PREFERRED_URL_REL)) {
            return None;
        }
        let href = element.value().attr("href")?.trim();
        if href.is_empty() {
            return None;
        }
        let resolved = base.join(href).ok()?;
        normalize_absolute_url(resolved.as_str()).ok()
    })
}

#[must_use]
pub fn payload_looks_like_html_document(text: &str) -> bool {
    let prefix = text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .chars()
        .take(512)
        .collect::<String>()
        .to_ascii_lowercase();
    prefix.starts_with("<!doctype html")
        || prefix.starts_with("<html")
        || prefix.starts_with("<head")
        || prefix.starts_with("<body")
        || prefix.starts_with("<main")
        || prefix.starts_with("<article")
        || prefix.contains("<html")
        || prefix.contains("<body")
}

#[cfg(test)]
mod tests;
