use std::collections::HashSet;

use ironrag_contracts::assistant::semantic_verification::{
    SEMANTIC_VERIFICATION_PROTOCOL_VERSION, SemanticAssessment, SemanticClaimSupport,
    SemanticCompleteness, SemanticEvidenceLink, SemanticEvidenceScope, SemanticFailureCode,
    SemanticMissingCaveat, SemanticPassageRef, SemanticResponseClassification, SemanticSourceEntry,
    SemanticUnitVerdict, SemanticVerificationOutcome, SemanticVerificationReport,
    SemanticWordCountClaim, SemanticWordDocumentCountClaim,
};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    ClarificationBasis, ClarificationDecision, ClarificationResolution, MAX_CAVEAT_UTF8_BYTES,
    MAX_EVIDENCE_UTF8_BYTES, MAX_LINKS_PER_UNIT, MAX_MISSING_CAVEATS, MAX_OUTPUT_TOKENS,
    MAX_OUTPUT_UTF8_BYTES, PreparedSemanticVerification, SelectionConfirmation,
    SemanticClarification,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SemanticOutputStatus {
    Complete,
    Truncated,
}

/// Transport completion metadata is supplied by the gateway, never parsed from
/// model-authored JSON. Unknown token usage still has the independent byte cap.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StructuredSemanticOutput<'a> {
    pub(crate) json: &'a str,
    pub(crate) status: SemanticOutputStatus,
    pub(crate) output_tokens: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum SemanticValidationError {
    #[error("structured output was truncated")]
    Truncated,
    #[error("structured output exceeds a byte or token bound")]
    OutputTooLarge,
    #[error("response is not a strict semantic JSON object")]
    InvalidJson,
    #[error("response protocol or checked-input identity does not match")]
    IdentityMismatch,
    #[error("unit coverage is missing, duplicated or unknown")]
    InvalidUnitCoverage,
    #[error("an evidence passage refers to an unknown handle")]
    UnknownPassage,
    #[error("an evidence link does not match exact source bytes")]
    InvalidEvidenceLink,
    #[error("the same evidence span is repeated within one assessment")]
    DuplicateEvidence,
    #[error("a support or completeness assessment lacks required source links")]
    MissingEvidence,
    #[error("supported document absence requires proven complete-document scope")]
    IncompleteDocumentScope,
    #[error("response classification, claims and completeness are inconsistent")]
    IncoherentAssessment,
    #[error("clarification resolution coverage is missing, duplicated or unknown")]
    InvalidClarificationCoverage,
    #[error("clarification resolution is incomplete or invalid")]
    InvalidClarificationDecision,
    #[error("clarification resolution is incoherent with its decision")]
    IncoherentClarification,
    #[error("assessment collections or text exceed protocol limits")]
    AssessmentTooLarge,
}

