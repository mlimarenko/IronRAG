use std::fmt;

use serde::Serialize;

use super::{UploadFileKind, mime_detection::detect_declared_upload_file_kind};

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UploadRejectionDetails {
    pub file_name: Option<String>,
    pub rejection_kind: Option<String>,
    pub detected_format: Option<String>,
    pub mime_type: Option<String>,
    pub file_size_bytes: Option<u64>,
    pub upload_limit_mb: Option<u64>,
    pub rejection_cause: String,
    pub operator_action: String,
}

/// Why a payload did not yield an extraction plan.
///
/// Declared at the point where the failure is produced so no downstream
/// consumer has to infer the category from a message or a failure-code string.
/// It separates a payload the server can never ingest from an infrastructure,
/// provider or operator-configuration fault that a retry may clear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractionFailureClass {
    /// Deterministic content rejection: the same payload cannot succeed on a
    /// retry. This is the only class that maps to the operation disposition
    /// `content_unsupported`.
    ContentInvalid,
    /// Operational/transient fault (infrastructure, provider, worker
    /// resources): the same payload may extract on a retry.
    OperationalRetryable,
    /// Operational fault that is terminal for this attempt but is not a content
    /// rejection (for example a memory-budget failure or a configuration gap).
    OperationalTerminal,
}

#[derive(Debug, Clone)]
pub struct UploadAdmissionError {
    error_kind: &'static str,
    message: String,
    details: Box<UploadRejectionDetails>,
    /// How a consumer must treat this rejection. `None` means the rejection was
    /// produced before any content verdict existed — a malformed or truncated
    /// multipart body, an oversized request, or a missing part. Those bytes may
    /// be incomplete or the request itself invalid, so `None` is never a
    /// statement about the payload's content and must be treated as
    /// operational. Only [`Self::from_file_extract_error`] sets `Some`, copying
    /// the class the extraction producer decided in
    /// [`FileExtractError::failure_class`].
    extraction_failure_class: Option<ExtractionFailureClass>,
    pub vision_calls: Vec<crate::shared::extraction::image::VisionCallReceipt>,
    pub provider_call_id: Option<uuid::Uuid>,
}

impl UploadAdmissionError {
    #[must_use]
    pub fn invalid_multipart_payload() -> Self {
        Self {
            error_kind: "multipart_stream_failure",
            message: "multipart upload stream failed".to_string(),
            extraction_failure_class: None,
            vision_calls: Vec::new(),
            provider_call_id: None,
            details: Box::new(UploadRejectionDetails {
                file_name: None,
                rejection_kind: Some("multipart_stream_failure".to_string()),
                detected_format: None,
                mime_type: None,
                file_size_bytes: None,
                upload_limit_mb: None,
                rejection_cause:
                    "The multipart upload stream could not be parsed into complete fields."
                        .to_string(),
                operator_action:
                    "Retry the upload using a standard multipart/form-data request body."
                        .to_string(),
            }),
        }
    }

    #[must_use]
    pub fn invalid_file_body(file_name: Option<&str>, mime_type: Option<&str>) -> Self {
        Self::invalid_file_body_with_cause(
            file_name,
            mime_type,
            "The upload stream could not be read into a complete file body.".to_string(),
        )
    }

    #[must_use]
    pub fn invalid_file_body_with_cause(
        file_name: Option<&str>,
        mime_type: Option<&str>,
        rejection_cause: String,
    ) -> Self {
        let detected_format = detect_declared_upload_file_kind(file_name, mime_type)
            .map(|kind| kind.display_name().to_string());
        let message = file_name.map_or_else(
            || "invalid file body".to_string(),
            |name| format!("invalid file body for {name}"),
        );
        Self {
            error_kind: "invalid_file_body",
            message,
            extraction_failure_class: None,
            vision_calls: Vec::new(),
            provider_call_id: None,
            details: Box::new(UploadRejectionDetails {
                file_name: file_name.map(str::to_string),
                rejection_kind: Some("invalid_file_body".to_string()),
                detected_format,
                mime_type: mime_type.map(str::to_string),
                file_size_bytes: None,
                upload_limit_mb: None,
                rejection_cause,
                operator_action:
                    "Retry the upload; if it keeps failing, upload the file individually to isolate the broken part."
                        .to_string(),
            }),
        }
    }