impl SemanticValidationError {
    pub(crate) const fn failure_code(self) -> SemanticFailureCode {
        match self {
            Self::Truncated
            | Self::OutputTooLarge
            | Self::InvalidJson
            | Self::AssessmentTooLarge => SemanticFailureCode::InvalidResponse,
            _ => SemanticFailureCode::InvalidProvenance,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProviderAssessment {
    protocol_version: u32,
    question_sha256: String,
    checked_answer_sha256: String,
    evidence_manifest_sha256: String,
    units: Vec<ProviderObject<ProviderUnitVerdict>>,
    completeness: SemanticCompleteness,
    missing_caveats: Vec<ProviderObject<ProviderMissingCaveat>>,
    response_classification: SemanticResponseClassification,
    #[serde(default, deserialize_with = "present_resolutions")]
    clarification_resolutions: Option<Vec<ProviderObject<ProviderClarificationResolution>>>,
}

fn present_resolutions<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<ProviderObject<ProviderClarificationResolution>>>, D::Error> {
    Vec::deserialize(deserializer).map(Some)
}

fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProviderClarificationResolution {
    clarification_id: String,
    decision: ProviderClarificationDecision,
    #[serde(deserialize_with = "required_nullable")]
    candidate_id: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    selection: Option<ProviderSelectionAssertion>,
    evidence: Vec<ProviderObject<ProviderEvidenceLink>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProviderSelectionAssertion {
    criterion_context_sha256: String,
    selection_unit_id: String,
    confirmed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProviderClarificationDecision {
    UserCriterion,
    SourceApplicability,
    Unresolved,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProviderUnitVerdict {
    unit_id: String,
    support: SemanticClaimSupport,
    asserts_document_absence: bool,
    evidence: Vec<ProviderObject<ProviderEvidenceLink>>,
    #[serde(default)]
    word_count_claims: Vec<ProviderObject<SemanticWordCountClaim>>,
    #[serde(default)]
    word_document_count_claims: Vec<ProviderObject<SemanticWordDocumentCountClaim>>,
    #[serde(rename = "mustPreservePassages")]
    must_preserve: Vec<ProviderObject<ProviderEvidenceLink>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProviderMissingCaveat {
    description: String,
    evidence: Vec<ProviderObject<ProviderEvidenceLink>>,
}

/// Only an opaque passage handle crosses the provider boundary. Authoritative
/// identities, exact quotes and byte positions are resolved by the server.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProviderEvidenceLink {
    passage_id: String,
}

#[derive(Debug)]
struct ProviderObject<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for ProviderObject<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = ProviderObject<T>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a semantic response object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(ProviderObject)
            }
        }

        // Struct derives also accept positional sequences; the JSON protocol does not.
        deserializer.deserialize_map(ObjectVisitor(std::marker::PhantomData))
    }
}

pub(crate) const MAX_REQUIRED_VERBATIM_SPANS: usize = 16;
const MAX_REQUIRED_VERBATIM_CHARS: usize = 512;
const MAX_REQUIRED_VERBATIM_BYTES: usize = 8 * 1024;

pub(crate) fn validate_verbatim_passages<'a>(
    sources: &'a [SemanticSourceEntry],
    passages: &[SemanticPassageRef],
) -> Result<Vec<&'a str>, SemanticValidationError> {
    if passages.len() > MAX_REQUIRED_VERBATIM_SPANS {
        return Err(SemanticValidationError::AssessmentTooLarge);
    }
    let mut positions = HashSet::new();
    let mut seen_text = HashSet::new();
    let mut bytes = 0;
    let mut required = Vec::new();
    for passage in passages {
        let source = sources
            .iter()
            .find(|source| source.source_id == passage.source_id)
            .ok_or(SemanticValidationError::InvalidEvidenceLink)?;
        let exact = source
            .text
            .get(passage.span.start..passage.span.end)
            .filter(|text| !text.trim().is_empty())
            .ok_or(SemanticValidationError::InvalidEvidenceLink)?;
        if !positions.insert((&passage.source_id, passage.span.start, passage.span.end)) {
            return Err(SemanticValidationError::DuplicateEvidence);
        }
        if exact.chars().count() > MAX_REQUIRED_VERBATIM_CHARS {
            return Err(SemanticValidationError::AssessmentTooLarge);
        }
        if seen_text.insert(exact) {
            bytes += exact.len();
            if bytes > MAX_REQUIRED_VERBATIM_BYTES {
                return Err(SemanticValidationError::AssessmentTooLarge);
            }
            required.push(exact);
        }
    }
    Ok(required)
}

/// Strict schema for the existing structured gateway. Parsing also enforces
/// semantic cross-field invariants and provenance that JSON Schema cannot prove.
pub(crate) fn response_json_schema(prepared: &PreparedSemanticVerification) -> Value {
    let unit_ids: Vec<_> = prepared.units().iter().map(|unit| &unit.unit_id).collect();
    let passage_ids: Vec<_> = prepared.passages().iter().map(|passage| &passage.handle).collect();
    let link_ref = json!({"$ref":"#/$defs/passageRef"});
    let passage_limit = if passage_ids.is_empty() { 0 } else { MAX_LINKS_PER_UNIT };
    let links = |minimum: usize| json!({"type":"array","minItems":minimum.min(passage_limit),"maxItems":passage_limit,"items":link_ref});
    let mut schema = json!({
        "type":"object", "additionalProperties":false,
        "$defs":{
            "passageRef":{
                "type":"object", "additionalProperties":false,
                "properties":{
                    "passageId":{"type":"string","enum":passage_ids}
                }, "required":["passageId"]
            }
        },
        "properties":{
            "protocolVersion":{"type":"integer","enum":[SEMANTIC_VERIFICATION_PROTOCOL_VERSION]},
            "questionSha256":{"type":"string","enum":[prepared.question_sha256()]},
            "checkedAnswerSha256":{"type":"string","enum":[prepared.answer_sha256()]},
            "evidenceManifestSha256":{"type":"string","enum":[prepared.manifest_sha256()]},
            "units":{"type":"array","minItems":prepared.units().len(),"maxItems":prepared.units().len(),"items":{
                "type":"object","additionalProperties":false,
                "properties":{
                    "unitId":{"type":"string","enum":unit_ids.clone()},
                    "support":{"type":"string","enum":["supported","contradicted","insufficient_evidence","mixed","no_factual_claims"]},
                    "assertsDocumentAbsence":{"type":"boolean"},
                    "evidence":links(0),
                    "mustPreservePassages":links(0)
                },"required":["unitId","support","assertsDocumentAbsence","evidence","mustPreservePassages"]
            }},
            "completeness":{"type":"string","enum":["complete","missing_essential_caveats","undetermined"]},
            "missingCaveats":{"type":"array","maxItems":MAX_MISSING_CAVEATS,"items":{
                "type":"object","additionalProperties":false,
                "properties":{
                    "description":{"type":"string","minLength":1,"maxLength":MAX_CAVEAT_UTF8_BYTES},
                    "evidence":links(1)
                },"required":["description","evidence"]
            }},
            "responseClassification":{"type":"string","enum":["factual_answer","correct_source_bounded_abstention","false_refusal","unresolved_refusal"]}
        },
        "required":["protocolVersion","questionSha256","checkedAnswerSha256","evidenceManifestSha256","units","completeness","missingCaveats","responseClassification"]
    });
    if passage_ids.is_empty() {
        schema["$defs"]["passageRef"]["properties"]["passageId"] = json!({"type":"string"});
        schema["properties"]["missingCaveats"]["maxItems"] = json!(0);
    }
    if !prepared.word_counts.is_empty() {
        let count_ids: Vec<_> =
            prepared.word_counts.iter().map(|count| &count.evidence_id).collect();
        let items = &mut schema["properties"]["units"]["items"];
        items["properties"]["wordCountClaims"] = json!({
            "type":"array", "maxItems":MAX_LINKS_PER_UNIT, "items":{
                "type":"object", "additionalProperties":false,
                "properties":{
                    "evidenceId":{"type":"string","enum":count_ids},
                    "documentIndex":{"type":["integer","null"],"minimum":0},
                    "occurrences":{"type":"integer","minimum":0},
                    "assertion":{"type":"string","minLength":1,"maxLength":512},
                    "scope":{"type":"string","enum":["library","authorized_documents","document"]}
                },
                "required":["evidenceId","documentIndex","occurrences","assertion","scope"]
            }
        });
        items["properties"]["wordDocumentCountClaims"] = json!({
            "type":"array", "maxItems":MAX_LINKS_PER_UNIT, "items":{
                "type":"object", "additionalProperties":false,
                "properties":{
                    "evidenceId":{"type":"string","enum":count_ids},
                    "matchingDocuments":{"type":"integer","minimum":0},
                    "assertion":{"type":"string","minLength":1,"maxLength":512},
                    "scope":{"type":"string","enum":["library","authorized_documents"]}
                },
                "required":["evidenceId","matchingDocuments","assertion","scope"]
            }
        });
        if let Some(required) = items["required"].as_array_mut() {
            required.push(json!("wordCountClaims"));
            required.push(json!("wordDocumentCountClaims"));
        }
    } else if !passage_ids.is_empty() {
        // Without count witnesses, only a passage can support a factual verdict.
        let items = &mut schema["properties"]["units"]["items"];
        let mut factual = items.take();
        let mut other = factual.clone();
        factual["properties"]["support"]["enum"] = json!(["supported", "contradicted", "mixed"]);
        factual["properties"]["evidence"] = links(1);
        other["properties"]["support"]["enum"] =
            json!(["insufficient_evidence", "no_factual_claims"]);
        *items = json!({"anyOf":[factual, other]});
    }
    if !prepared.clarifications.is_empty() {
        let clarification_ids: Vec<_> = prepared
            .clarifications
            .iter()
            .map(|clarification| &clarification.clarification_id)
            .collect();
        let candidate_ids: Vec<_> = prepared
            .clarifications
            .iter()
            .flat_map(|clarification| {
                clarification.candidates.iter().map(|candidate| &candidate.candidate_id)
            })
            .collect();
        let mut candidate_id_enum =
            candidate_ids.into_iter().map(|id| json!(id)).collect::<Vec<_>>();
        candidate_id_enum.push(Value::Null);
        schema["properties"]["clarificationResolutions"] = json!({
            "type":"array",
            "minItems":prepared.clarifications.len(),
            "maxItems":prepared.clarifications.len(),
            "items":{
                "type":"object","additionalProperties":false,
                "properties":{
                    "clarificationId":{"type":"string","enum":clarification_ids},
                    "decision":{"type":"string","enum":["user_criterion","source_applicability","unresolved"]},
                    "candidateId":{"type":["string","null"],"enum":candidate_id_enum},
                    "selection":{"type":["object","null"],"additionalProperties":false,
                        "properties":{
                            "criterionContextSha256":{"type":"string","enum":[prepared.question_sha256()]},
                            "selectionUnitId":{"type":"string","enum":unit_ids},
                            "confirmed":{"type":"boolean"}
                        },
                        "required":["criterionContextSha256","selectionUnitId","confirmed"]
                    },
                    "evidence":links(0)
                },
                "required":["clarificationId","decision","candidateId","selection","evidence"]
            }
        });
        if let Some(required) = schema["required"].as_array_mut() {
            required.push(json!("clarificationResolutions"));
        }
    }
    schema
}