    #[must_use]
    pub fn multipart_stream_failure(
        file_name: Option<&str>,
        mime_type: Option<&str>,
        rejection_cause: impl Into<String>,
    ) -> Self {
        let detected_format = detect_declared_upload_file_kind(file_name, mime_type)
            .map(|kind| kind.display_name().to_string());
        let message = file_name.map_or_else(
            || "multipart upload stream failed".to_string(),
            |name| format!("multipart upload stream failed for {name}"),
        );
        Self {
            error_kind: "multipart_stream_failure",
            message,
            extraction_failure_class: None,
            vision_calls: Vec::new(),
            provider_call_id: None,
            details: Box::new(UploadRejectionDetails {
                file_name: file_name.map(str::to_string),
                rejection_kind: Some("multipart_stream_failure".to_string()),
                detected_format,
                mime_type: mime_type.map(str::to_string),
                file_size_bytes: None,
                upload_limit_mb: None,
                rejection_cause: rejection_cause.into(),
                operator_action:
                    "Retry the upload; if it keeps failing, re-export the file and upload it individually."
                        .to_string(),
            }),
        }
    }

    #[must_use]
    pub fn file_too_large(
        file_name: &str,
        mime_type: Option<&str>,
        file_size_bytes: u64,
        upload_limit_mb: u64,
    ) -> Self {
        let detected_format = detect_declared_upload_file_kind(Some(file_name), mime_type)
            .map(|kind| kind.display_name().to_string());
        Self {
            error_kind: "upload_limit_exceeded",
            message: format!("file {file_name} exceeds the {upload_limit_mb} MB upload limit"),
            extraction_failure_class: None,
            vision_calls: Vec::new(),
            provider_call_id: None,
            details: Box::new(UploadRejectionDetails {
                file_name: Some(file_name.to_string()),
                rejection_kind: Some("upload_limit_exceeded".to_string()),
                detected_format,
                mime_type: mime_type.map(str::to_string),
                file_size_bytes: Some(file_size_bytes),
                upload_limit_mb: Some(upload_limit_mb),
                rejection_cause: "The file is larger than the configured upload size limit."
                    .to_string(),
                operator_action:
                    "Upload a smaller file, split the document, or raise the configured upload limit."
                        .to_string(),
            }),
        }
    }

    #[must_use]
    pub fn upload_batch_too_large(total_size_bytes: u64, upload_limit_mb: u64) -> Self {
        Self {
            error_kind: "upload_limit_exceeded",
            message: format!("upload batch exceeds the {upload_limit_mb} MB upload limit"),
            extraction_failure_class: None,
            vision_calls: Vec::new(),
            provider_call_id: None,
            details: Box::new(UploadRejectionDetails {
                file_name: None,
                rejection_kind: Some("upload_limit_exceeded".to_string()),
                detected_format: None,
                mime_type: None,
                file_size_bytes: Some(total_size_bytes),
                upload_limit_mb: Some(upload_limit_mb),
                rejection_cause:
                    "The total decoded upload batch is larger than the configured upload size limit."
                        .to_string(),
                operator_action:
                    "Split the batch into smaller uploads, reduce document size, or raise the configured upload limit."
                        .to_string(),
            }),
        }
    }

    #[must_use]
    pub fn request_body_too_large(upload_limit_mb: u64) -> Self {
        Self {
            error_kind: "upload_limit_exceeded",
            message: format!("request body exceeded the {upload_limit_mb} MB upload limit"),
            extraction_failure_class: None,
            vision_calls: Vec::new(),
            provider_call_id: None,
            details: Box::new(UploadRejectionDetails {
                file_name: None,
                rejection_kind: Some("upload_limit_exceeded".to_string()),
                detected_format: None,
                mime_type: None,
                file_size_bytes: None,
                upload_limit_mb: Some(upload_limit_mb),
                rejection_cause:
                    "The MCP request body exceeded the configured upload size limit before it could be fully buffered."
                        .to_string(),
                operator_action:
                    "Split the upload into smaller calls, reduce document size, or raise the configured upload limit."
                        .to_string(),
            }),
        }
    }