fn other_candidate_labels(prepared: &SemanticClarification, selected: usize) -> Vec<&str> {
    prepared
        .candidates
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != selected)
        .map(|(_, candidate)| candidate.label.as_str())
        .filter(|label| !label.trim().is_empty())
        .collect()
}

/// Match a complete label, not a prefix inside a longer word-like token.
/// `Route A` must not match inside `Route AB`; punctuation and whitespace
/// separate labels. This is a generic character-boundary rule, not a language
/// dictionary or grammar.
fn label_occurs(text: &str, label: &str) -> bool {
    if label.is_empty() {
        return false;
    }
    let boundary = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '-');
    text.match_indices(label).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + label.len()..].chars().next();
        !before.is_some_and(boundary) && !after.is_some_and(boundary)
    })
}

impl PreparedSemanticVerification {
    /// Parse a complete structured response without clarifications. Test-only
    /// callers keep the original report-only shape.
    #[cfg(test)]
    pub(crate) fn parse_response(
        &self,
        output: StructuredSemanticOutput<'_>,
        elapsed_ms: u64,
        provider_call_id: Option<Uuid>,
    ) -> Result<SemanticVerificationReport, SemanticValidationError> {
        self.parse_response_with_clarifications(output, elapsed_ms, provider_call_id)
            .map(|(report, _)| report)
    }

    /// Parse a complete structured response and bind it to this immutable input.
    /// No model-supplied UUID, span, aggregate support or formal verdict is accepted.
    pub(crate) fn parse_response_with_clarifications(
        &self,
        output: StructuredSemanticOutput<'_>,
        elapsed_ms: u64,
        provider_call_id: Option<Uuid>,
    ) -> Result<(SemanticVerificationReport, Vec<ClarificationResolution>), SemanticValidationError>
    {
        if output.status != SemanticOutputStatus::Complete {
            return Err(SemanticValidationError::Truncated);
        }
        if output.json.len() > MAX_OUTPUT_UTF8_BYTES
            || output.output_tokens.is_some_and(|count| count > MAX_OUTPUT_TOKENS)
        {
            return Err(SemanticValidationError::OutputTooLarge);
        }
        let ProviderObject(parsed): ProviderObject<ProviderAssessment> =
            serde_json::from_str(output.json).map_err(|_| SemanticValidationError::InvalidJson)?;
        if parsed.protocol_version != SEMANTIC_VERIFICATION_PROTOCOL_VERSION
            || parsed.question_sha256 != self.question_sha256
            || parsed.checked_answer_sha256 != self.answer_sha256
            || parsed.evidence_manifest_sha256 != self.manifest_sha256
        {
            return Err(SemanticValidationError::IdentityMismatch);
        }
        let (mut assessment, required_verbatim, provider_clarifications) =
            self.resolve_assessment(parsed)?;
        // Return server order even when the model reordered its exhaustive list.
        assessment.units.sort_by_key(|verdict| {
            self.units.iter().position(|unit| unit.unit_id == verdict.unit_id)
        });
        self.validate_assessment(&mut assessment)?;
        let resolutions =
            self.resolve_clarifications(provider_clarifications, &assessment.units)?;
        let mut report = self.report(
            SemanticVerificationOutcome::Completed { assessment },
            elapsed_ms,
            provider_call_id,
        );
        report.required_verbatim = required_verbatim;
        Ok((report, resolutions))
    }

    /// One owner for every resolved assessment, whether it came from this
    /// provider's handles or from an already server-resolved recorded report.
    /// Links are checked against immutable source bytes; handles are never
    /// required to match newly generated passage boundaries.
    pub(crate) fn validate_assessment(
        &self,
        assessment: &mut SemanticAssessment,
    ) -> Result<(), SemanticValidationError> {
        if assessment.units.len() != self.units.len()
            || assessment
                .units
                .iter()
                .zip(&self.units)
                .any(|(verdict, unit)| verdict.unit_id != unit.unit_id)
        {
            return Err(SemanticValidationError::InvalidUnitCoverage);
        }
        if assessment.claim_support != aggregate_support(&assessment.units) {
            return Err(SemanticValidationError::IncoherentAssessment);
        }
        self.validate_units(&assessment.units)?;
        self.validate_completeness(assessment)?;
        if matches!(
            assessment.response_classification,
            SemanticResponseClassification::FalseRefusal
                | SemanticResponseClassification::UnresolvedRefusal
        ) && assessment.completeness == SemanticCompleteness::Complete
        {
            // A refusal supplies no requested fact. The server owns that
            // completeness decision instead of turning a coherent refusal into
            // an operational provenance failure.
            assessment.completeness = SemanticCompleteness::Undetermined;
        }
        let has_complete_document = self
            .sources
            .iter()
            .any(|source| source.scope == SemanticEvidenceScope::CompleteDocument);
        if assessment.response_classification
            == SemanticResponseClassification::CorrectSourceBoundedAbstention
            && !has_complete_document
            && assessment.completeness == SemanticCompleteness::Complete
        {
            assessment.completeness = SemanticCompleteness::Undetermined;
        }

        let claim_support = assessment.claim_support;
        validate_classification(assessment, claim_support, has_complete_document)
    }

    fn resolve_assessment(
        &self,
        parsed: ProviderAssessment,
    ) -> Result<
        (
            SemanticAssessment,
            Vec<SemanticPassageRef>,
            Option<Vec<ProviderObject<ProviderClarificationResolution>>>,
        ),
        SemanticValidationError,
    > {
        if parsed.units.len() != self.units.len() {
            return Err(SemanticValidationError::InvalidUnitCoverage);
        }
        if parsed.missing_caveats.len() > MAX_MISSING_CAVEATS {
            return Err(SemanticValidationError::AssessmentTooLarge);
        }
        let mut required_verbatim = Vec::new();
        let units = parsed
            .units
            .into_iter()
            .map(|ProviderObject(verdict)| {
                let evidence = self.resolve_links(&verdict.evidence)?;
                let declarations = self.resolve_links(&verdict.must_preserve)?;
                self.validate_links(&declarations)?;
                if !declarations.is_empty()
                    && !matches!(
                        verdict.support,
                        SemanticClaimSupport::Supported | SemanticClaimSupport::Mixed
                    )
                {
                    return Err(SemanticValidationError::IncoherentAssessment);
                }
                for link in declarations {
                    if !evidence.contains(&link) {
                        return Err(SemanticValidationError::InvalidEvidenceLink);
                    }
                    let passage = SemanticPassageRef { source_id: link.source_id, span: link.span };
                    if !required_verbatim.contains(&passage) {
                        required_verbatim.push(passage);
                    }
                }
                Ok(SemanticUnitVerdict {
                    unit_id: verdict.unit_id,
                    support: verdict.support,
                    asserts_document_absence: verdict.asserts_document_absence,
                    evidence,
                    word_count_claims: verdict
                        .word_count_claims
                        .into_iter()
                        .map(|claim| claim.0)
                        .collect(),
                    word_document_count_claims: verdict
                        .word_document_count_claims
                        .into_iter()
                        .map(|claim| claim.0)
                        .collect(),
                })
            })
            .collect::<Result<Vec<_>, SemanticValidationError>>()?;
        let missing_caveats = parsed
            .missing_caveats
            .into_iter()
            .map(|ProviderObject(caveat)| {
                Ok(SemanticMissingCaveat {
                    description: caveat.description,
                    evidence: self.resolve_links(&caveat.evidence)?,
                })
            })
            .collect::<Result<Vec<_>, SemanticValidationError>>()?;
        validate_verbatim_passages(&self.sources, &required_verbatim)?;
        Ok((
            SemanticAssessment {
                claim_support: aggregate_support(&units),
                units,
                missing_caveats,
                completeness: parsed.completeness,
                response_classification: parsed.response_classification,
            },
            required_verbatim,
            parsed.clarification_resolutions,
        ))
    }