    #[must_use]
    pub fn streaming_size_limit_exceeded(
        file_name: Option<&str>,
        mime_type: Option<&str>,
        upload_limit_mb: u64,
    ) -> Self {
        let detected_format = detect_declared_upload_file_kind(file_name, mime_type)
            .map(|kind| kind.display_name().to_string());
        let message = file_name.map_or_else(
            || format!("upload exceeded the {upload_limit_mb} MB size limit"),
            |name| format!("file {name} exceeded the {upload_limit_mb} MB upload limit"),
        );
        Self {
            error_kind: "upload_limit_exceeded",
            message,
            extraction_failure_class: None,
            vision_calls: Vec::new(),
            provider_call_id: None,
            details: Box::new(UploadRejectionDetails {
                file_name: file_name.map(str::to_string),
                rejection_kind: Some("upload_limit_exceeded".to_string()),
                detected_format,
                mime_type: mime_type.map(str::to_string),
                file_size_bytes: None,
                upload_limit_mb: Some(upload_limit_mb),
                rejection_cause:
                    "The upload stream exceeded the configured upload size limit before the file body was fully read."
                        .to_string(),
                operator_action:
                    "Upload a smaller file, split the document, or raise the configured upload limit."
                        .to_string(),
            }),
        }
    }

    #[must_use]
    pub fn missing_upload_file(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            error_kind: "missing_upload_file",
            message: message.clone(),
            extraction_failure_class: None,
            vision_calls: Vec::new(),
            provider_call_id: None,
            details: Box::new(UploadRejectionDetails {
                file_name: None,
                rejection_kind: Some("missing_upload_file".to_string()),
                detected_format: None,
                mime_type: None,
                file_size_bytes: None,
                upload_limit_mb: None,
                rejection_cause: message,
                operator_action: "Attach a file field named `file` and retry.".to_string(),
            }),
        }
    }

    #[must_use]
    pub fn from_file_extract_error(
        file_name: &str,
        mime_type: Option<&str>,
        file_size_bytes: u64,
        error: &FileExtractError,
    ) -> Self {
        let error_kind = error.error_kind();
        let message = error.to_string();
        Self {
            error_kind,
            vision_calls: error.vision_calls().to_vec(),
            provider_call_id: error.provider_call_id(),
            extraction_failure_class: Some(error.failure_class()),
            details: Box::new(UploadRejectionDetails {
                file_name: Some(file_name.to_string()),
                rejection_kind: Some(error_kind.to_string()),
                detected_format: Some(error.detected_kind().display_name().to_string()),
                mime_type: mime_type.map(str::to_string),
                file_size_bytes: Some(file_size_bytes),
                upload_limit_mb: None,
                rejection_cause: error.rejection_cause(),
                operator_action: error.operator_action().to_string(),
            }),
            message,
        }
    }

    #[must_use]
    pub const fn error_kind(&self) -> &'static str {
        self.error_kind
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    #[must_use]
    pub const fn details(&self) -> &UploadRejectionDetails {
        &self.details
    }

    /// The typed category the producer assigned to this rejection, when one
    /// exists. A consumer decides the operation disposition from it, never from
    /// [`Self::error_kind`]. `None` is a request-level rejection that carries no
    /// content verdict and must be treated as operational.
    #[must_use]
    pub const fn extraction_failure_class(&self) -> Option<ExtractionFailureClass> {
        self.extraction_failure_class
    }
}

impl fmt::Display for UploadAdmissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for UploadAdmissionError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileExtractError {
    VisionFailed {
        file_kind: UploadFileKind,
        class: ExtractionFailureClass,
        message: String,
        calls: Vec<crate::shared::extraction::image::VisionCallReceipt>,
        /// Reserved billing provider-call row of the failed physical Vision
        /// attempt, set only when a reservation had already succeeded. Never
        /// synthesized by the extraction boundary.
        provider_call_id: Option<uuid::Uuid>,
    },
    UnsupportedBinary,
    InvalidUtf8,
    ExtractionFailed {
        file_kind: UploadFileKind,
        /// Why extraction failed, decided at the construction site. A message
        /// prefix is never parsed to recover this.
        class: ExtractionFailureClass,
        message: String,
    },
}

impl fmt::Display for FileExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedBinary => write!(
                f,
                "unsupported file type; only text, pdf, docx, odt, tabular (csv, tsv, xls, xlsx, xlsb, ods), pptx, and image uploads are accepted"
            ),
            Self::InvalidUtf8 => {
                write!(f, "selected file is treated as text-like but could not be decoded as utf-8")
            }
            Self::ExtractionFailed { message, .. } | Self::VisionFailed { message, .. } => {
                write!(f, "{message}")
            }
        }
    }
}