    fn resolve_clarifications(
        &self,
        parsed: Option<Vec<ProviderObject<ProviderClarificationResolution>>>,
        units: &[SemanticUnitVerdict],
    ) -> Result<Vec<ClarificationResolution>, SemanticValidationError> {
        if self.clarifications.is_empty() {
            return if parsed.is_none() {
                Ok(Vec::new())
            } else {
                Err(SemanticValidationError::InvalidClarificationCoverage)
            };
        }
        let parsed = parsed.ok_or(SemanticValidationError::InvalidClarificationCoverage)?;
        if parsed.len() != self.clarifications.len() {
            return Err(SemanticValidationError::InvalidClarificationCoverage);
        }
        let mut seen = HashSet::new();
        let mut resolutions = Vec::with_capacity(parsed.len());
        for ProviderObject(resolution) in parsed {
            if !seen.insert(resolution.clarification_id.clone()) {
                return Err(SemanticValidationError::InvalidClarificationCoverage);
            }
            let prepared = self
                .clarifications
                .iter()
                .find(|clarification| clarification.clarification_id == resolution.clarification_id)
                .ok_or(SemanticValidationError::InvalidClarificationCoverage)?;
            let candidate_index = |candidate_id: &str| {
                prepared
                    .candidates
                    .iter()
                    .position(|candidate| candidate.candidate_id == candidate_id)
                    .ok_or(SemanticValidationError::InvalidClarificationDecision)
            };
            let decision = match resolution.decision {
                ProviderClarificationDecision::Unresolved => {
                    if resolution.candidate_id.is_some()
                        || resolution.selection.is_some()
                        || !resolution.evidence.is_empty()
                    {
                        return Err(SemanticValidationError::IncoherentClarification);
                    }
                    ClarificationDecision::Unresolved
                }
                ProviderClarificationDecision::UserCriterion => {
                    let candidate_id = resolution
                        .candidate_id
                        .as_deref()
                        .ok_or(SemanticValidationError::InvalidClarificationDecision)?;
                    let candidate_index = candidate_index(candidate_id)?;
                    if !resolution.evidence.is_empty() {
                        return Err(SemanticValidationError::InvalidClarificationDecision);
                    }
                    let selected = &prepared.candidates[candidate_index];
                    let label = &selected.label;
                    if label.trim().is_empty()
                        || prepared.candidates.len() < 2
                        || prepared
                            .candidates
                            .iter()
                            .filter(|candidate| candidate.label == *label)
                            .count()
                            != 1
                        || !label_occurs(&self.question, label)
                    {
                        return Err(SemanticValidationError::InvalidClarificationDecision);
                    }
                    let (confirmation, _) = self.confirmed_selection(
                        units,
                        prepared,
                        candidate_index,
                        resolution.selection,
                    )?;
                    let other_labels = other_candidate_labels(prepared, candidate_index);
                    // The user may name only the selected candidate; naming any
                    // other candidate makes the explicit choice ambiguous.
                    if other_labels.iter().any(|other| label_occurs(&self.question, other)) {
                        return Err(SemanticValidationError::InvalidClarificationDecision);
                    }
                    ClarificationDecision::Resolved {
                        candidate_index,
                        basis: ClarificationBasis::UserCriterion { confirmation },
                    }
                }
                ProviderClarificationDecision::SourceApplicability => {
                    let candidate_id = resolution
                        .candidate_id
                        .as_deref()
                        .ok_or(SemanticValidationError::InvalidClarificationDecision)?;
                    let candidate_index = candidate_index(candidate_id)?;
                    if resolution.evidence.is_empty() {
                        return Err(SemanticValidationError::MissingEvidence);
                    }
                    let evidence = self.resolve_links(&resolution.evidence)?;
                    let (confirmation, verdict) = self.confirmed_selection(
                        units,
                        prepared,
                        candidate_index,
                        resolution.selection,
                    )?;
                    // The cited passages must belong to the very unit whose
                    // whole text the verifier confirmed as the selection.
                    if !evidence.iter().all(|link| verdict.evidence.contains(link)) {
                        return Err(SemanticValidationError::InvalidClarificationDecision);
                    }
                    ClarificationDecision::Resolved {
                        candidate_index,
                        basis: ClarificationBasis::SourceApplicability { evidence, confirmation },
                    }
                }
            };
            resolutions.push(ClarificationResolution {
                clarification_id: resolution.clarification_id,
                child_query_execution_id: prepared.child_query_execution_id,
                decision,
            });
        }
        if resolutions.len() != self.clarifications.len() {
            return Err(SemanticValidationError::InvalidClarificationCoverage);
        }
        Ok(resolutions)
    }