impl std::error::Error for FileExtractError {}

impl FileExtractError {
    pub fn vision_calls(&self) -> &[crate::shared::extraction::image::VisionCallReceipt] {
        match self {
            Self::VisionFailed { calls, .. } => calls,
            _ => &[],
        }
    }

    /// Reserved billing provider-call row of the failed physical Vision attempt,
    /// when a reservation had already succeeded. `None` means no reservation
    /// was made for the failed attempt or the failure is not a Vision failure.
    #[must_use]
    pub const fn provider_call_id(&self) -> Option<uuid::Uuid> {
        match self {
            Self::VisionFailed { provider_call_id, .. } => *provider_call_id,
            _ => None,
        }
    }
    #[must_use]
    pub const fn detected_kind(&self) -> UploadFileKind {
        match self {
            Self::UnsupportedBinary => UploadFileKind::Binary,
            Self::InvalidUtf8 => UploadFileKind::TextLike,
            Self::ExtractionFailed { file_kind, .. } | Self::VisionFailed { file_kind, .. } => {
                *file_kind
            }
        }
    }

    /// The typed failure category. `UnsupportedBinary` and `InvalidUtf8` are
    /// deterministic content rejections; an `ExtractionFailed` carries the
    /// class its construction site decided. A consumer must never derive the
    /// class from [`Self::error_kind`], because `upload_extraction_failed` now
    /// covers both a content rejection and an operational fault.
    #[must_use]
    pub const fn failure_class(&self) -> ExtractionFailureClass {
        match self {
            Self::UnsupportedBinary | Self::InvalidUtf8 => ExtractionFailureClass::ContentInvalid,
            Self::ExtractionFailed { class, .. } | Self::VisionFailed { class, .. } => *class,
        }
    }

    #[must_use]
    pub const fn error_kind(&self) -> &'static str {
        match self {
            Self::UnsupportedBinary => "unsupported_upload_type",
            Self::InvalidUtf8 => "invalid_text_encoding",
            Self::ExtractionFailed { .. } | Self::VisionFailed { .. } => "upload_extraction_failed",
        }
    }

    #[must_use]
    pub fn rejection_cause(&self) -> String {
        match self {
            Self::UnsupportedBinary => {
                "The file type is not supported for upload ingestion.".to_string()
            }
            Self::InvalidUtf8 => {
                "The file was detected as text-like but could not be decoded as UTF-8.".to_string()
            }
            Self::ExtractionFailed { message, .. } | Self::VisionFailed { message, .. } => {
                message.clone()
            }
        }
    }

    #[must_use]
    pub const fn operator_action(&self) -> &'static str {
        match self {
            Self::UnsupportedBinary => {
                "Upload a TXT, MD, PDF, DOCX, XLS, XLSX, XLSB, ODS, PPTX, or supported image file instead."
            }
            Self::InvalidUtf8 => {
                "Re-save the file as UTF-8 text or upload a format with a dedicated parser."
            }
            Self::ExtractionFailed { .. } | Self::VisionFailed { .. } => {
                "Retry the upload; if it keeps failing, inspect the file parser path for this format."
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultipartFileBodyErrorKind {
    StreamFailure,
    InvalidBody,
    SizeLimit,
}

fn normalize_upload_rejection_cause(message: &str) -> String {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        "The upload stream could not be decoded into a complete file body.".to_string()
    } else {
        trimmed.to_string()
    }
}

#[must_use]
pub fn multipart_file_body_error(
    file_name: Option<&str>,
    mime_type: Option<&str>,
    upload_limit_mb: u64,
    failure_kind: MultipartFileBodyErrorKind,
    error_message: &str,
) -> UploadAdmissionError {
    match failure_kind {
        MultipartFileBodyErrorKind::SizeLimit => {
            UploadAdmissionError::streaming_size_limit_exceeded(
                file_name,
                mime_type,
                upload_limit_mb,
            )
        }
        MultipartFileBodyErrorKind::StreamFailure => {
            UploadAdmissionError::multipart_stream_failure(
                file_name,
                mime_type,
                normalize_upload_rejection_cause(error_message),
            )
        }
        MultipartFileBodyErrorKind::InvalidBody => {
            UploadAdmissionError::invalid_file_body_with_cause(
                file_name,
                mime_type,
                normalize_upload_rejection_cause(error_message),
            )
        }
    }
}