    fn supported_unit_text<'a>(&'a self, verdict: &SemanticUnitVerdict) -> &'a str {
        self.units
            .iter()
            .find(|unit| unit.unit_id == verdict.unit_id)
            .map_or("", |unit| unit.text.as_str())
    }

    /// A selection exists only as an explicit typed judgment bound to the whole
    /// user context and the exact supported answer unit. A label or criterion
    /// fragment alone is never enough: the verifier must confirm that the whole
    /// unit positively selects the candidate, and an unconfirmed or excluded
    /// choice is rejected rather than inferred.
    ///
    /// The server cannot re-adjudicate natural-language polarity without a
    /// language-specific negation dictionary, which the protocol forbids; it
    /// therefore trusts only the explicit confirmation, never substring presence.
    fn confirmed_selection<'a>(
        &'a self,
        units: &'a [SemanticUnitVerdict],
        prepared: &SemanticClarification,
        candidate_index: usize,
        selection: Option<ProviderSelectionAssertion>,
    ) -> Result<(SelectionConfirmation, &'a SemanticUnitVerdict), SemanticValidationError> {
        let selection = selection.ok_or(SemanticValidationError::InvalidClarificationDecision)?;
        if !selection.confirmed || selection.criterion_context_sha256 != self.question_sha256 {
            return Err(SemanticValidationError::InvalidClarificationDecision);
        }
        let label = &prepared.candidates[candidate_index].label;
        if label.trim().is_empty() {
            return Err(SemanticValidationError::InvalidClarificationDecision);
        }
        let verdict = units
            .iter()
            .find(|verdict| verdict.unit_id == selection.selection_unit_id)
            .filter(|verdict| verdict.support == SemanticClaimSupport::Supported)
            .ok_or(SemanticValidationError::InvalidClarificationDecision)?;
        let unit_text = self.supported_unit_text(verdict);
        if !label_occurs(unit_text, label) {
            return Err(SemanticValidationError::InvalidClarificationDecision);
        }
        if verdict.evidence.is_empty() {
            return Err(SemanticValidationError::MissingEvidence);
        }
        let other_labels = other_candidate_labels(prepared, candidate_index);
        // Other supported units may mention another route; only the exact
        // selection unit must name the selected candidate and no alternative.
        if other_labels.iter().any(|label| label_occurs(unit_text, label)) {
            return Err(SemanticValidationError::InvalidClarificationDecision);
        }
        Ok((
            SelectionConfirmation {
                criterion_context: self.question.clone(),
                unit_id: selection.selection_unit_id,
                unit_quote: unit_text.to_owned(),
                confirmed: selection.confirmed,
            },
            verdict,
        ))
    }

    fn validate_units(&self, units: &[SemanticUnitVerdict]) -> Result<(), SemanticValidationError> {
        if units.len() != self.units.len() {
            return Err(SemanticValidationError::InvalidUnitCoverage);
        }
        let mut seen = HashSet::new();
        for (verdict, unit) in units.iter().zip(&self.units) {
            if unit.unit_id != verdict.unit_id || !seen.insert(&verdict.unit_id) {
                return Err(SemanticValidationError::InvalidUnitCoverage);
            }
            self.validate_verdict(verdict, &unit.text)?;
        }
        Ok(())
    }

    fn validate_verdict(
        &self,
        verdict: &SemanticUnitVerdict,
        text: &str,
    ) -> Result<(), SemanticValidationError> {
        self.validate_links(&verdict.evidence)?;
        super::word_count::validate_links(self, verdict, text)?;
        let has_links = !verdict.evidence.is_empty()
            || !verdict.word_count_claims.is_empty()
            || !verdict.word_document_count_claims.is_empty();
        match verdict.support {
            SemanticClaimSupport::Supported
            | SemanticClaimSupport::Contradicted
            | SemanticClaimSupport::Mixed
                if !has_links =>
            {
                return Err(SemanticValidationError::MissingEvidence);
            }
            SemanticClaimSupport::NoFactualClaims
                if has_links || verdict.asserts_document_absence =>
            {
                return Err(SemanticValidationError::IncoherentAssessment);
            }
            _ => {}
        }
        // An excerpt can disprove an absence assertion by showing the fact.
        // Only a *supported* absence assertion requires whole-document proof.
        if verdict.asserts_document_absence
            && matches!(
                verdict.support,
                SemanticClaimSupport::Supported | SemanticClaimSupport::Mixed
            )
            && (verdict.evidence.is_empty()
                || !verdict.evidence.iter().all(|link| {
                    self.sources.iter().any(|source| {
                        source.source_id == link.source_id
                            && source.scope == SemanticEvidenceScope::CompleteDocument
                    })
                }))
        {
            return Err(SemanticValidationError::IncompleteDocumentScope);
        }
        Ok(())
    }

    fn validate_completeness(
        &self,
        parsed: &SemanticAssessment,
    ) -> Result<(), SemanticValidationError> {
        if (parsed.completeness == SemanticCompleteness::MissingEssentialCaveats)
            == parsed.missing_caveats.is_empty()
        {
            return Err(SemanticValidationError::IncoherentAssessment);
        }
        for caveat in &parsed.missing_caveats {
            if caveat.description.len() > MAX_CAVEAT_UTF8_BYTES {
                return Err(SemanticValidationError::AssessmentTooLarge);
            }
            if caveat.description.trim().is_empty() {
                return Err(SemanticValidationError::IncoherentAssessment);
            }
            if caveat.evidence.is_empty() {
                return Err(SemanticValidationError::MissingEvidence);
            }
            self.validate_links(&caveat.evidence)?;
        }
        Ok(())
    }

    /// Validate an already resolved link list against immutable source bytes.
    /// This is the only evidence-exactness owner: provider handles resolve into
    /// these links, and recorded reports arrive in this shape unchanged.
    fn validate_links(
        &self,
        links: &[SemanticEvidenceLink],
    ) -> Result<(), SemanticValidationError> {
        if links.len() > MAX_LINKS_PER_UNIT {
            return Err(SemanticValidationError::AssessmentTooLarge);
        }
        let mut seen = HashSet::new();
        for link in links {
            let source = self
                .sources
                .iter()
                .find(|source| source.source_id == link.source_id)
                .ok_or(SemanticValidationError::InvalidEvidenceLink)?;
            let exact = link.span.start < link.span.end
                && link.quote.len() <= MAX_EVIDENCE_UTF8_BYTES
                && source.text.get(link.span.start..link.span.end) == Some(link.quote.as_str());
            if !exact {
                return Err(SemanticValidationError::InvalidEvidenceLink);
            }
            if !seen.insert((link.source_id.as_str(), link.span.start, link.span.end)) {
                return Err(SemanticValidationError::DuplicateEvidence);
            }
        }
        Ok(())
    }

    fn resolve_links(
        &self,
        links: &[ProviderObject<ProviderEvidenceLink>],
    ) -> Result<Vec<SemanticEvidenceLink>, SemanticValidationError> {
        if links.len() > MAX_LINKS_PER_UNIT {
            return Err(SemanticValidationError::AssessmentTooLarge);
        }
        let mut resolved = Vec::with_capacity(links.len());
        for link in links {
            let passage = self
                .passages
                .iter()
                .find(|passage| passage.handle == link.0.passage_id)
                .ok_or(SemanticValidationError::UnknownPassage)?;
            let source = self
                .sources
                .iter()
                .find(|source| source.source_id == passage.source_id)
                .ok_or(SemanticValidationError::UnknownPassage)?;
            let quote = source
                .text
                .get(passage.span.start..passage.span.end)
                .ok_or(SemanticValidationError::UnknownPassage)?;
            resolved.push(SemanticEvidenceLink {
                source_id: passage.source_id.clone(),
                quote: quote.to_owned(),
                span: passage.span.clone(),
            });
        }
        self.validate_links(&resolved)?;
        Ok(resolved)
    }
}

fn validate_classification(
    parsed: &SemanticAssessment,
    claim_support: SemanticClaimSupport,
    has_complete_document: bool,
) -> Result<(), SemanticValidationError> {
    if parsed.completeness == SemanticCompleteness::Complete
        && (claim_support == SemanticClaimSupport::NoFactualClaims
            || matches!(
                parsed.response_classification,
                SemanticResponseClassification::FalseRefusal
                    | SemanticResponseClassification::UnresolvedRefusal
            ))
    {
        return Err(SemanticValidationError::IncoherentAssessment);
    }
    match parsed.response_classification {
        SemanticResponseClassification::FactualAnswer
            if claim_support == SemanticClaimSupport::NoFactualClaims =>
        {
            return Err(SemanticValidationError::IncoherentAssessment);
        }
        SemanticResponseClassification::CorrectSourceBoundedAbstention => {
            let complete_doc_abstention = has_complete_document
                && claim_support == SemanticClaimSupport::Supported
                && parsed.completeness == SemanticCompleteness::Complete
                && parsed.units.iter().any(|unit| unit.asserts_document_absence);
            let excerpt_bounded_abstention = !has_complete_document
                && claim_support == SemanticClaimSupport::Supported
                && parsed.completeness == SemanticCompleteness::Undetermined
                && parsed.units.iter().all(|unit| !unit.asserts_document_absence);
            if !complete_doc_abstention && !excerpt_bounded_abstention {
                return Err(SemanticValidationError::IncoherentAssessment);
            }
        }
        _ => {}
    }
    Ok(())
}

fn aggregate_support(units: &[SemanticUnitVerdict]) -> SemanticClaimSupport {
    let mut supported = false;
    let mut insufficient = false;
    for unit in units {
        match unit.support {
            SemanticClaimSupport::Contradicted => return SemanticClaimSupport::Contradicted,
            SemanticClaimSupport::Supported => supported = true,
            SemanticClaimSupport::InsufficientEvidence => insufficient = true,
            SemanticClaimSupport::Mixed => {
                supported = true;
                insufficient = true;
            }
            SemanticClaimSupport::NoFactualClaims => {}
        }
    }
    match (supported, insufficient) {
        (true, true) => SemanticClaimSupport::Mixed,
        (true, false) => SemanticClaimSupport::Supported,
        (false, true) => SemanticClaimSupport::InsufficientEvidence,
        (false, false) => SemanticClaimSupport::NoFactualClaims,
    }
}
