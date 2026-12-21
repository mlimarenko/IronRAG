#!/usr/bin/env python3

from __future__ import annotations

import argparse
import hashlib
import html
import json
import math
import mimetypes
import os
import platform
import re
import stat
import sys
import time
import urllib.parse
from collections import Counter
from collections.abc import Iterable, Iterator
from dataclasses import asdict, dataclass, field, replace
from datetime import datetime, timezone
from decimal import Decimal, InvalidOperation, localcontext
from pathlib import Path
from typing import Any, Mapping, Sequence, TypedDict, cast
from uuid import UUID, uuid4

import requests


REPOSITORY_ROOT = Path(__file__).resolve().parents[4]
if str(REPOSITORY_ROOT) not in sys.path:
    sys.path.insert(0, str(REPOSITORY_ROOT))

from apps.api.benchmarks.lifecycle_state import (  # noqa: E402
    SCHEMA_VERSION as DATA_STATE_SCHEMA_VERSION,
    build_data_state_identity as build_collector_data_state_identity,
    canonical_turn_payload,
    evidence_sha256,
    finite_number,
    load_collector_document,
    require_datetime,
    require_integer,
    require_number,
    require_object,
    same_json_evidence,
    stable_json_sha256,
    validate_data_state_identity as validate_collector_data_state_identity,
    verify_canonical_turn_names,
    verify_execution_identity,
    verify_request_turn,
    verify_runtime_stages,
    verify_runtime_summary,
)
from apps.api.benchmarks.dependency_identity import (  # noqa: E402
    PINNED_ATTESTATION_MODE,
    PINNED_DEPENDENCY_FIELDS,
)
from apps.api.benchmarks.tls_pinning import pinned_requests_session  # noqa: E402


ORDINARY_TARGET_ENV = "IRONRAG_BENCHMARK_ORDINARY_TARGET"
ORDINARY_MEDIA_TYPE = "application/vnd.ironrag.benchmark"
ORDINARY_IDENTITY_HEADER = "x-ironrag-benchmark-identity"
ORDINARY_NONCE_HEADER = "x-ironrag-benchmark-nonce"
ORDINARY_ATTESTATION_MODE = "ordinary"
ORDINARY_WITNESS_KEYS = {
    "startupId", "identitySha256", "service", "version", "environment", "role",
    "binarySha256", "resolvedConfigSha256", "runtimeResourcesSha256",
    "postgres", "redis",
}
ORDINARY_POSTGRES_KEYS = {"deploymentId", "instanceFingerprintSha256"}
ORDINARY_REDIS_KEYS = {"runIdSha256", "logicalDb"}

DEFAULT_POLL_INTERVAL_SECONDS = 5.0
DEFAULT_WAIT_TIMEOUT_SECONDS = 3_600.0
DEFAULT_QUERY_TOP_K = 8
RANK_METRIC_CUTOFFS = (1, 3, 5, 10)
RANK_METRIC_SEARCH_LIMIT = max(RANK_METRIC_CUTOFFS)
RANK_RELEVANCE_FILE_NAME = "rank_relevance.json"
RANK_TREND_FILE_NAME = "rank_metrics_trend.jsonl"
BILLING_EXECUTIONS = "/billing/executions/"
ANSWER_LATENCY_PERCENTILES = (50, 95, 99)
BENCHMARK_INTEGRITY_SCHEMA_VERSION = 1
HOST_SNAPSHOT_SCHEMA_VERSION = 2
ENVIRONMENT_IDENTITY_SCHEMA_VERSION = 1
CACHE_POLICIES = ("cold", "warm", "mixed")
CASE_ORDER_POLICY = "sha256_round_suite_case_v1"
ARTIFACT_DIGEST_PATTERN = re.compile(r"^(?:sha256:)?[0-9a-f]{64}$")
MAX_LINUX_COUNTER_VALUE = (1 << 64) - 1
DEFAULT_MIN_HOST_AVAILABLE_MEMORY_PERCENT = 10.0
# 4,096 pages/s is 16 MiB/s with common 4 KiB Linux pages. Sustaining thousands
# of swap faults or writebacks each second can perturb a latency measurement,
# while isolated idle cold-page reads are orders of magnitude below this rate.
DEFAULT_MAX_HOST_SWAP_IO_PAGES_PER_SECOND = 4_096.0
HOST_SWAP_ACTIVITY_SAMPLE_SECONDS = 2.0
DEFAULT_MAX_HOST_CPU_PSI_SOME_AVG10 = 20.0
DEFAULT_MAX_HOST_MEMORY_PSI_SOME_AVG10 = 1.0
DEFAULT_MAX_HOST_MEMORY_PSI_FULL_AVG10 = 0.5
DEFAULT_MAX_HOST_IO_PSI_SOME_AVG10 = 5.0
DEFAULT_MAX_HOST_IO_PSI_FULL_AVG10 = 1.0


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).isoformat()


def lower_text(value: str | None) -> str:
    return (value or "").casefold()


def normalize_match_text(value: str | None) -> str:
    normalized = lower_text(value)
    normalized = re.sub(r"[\u2010-\u2015\u2212]+", " ", normalized)
    normalized = re.sub(r"\s+", " ", normalized)
    return normalized.strip()


ANSWER_ITEM_POLICY_VERSION = "source-backed-inline-markdown-v2"


def normalize_answer_item_text(value: str) -> str:
    """Normalize inline presentation, not words, numbers or sentence order.

    This deliberately handles only paired inline Markdown. Unmatched delimiters
    and underscores inside identifiers remain literal; link targets are not
    answer prose. Retrieval and strict answer assertions keep their own contract.
    """
    text = html.unescape(value)
    text = re.sub(r"\[([^\]\n]+)\]\([^\s()]+\)", r"\1", text)
    for delimiter in ("**", "__", "`", "*", "_"):
        edge = r"(?<!\w)" if delimiter.endswith("_") else ""
        end = r"(?!\w)" if delimiter.endswith("_") else ""
        text = re.sub(
            edge + re.escape(delimiter) + r"([^\n]+?)" + re.escape(delimiter) + end,
            r"\1", text,
        )
    return "\n".join(normalize_match_text(line) for line in text.splitlines())


def contains_all(haystack: str | None, needles: list[str]) -> bool:
    normalized = normalize_match_text(haystack)
    return all(normalize_match_text(needle) in normalized for needle in needles)


def contains_any(haystack: str | None, needles: list[str]) -> bool:
    normalized = normalize_match_text(haystack)
    return any(normalize_match_text(needle) in normalized for needle in needles)


def contains_any_whole_word(haystack: str | None, needles: list[str]) -> bool:
    """Substring containment, but a needle may not match inside a longer word.

    Forbidden-term checks read as "the answer must not talk about X". Plain
    containment turns that into "the answer must not contain these letters",
    so `REST` fires on `restricted` and fails an answer that never mentions
    REST at all. Word edges are only required where the needle itself starts
    or ends with a word character, so needles carrying punctuation (`/health`,
    `X-RateLimit`) keep matching as before.
    """
    normalized = normalize_match_text(haystack)
    for needle in needles:
        term = normalize_match_text(needle)
        if not term:
            continue
        prefix = r"\b" if term[0].isalnum() or term[0] == "_" else ""
        suffix = r"\b" if term[-1].isalnum() or term[-1] == "_" else ""
        if re.search(f"{prefix}{re.escape(term)}{suffix}", normalized):
            return True
    return False


def matches_any_regex(haystack: str | None, patterns: list[str]) -> bool:
    return any(re.search(pattern, haystack or "", re.IGNORECASE) for pattern in patterns)


def first_answer_sentence(answer: str | None) -> str:
    text = (answer or "").strip()
    if not text:
        return ""
    first_line = next((line.strip() for line in text.splitlines() if line.strip()), "")
    match = re.search(r"(?<=[.!?。！？])\s+", first_line)
    if match:
        return first_line[: match.start()].strip()
    return first_line[:240].strip()


def references_contain_all_labels(references: list[dict[str, Any]], labels: list[str]) -> bool:
    if not labels:
        return True
    reference_text = "\n".join(
        str(reference.get("label") or reference.get("entityType") or "")
        for reference in references
    )
    return contains_all(reference_text, labels)


def relation_references_contain_all_text(
    references: list[dict[str, Any]], expected_text: list[str]
) -> bool:
    if any(
        not isinstance(reference, dict) or "normalized_assertion" in reference
        for reference in references
    ):
        raise ValueError("relation reference requires canonical normalizedAssertion")
    if not expected_text:
        return True
    reference_text = "\n".join(
        "\n".join(
            str(reference.get(field) or "")
            for field in ("predicate", "normalizedAssertion")
        )
        for reference in references
    )
    return contains_all(reference_text, expected_text)


def append_failure_if(condition: bool, failures: list[str], failure_code: str) -> None:
    if condition:
        failures.append(failure_code)


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run live grounded QA benchmarks against an IronRAG deployment."
    )
    parser.add_argument(
        "--base-url",
        default=os.environ.get("IRONRAG_BENCHMARK_BASE_URL"),
        help="IronRAG API base URL including /v1.",
    )
    parser.add_argument(
        "--tls-certificate-sha256",
        default=os.environ.get("IRONRAG_BENCHMARK_TLS_CERTIFICATE_SHA256"),
        help="Independently trusted SHA-256 of the API TLS peer certificate.",
    )
    parser.add_argument(
        "--suite",
        action="append",
        help="Repeat for distinct suite files. Omitting --suite runs the entire Golden registry.",
    )
    parser.add_argument(
        "--workspace-id",
        default=os.environ.get("IRONRAG_BENCHMARK_WORKSPACE_ID"),
        help="Workspace UUID where the benchmark library should live.",
    )
    parser.add_argument(
        "--library-id",
        help="Reuse an existing library instead of creating a fresh one.",
    )
    parser.add_argument(
        "--library-name",
        help="Display name for a freshly created library.",
    )
    parser.add_argument(
        "--wait-timeout-seconds",
        type=float,
        default=DEFAULT_WAIT_TIMEOUT_SECONDS,
        help="Maximum time without readiness progress before aborting.",
    )
    parser.add_argument(
        "--poll-interval-seconds",
        type=float,
        default=DEFAULT_POLL_INTERVAL_SECONDS,
        help="Polling interval for ops state.",
    )
    parser.add_argument(
        "--query-top-k",
        type=int,
        default=DEFAULT_QUERY_TOP_K,
        help="topK value for grounded answer requests.",
    )
    parser.add_argument(
        "--output",
        help="Optional path to write the final matrix JSON.",
    )
    parser.add_argument(
        "--output-dir",
        help="Optional directory to write one JSON file per suite plus matrix.result.json.",
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help="Check client identity before measurement and fail on ineligible evidence or a failed blocking suite.",
    )
    parser.add_argument(
        "--skip-upload",
        action="store_true",
        help="Reuse an existing corpus in --library-id and skip document uploads.",
    )
    parser.add_argument(
        "--canonicalize-reused-library",
        dest="normalize_reused_library",
        action="store_true",
        help="Wait until a reused library becomes quiet and query-ready before benchmarking.",
    )
    parser.add_argument(
        "--upload-only",
        action="store_true",
        help="Create or reuse a library, upload corpus documents, wait for readiness, print summary JSON, and exit without running QA cases.",
    )
    parser.add_argument(
        "--runtime-label",
        default=os.environ.get("IRONRAG_BENCHMARK_RUNTIME_LABEL"),
        help="Human-readable baseline/candidate label recorded in the artifact.",
    )
    parser.add_argument(
        "--ordinary-target",
        type=Path,
        default=os.environ.get(ORDINARY_TARGET_ENV),
        help=(
            "Explicit private operator evidence JSON for one ordinary deployment. "
            "Without it the TLS-pinned runner is unchanged."
        ),
    )
    parser.add_argument(
        "--ordinary-target-sha256",
        default=os.environ.get("IRONRAG_BENCHMARK_ORDINARY_TARGET_SHA256"),
        help="Trusted SHA-256 from the independent ordinary deployment and executable readback.",
    )
    parser.add_argument(
        "--ordinary-release-bundle",
        type=Path,
        default=os.environ.get("IRONRAG_BENCHMARK_ORDINARY_RELEASE_BUNDLE"),
        help="Exact GitLab release:bundle manifest used for the ordinary executable readback.",
    )
    parser.add_argument(
        "--data-state-file",
        type=Path,
        help=(
            "Optional JSON inventory identity for a same-build data-lifecycle "
            "comparison; its evidence digest and physical state are embedded"
        ),
    )
    parser.add_argument(
        "--cache-policy",
        choices=CACHE_POLICIES,
        default=os.environ.get("IRONRAG_BENCHMARK_CACHE_POLICY", "cold"),
        help="Cache preparation policy applied by the benchmark orchestrator.",
    )
    parser.add_argument(
        "--round-id",
        default=os.environ.get("IRONRAG_BENCHMARK_ROUND_ID", "round-1"),
        help="Paired alternating round identifier recorded in the artifact.",
    )
    parser.add_argument("--experiment-id")
    parser.add_argument("--artifact-role", choices=("baseline", "candidate"))
    parser.add_argument("--pair-id")
    parser.add_argument("--sequence-position", choices=("A", "B"))
    parser.add_argument(
        "--max-host-load-per-cpu",
        type=float,
        default=1.25,
        help="Refuse to start when one-minute load divided by CPU count exceeds this value.",
    )
    parser.add_argument(
        "--min-host-available-memory-percent",
        type=float,
        default=DEFAULT_MIN_HOST_AVAILABLE_MEMORY_PERCENT,
        help="Minimum MemAvailable/MemTotal percentage for release evidence.",
    )
    parser.add_argument(
        "--max-host-swap-io-pages-per-second",
        type=float,
        default=DEFAULT_MAX_HOST_SWAP_IO_PAGES_PER_SECOND,
        help="Maximum combined swap-in/out pages per second for release evidence.",
    )
    parser.add_argument(
        "--max-host-cpu-psi-some-avg10",
        type=float,
        default=DEFAULT_MAX_HOST_CPU_PSI_SOME_AVG10,
        help="Maximum CPU PSI some.avg10 percentage for release evidence.",
    )
    parser.add_argument(
        "--max-host-memory-psi-some-avg10",
        type=float,
        default=DEFAULT_MAX_HOST_MEMORY_PSI_SOME_AVG10,
        help="Maximum memory PSI some.avg10 percentage for release evidence.",
    )
    parser.add_argument(
        "--max-host-memory-psi-full-avg10",
        type=float,
        default=DEFAULT_MAX_HOST_MEMORY_PSI_FULL_AVG10,
        help="Maximum memory PSI full.avg10 percentage for release evidence.",
    )
    parser.add_argument(
        "--max-host-io-psi-some-avg10",
        type=float,
        default=DEFAULT_MAX_HOST_IO_PSI_SOME_AVG10,
        help="Maximum I/O PSI some.avg10 percentage for release evidence.",
    )
    parser.add_argument(
        "--max-host-io-psi-full-avg10",
        type=float,
        default=DEFAULT_MAX_HOST_IO_PSI_FULL_AVG10,
        help="Maximum I/O PSI full.avg10 percentage for release evidence.",
    )
    parser.add_argument(
        "--allow-busy-host",
        action="store_true",
        help="Allow a diagnostic run on a busy host; artifacts remain marked non-release.",
    )
    return parser.parse_args(argv)


class AnswerItem(TypedDict):
    id: str
    fixture: str
    sourceExcerpt: str
    sourceSha256: str
    requiredAll: list[str]
    requiredAny: list[str]
    requiredRegexAny: list[str]


@dataclass
class BenchmarkCase:
    case_id: str
    question: str
    search_query: str
    expected_documents_contains: list[str]
    search_required_all: list[str]
    answer_required_all: list[str]
    answer_required_any: list[str]
    answer_opening_required_any: list[str]
    answer_forbidden_any: list[str]
    min_chunk_reference_count: int
    min_prepared_segment_reference_count: int
    min_technical_fact_reference_count: int
    min_entity_reference_count: int
    min_relation_reference_count: int
    expected_entity_reference_labels_contains: list[str]
    expected_relation_reference_text_contains: list[str]
    allowed_verification_states: list[str]
    relevant_documents: list[str]
    relevant_chunks: list[str]
    answer_forbidden_regex_any: list[str] = field(default_factory=list)
    answer_required_regex_any: list[str] = field(default_factory=list)
    expected_facts: list[AnswerItem] = field(default_factory=list)
    mandatory_caveats: list[AnswerItem] = field(default_factory=list)
    preceding_turns: list[dict[str, Any]] = field(default_factory=list)
    expected_clarification: bool | None = None

    def __post_init__(self) -> None:
        if not isinstance(self.search_query, str) or not self.search_query.strip():
            raise ValueError("empty benchmark search query")
        validate_turn_expectations(self.turn_expectations(), allow_not_run=True)
        for key in (
            "expected_documents_contains", "search_required_all",
            "expected_entity_reference_labels_contains", "expected_relation_reference_text_contains",
            "relevant_documents", "relevant_chunks",
        ):
            validate_matchers(key, getattr(self, key))
        for key in (
            "min_chunk_reference_count", "min_prepared_segment_reference_count",
            "min_technical_fact_reference_count", "min_entity_reference_count",
            "min_relation_reference_count",
        ):
            count = getattr(self, key)
            if isinstance(count, bool) or not isinstance(count, int) or count < 0:
                raise ValueError(f"{key} must be a nonnegative integer")

    def turn_expectations(self) -> dict[str, list[str]]:
        return {key: getattr(self, field) for key, field in TURN_EXPECTATIONS.items()}


def validate_expected_clarification(value: Any) -> bool | None:
    if value is not None and not isinstance(value, bool):
        raise ValueError("expectedClarification must be boolean or null")
    return value


def clarification_required_matches(expected: Any, required: bool | None) -> bool:
    expected = validate_expected_clarification(expected)
    return expected is None or required is expected


TURN_EXPECTATIONS = {
    "answerRequiredAll": "answer_required_all",
    "answerRequiredAny": "answer_required_any",
    "answerRequiredRegexAny": "answer_required_regex_any",
    "answerOpeningRequiredAny": "answer_opening_required_any",
    "answerForbiddenAny": "answer_forbidden_any",
    "answerForbiddenRegexAny": "answer_forbidden_regex_any",
    "allowedVerificationStates": "allowed_verification_states",
}


def preceding_turn_schema_valid(turn: Any) -> bool:
    return isinstance(turn, dict) and not set(turn) - (
        {"id", "question", "expectedFacts", "mandatoryCaveats"}
        | TURN_EXPECTATIONS.keys()
    )


def validate_matchers(key: str, values: Any) -> None:
    if not isinstance(values, list) or any(
        not isinstance(value, str) or not normalize_match_text(value)
        for value in values
    ):
        raise ValueError(f"{key} must be an array of nonempty strings")
    if not key.endswith("RegexAny"):
        return
    for pattern in values:
        try:
            compiled = re.compile(pattern, re.IGNORECASE)
        except (re.error, OverflowError, RecursionError) as error:
            raise ValueError(f"invalid regex in {key}") from error
        if compiled.search(""):
            raise ValueError(f"regex in {key} matches empty text")


def validate_turn_expectations(turn: dict[str, Any], *, allow_not_run: bool = False) -> None:
    for key in TURN_EXPECTATIONS:
        validate_matchers(key, turn.get(key, []))
    if "allowedVerificationStates" in turn and (
        not turn["allowedVerificationStates"]
        or set(turn["allowedVerificationStates"])
        - ({"verified", "partially_supported", "not_run"} if allow_not_run
           else {"verified", "partially_supported"})
    ):
        raise ValueError("turn verification expectations must be successful states")


def validate_preceding_turns(
    turns: Any,
    *,
    root: Path,
    documents: list[Path] | None = None,
    final_id: str | None = None,
) -> None:
    if not isinstance(turns, list):
        raise ValueError("precedingTurns must be an array")
    seen = {final_id}
    for turn in turns:
        if not preceding_turn_schema_valid(turn):
            raise ValueError("invalid preceding turn schema")
        turn_id = turn.get("id")
        if not isinstance(turn_id, str) or not turn_id.strip() or turn_id in seen:
            raise ValueError("empty or duplicate turn id")
        seen.add(turn_id)
        if not isinstance(turn.get("question"), str) or not turn["question"].strip():
            raise ValueError("empty turn question")
        validate_turn_expectations(turn)
        if not any(
            turn.get(key) for key in TURN_EXPECTATIONS if key != "allowedVerificationStates"
        ) and not (turn.get("expectedFacts") or turn.get("mandatoryCaveats")):
            raise ValueError("preceding turn requires answer expectations")
        validate_answer_items(
            turn.get("expectedFacts", []),
            turn.get("mandatoryCaveats", []),
            root=root,
            documents=documents,
        )


def turn_expectation_fields(turn: dict[str, Any]) -> dict[str, Any]:
    return {
        field: turn.get(key, ["verified"] if key == "allowedVerificationStates" else [])
        for key, field in TURN_EXPECTATIONS.items()
    }


def preceding_turn_case(case: BenchmarkCase, turn: dict[str, Any]) -> BenchmarkCase:
    """Use the canonical case evaluator, without the final question's retrieval policy."""
    return cast(BenchmarkCase, replace(
        case,
        case_id=turn["id"],
        question=turn["question"],
        search_query=turn["question"],
        preceding_turns=[],
        expected_clarification=None,
        expected_documents_contains=[],
        search_required_all=[],
        relevant_documents=[],
        relevant_chunks=[],
        min_chunk_reference_count=0,
        min_prepared_segment_reference_count=0,
        min_technical_fact_reference_count=0,
        min_entity_reference_count=0,
        min_relation_reference_count=0,
        expected_entity_reference_labels_contains=[],
        expected_relation_reference_text_contains=[],
        expected_facts=turn.get("expectedFacts", []),
        mandatory_caveats=turn.get("mandatoryCaveats", []),
        **turn_expectation_fields(turn),
    ))


def validate_answer_item_schema(item: Any, seen: set[str]) -> None:
    if not isinstance(item, dict) or set(item) != set(AnswerItem.__annotations__):
        raise ValueError("incomplete answer item schema")
    item_id = item["id"]
    if not isinstance(item_id, str) or not item_id.strip() or item_id in seen:
        raise ValueError("empty or duplicate answer item id")
    seen.add(item_id)
    for key in ("fixture", "sourceExcerpt", "sourceSha256"):
        if not isinstance(item[key], str) or not item[key].strip():
            raise ValueError(f"missing answer item {key}")


def answer_item_source_text(
    item: dict[str, Any], root: Path, documents: list[Path] | None
) -> str:
    """Read the cited fixture bytes and return their decoded text."""
    relative = Path(item["fixture"])
    if (
        relative.is_absolute()
        or ".." in relative.parts
        or relative.parts[:1] != ("corpus",)
    ):
        raise ValueError("answer item fixture must be a corpus-relative path")
    source = (root / relative).resolve()
    if not source.is_relative_to(root.resolve() / "corpus"):
        raise ValueError("answer item fixture escapes corpus")
    if documents is not None and source not in documents:
        raise ValueError("answer item fixture is outside suite documents")
    try:
        raw = source.read_bytes()
        text = raw.decode("utf-8")
    except (OSError, UnicodeError) as error:
        raise ValueError("answer item fixture must be readable UTF-8 text") from error
    if hashlib.sha256(raw).hexdigest() != item["sourceSha256"]:
        raise ValueError("answer item source digest mismatch")
    if item["sourceExcerpt"] not in text:
        raise ValueError("answer item source excerpt is not verbatim fixture text")
    return text


def validate_answer_item_matchers(item: dict[str, Any]) -> None:
    for key in ("requiredAll", "requiredAny", "requiredRegexAny"):
        validate_matchers(key, item[key])
    if not any(item[key] for key in ("requiredAll", "requiredAny", "requiredRegexAny")):
        raise ValueError("answer item has no matchers")


def validate_answer_items(
    facts: Any,
    caveats: Any,
    *,
    root: Path,
    documents: list[Path] | None = None,
) -> None:
    """Validate annotations against real UTF-8 source bytes before evaluating them."""
    seen: set[str] = set()
    for items in (facts, caveats):
        if not isinstance(items, list):
            raise TypeError("answer items must be arrays")
        for item in items:
            validate_answer_item_schema(item, seen)
            answer_item_source_text(item, root, documents)
            validate_answer_item_matchers(item)


def evaluate_answer_items(
    answer: str, facts: list[AnswerItem], caveats: list[AnswerItem]
) -> dict[str, Any]:
    """Literal/regex completeness only; not semantic correctness or citation entailment."""
    result: dict[str, Any] = {
        "status": "annotated" if facts or caveats else "not_annotated",
        "policy": {
            "version": ANSWER_ITEM_POLICY_VERSION,
            "sha256": stable_json_sha256({
                "version": ANSWER_ITEM_POLICY_VERSION, "facts": facts, "caveats": caveats,
            }),
        },
    }
    answer = normalize_answer_item_text(answer)
    for name, items in (("facts", facts), ("caveats", caveats)):
        matched = []
        missing = []
        for item in items:
            ok = contains_all(answer, item["requiredAll"])
            ok = ok and (
                not item["requiredAny"] or contains_any(answer, item["requiredAny"])
            )
            ok = ok and (
                not item["requiredRegexAny"]
                or matches_any_regex(answer, item["requiredRegexAny"])
            )
            (matched if ok else missing).append(item["id"])
        result[name] = {
            "matchedIds": matched,
            "missingIds": missing,
            "matchedCount": len(matched),
            "totalCount": len(items),
            "fraction": len(matched) / len(items) if items else None,
        }
    return result


def answer_item_failures(completeness: dict[str, Any]) -> list[str]:
    return [
        f"answer_{name}"
        for name in ("facts", "caveats")
        if completeness[name]["missingIds"]
    ]


def build_completeness_summary(cases: list[dict[str, Any]]) -> dict[str, Any]:
    observations = [case.get("answerCompleteness", {}) for case in cases]
    annotated = [item for item in observations if item.get("status") == "annotated"]
    result: dict[str, Any] = {
        "totalCases": len(cases),
        "annotatedCases": len(annotated),
        "notAnnotatedCases": sum(
            item.get("status") == "not_annotated" for item in observations
        ),
        "unavailableCases": sum(
            item.get("status") not in ("annotated", "not_annotated")
            for item in observations
        ),
        "annotationCoverage": len(annotated) / len(cases) if cases else None,
    }
    for name in ("facts", "caveats"):
        matched = sum(item[name]["matchedCount"] for item in annotated)
        total = sum(item[name]["totalCount"] for item in annotated)
        result[name] = {
            "matchedCount": matched,
            "totalCount": total,
            "fraction": matched / total if total else None,
        }
    return result


def build_data_state_identity(payload: Mapping[str, Any]) -> dict[str, Any]:
    return build_collector_data_state_identity(payload)


def validate_data_state_identity(identity: Mapping[str, Any]) -> list[str]:
    return validate_collector_data_state_identity(identity)


def load_data_state_identity(path: Path) -> dict[str, Any]:
    return load_collector_document(path)[1]


def _read_linux_pressure(resource: str) -> dict[str, dict[str, float | int]]:
    pressure: dict[str, dict[str, float | int]] = {}
    path = Path("/proc/pressure") / resource
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError:
        return pressure
    for line in lines:
        tokens = line.split()
        if not tokens:
            continue
        category = tokens[0]
        values: dict[str, float | int] = {}
        for token in tokens[1:]:
            key, separator, raw_value = token.partition("=")
            if not separator:
                continue
            try:
                values[key] = int(raw_value) if key == "total" else float(raw_value)
            except ValueError:
                continue
        pressure[category] = values
    return pressure


def _read_linux_vmstat_swap_counters() -> dict[str, int | None]:
    counters: dict[str, int | None] = {"pswpin": None, "pswpout": None}
    try:
        lines = Path("/proc/vmstat").read_text(encoding="utf-8").splitlines()
    except OSError:
        return counters
    for line in lines:
        key, separator, raw_value = line.partition(" ")
        if not separator or key not in counters:
            continue
        try:
            counters[key] = int(raw_value.strip())
        except ValueError:
            counters[key] = None
    return counters


def capture_host_snapshot() -> dict[str, Any]:
    cpu_count = os.cpu_count() or 1
    try:
        load_1m, load_5m, load_15m = os.getloadavg()
    except OSError:
        load_1m = load_5m = load_15m = None
    memory: dict[str, int] = {}
    try:
        for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
            key, _, raw_value = line.partition(":")
            first_token = raw_value.strip().split(maxsplit=1)[0]
            if key in {"MemTotal", "MemAvailable", "SwapTotal", "SwapFree"}:
                memory[f"{key}KiB"] = int(first_token)
    except (OSError, ValueError, IndexError):
        memory = {}
    swap_counters = _read_linux_vmstat_swap_counters()
    return {
        "schemaVersion": HOST_SNAPSHOT_SCHEMA_VERSION,
        "capturedAt": utc_now_iso(),
        "capturedMonotonicNs": time.monotonic_ns(),
        "cpuCount": cpu_count,
        "load1m": round(load_1m, 3) if load_1m is not None else None,
        "load5m": round(load_5m, 3) if load_5m is not None else None,
        "load15m": round(load_15m, 3) if load_15m is not None else None,
        "load1mPerCpu": round(load_1m / cpu_count, 4)
        if load_1m is not None
        else None,
        "pressure": {
            resource: _read_linux_pressure(resource)
            for resource in ("cpu", "memory", "io")
        },
        **memory,
        **swap_counters,
    }


def capture_host_activity_sample() -> tuple[dict[str, Any], dict[str, Any]]:
    start = capture_host_snapshot()
    time.sleep(HOST_SWAP_ACTIVITY_SAMPLE_SECONDS)
    return start, capture_host_snapshot()


def build_host_eligibility_policy(
    *,
    max_load_per_cpu: float = 1.25,
    min_available_memory_percent: float = DEFAULT_MIN_HOST_AVAILABLE_MEMORY_PERCENT,
    max_swap_io_pages_per_second: float = DEFAULT_MAX_HOST_SWAP_IO_PAGES_PER_SECOND,
    max_cpu_psi_some_avg10: float = DEFAULT_MAX_HOST_CPU_PSI_SOME_AVG10,
    max_memory_psi_some_avg10: float = DEFAULT_MAX_HOST_MEMORY_PSI_SOME_AVG10,
    max_memory_psi_full_avg10: float = DEFAULT_MAX_HOST_MEMORY_PSI_FULL_AVG10,
    max_io_psi_some_avg10: float = DEFAULT_MAX_HOST_IO_PSI_SOME_AVG10,
    max_io_psi_full_avg10: float = DEFAULT_MAX_HOST_IO_PSI_FULL_AVG10,
) -> dict[str, Any]:
    return {
        "maxLoad1mPerCpu": max_load_per_cpu,
        "minAvailableMemoryPercent": min_available_memory_percent,
        "maxSwapIoPagesPerSecond": max_swap_io_pages_per_second,
        "maxPsiSomeAvg10": {
            "cpu": max_cpu_psi_some_avg10,
            "memory": max_memory_psi_some_avg10,
            "io": max_io_psi_some_avg10,
        },
        "maxPsiFullAvg10": {
            "memory": max_memory_psi_full_avg10,
            "io": max_io_psi_full_avg10,
        },
    }


def validate_host_eligibility_policy(policy: Mapping[str, Any]) -> list[str]:
    invalid: list[str] = []
    for key in (
        "maxLoad1mPerCpu",
        "minAvailableMemoryPercent",
        "maxSwapIoPagesPerSecond",
    ):
        value = finite_number(policy.get(key), minimum=0.0)
        if (
            value is None
            or (key == "maxLoad1mPerCpu" and value <= 0.0)
            or (key == "minAvailableMemoryPercent" and value > 100.0)
        ):
            invalid.append(key)
    for category, resources in (
        ("maxPsiSomeAvg10", ("cpu", "memory", "io")),
        ("maxPsiFullAvg10", ("memory", "io")),
    ):
        thresholds = policy.get(category)
        if not isinstance(thresholds, Mapping):
            invalid.append(category)
            continue
        for resource in resources:
            value = finite_number(thresholds.get(resource), minimum=0.0)
            if value is None or value > 100.0:
                invalid.append(f"{category}.{resource}")
    return invalid


def validate_release_host_eligibility_policy(policy: Mapping[str, Any]) -> list[str]:
    """Reject policy overrides that weaken the authoritative release thresholds."""
    invalid = validate_host_eligibility_policy(policy)
    if invalid:
        return invalid
    release_policy = build_host_eligibility_policy()
    if float(policy["maxLoad1mPerCpu"]) > float(release_policy["maxLoad1mPerCpu"]):
        invalid.append("maxLoad1mPerCpu:weakened")
    if float(policy["minAvailableMemoryPercent"]) < float(
        release_policy["minAvailableMemoryPercent"]
    ):
        invalid.append("minAvailableMemoryPercent:weakened")
    if float(policy["maxSwapIoPagesPerSecond"]) > float(
        release_policy["maxSwapIoPagesPerSecond"]
    ):
        invalid.append("maxSwapIoPagesPerSecond:weakened")
    for category in ("maxPsiSomeAvg10", "maxPsiFullAvg10"):
        release_thresholds = release_policy[category]
        thresholds = policy[category]
        for resource, release_value in release_thresholds.items():
            if float(thresholds[resource]) > float(release_value):
                invalid.append(f"{category}.{resource}:weakened")
    return sorted(set(invalid))


def _evaluate_load(
    snapshot: Mapping[str, Any],
    policy: Mapping[str, Any],
    computed: dict[str, float],
) -> list[str]:
    cpu_count = finite_number(snapshot.get("cpuCount"), minimum=1.0)
    load_1m = finite_number(snapshot.get("load1m"), minimum=0.0)
    max_load = finite_number(policy.get("maxLoad1mPerCpu"), minimum=0.0)
    if cpu_count is None or load_1m is None or max_load is None:
        return ["load.invalid"]
    computed["load1mPerCpu"] = round(load_1m / cpu_count, 6)
    return ["load1mPerCpu"] if computed["load1mPerCpu"] > max_load else []


def _evaluate_memory(
    snapshot: Mapping[str, Any],
    policy: Mapping[str, Any],
    computed: dict[str, float],
) -> list[str]:
    memory_total = finite_number(snapshot.get("MemTotalKiB"), minimum=1.0)
    memory_available = finite_number(snapshot.get("MemAvailableKiB"), minimum=0.0)
    min_memory = finite_number(policy.get("minAvailableMemoryPercent"), minimum=0.0)
    if (
        memory_total is None
        or memory_available is None
        or memory_available > memory_total
        or min_memory is None
    ):
        return ["memory.invalid"]
    computed["availableMemoryPercent"] = round(
        memory_available / memory_total * 100.0,
        6,
    )
    return (
        ["availableMemoryPercent"]
        if computed["availableMemoryPercent"] < min_memory
        else []
    )


def _nonnegative_int(value: Any) -> int | None:
    if (
        isinstance(value, bool)
        or not isinstance(value, int)
        or value < 0
        or value > MAX_LINUX_COUNTER_VALUE
    ):
        return None
    return value


def _evaluate_swap_activity(
    start_snapshot: Mapping[str, Any],
    snapshot: Mapping[str, Any],
    policy: Mapping[str, Any],
    computed: dict[str, float],
) -> list[str]:
    start_monotonic_ns = _nonnegative_int(start_snapshot.get("capturedMonotonicNs"))
    end_monotonic_ns = _nonnegative_int(snapshot.get("capturedMonotonicNs"))
    start_pswpin = _nonnegative_int(start_snapshot.get("pswpin"))
    end_pswpin = _nonnegative_int(snapshot.get("pswpin"))
    start_pswpout = _nonnegative_int(start_snapshot.get("pswpout"))
    end_pswpout = _nonnegative_int(snapshot.get("pswpout"))
    max_swap_io = finite_number(policy.get("maxSwapIoPagesPerSecond"), minimum=0.0)
    if (
        start_monotonic_ns is None
        or end_monotonic_ns is None
        or end_monotonic_ns <= start_monotonic_ns
        or start_pswpin is None
        or end_pswpin is None
        or end_pswpin < start_pswpin
        or start_pswpout is None
        or end_pswpout is None
        or end_pswpout < start_pswpout
        or max_swap_io is None
    ):
        return ["swapIo.invalid"]
    elapsed_seconds = (end_monotonic_ns - start_monotonic_ns) / 1_000_000_000
    swap_in_pages_per_second = (end_pswpin - start_pswpin) / elapsed_seconds
    swap_out_pages_per_second = (end_pswpout - start_pswpout) / elapsed_seconds
    swap_io_pages_per_second = (
        swap_in_pages_per_second + swap_out_pages_per_second
    )
    computed["swapInPagesPerSecond"] = round(swap_in_pages_per_second, 6)
    computed["swapOutPagesPerSecond"] = round(swap_out_pages_per_second, 6)
    computed["swapIoPagesPerSecond"] = round(swap_io_pages_per_second, 6)
    return (
        ["swapIoPagesPerSecond"]
        if swap_io_pages_per_second > max_swap_io
        else []
    )


def _evaluate_pressure_metric(
    pressure: Mapping[str, Any],
    thresholds: Any,
    resource: str,
    pressure_class: str,
    computed: dict[str, float],
) -> list[str]:
    pressure_resource = pressure.get(resource)
    pressure_values = (
        pressure_resource.get(pressure_class)
        if isinstance(pressure_resource, Mapping)
        else None
    )
    avg10 = (
        finite_number(pressure_values.get("avg10"), minimum=0.0)
        if isinstance(pressure_values, Mapping)
        else None
    )
    threshold = (
        finite_number(thresholds.get(resource), minimum=0.0)
        if isinstance(thresholds, Mapping)
        else None
    )
    metric = f"{resource}Psi{pressure_class.title()}Avg10"
    if avg10 is None or threshold is None:
        return [f"{metric}.invalid"]
    computed[metric] = avg10
    return [metric] if avg10 > threshold else []


def _evaluate_pressure(
    snapshot: Mapping[str, Any],
    policy: Mapping[str, Any],
    computed: dict[str, float],
) -> list[str]:
    pressure = snapshot.get("pressure")
    if not isinstance(pressure, Mapping):
        return ["pressure.invalid"]
    violations: list[str] = []
    for category, resources in (
        ("maxPsiSomeAvg10", ("cpu", "memory", "io")),
        ("maxPsiFullAvg10", ("memory", "io")),
    ):
        pressure_class = "some" if category == "maxPsiSomeAvg10" else "full"
        for resource in resources:
            violations.extend(
                _evaluate_pressure_metric(
                    pressure,
                    policy.get(category),
                    resource,
                    pressure_class,
                    computed,
                )
            )
    return violations


def evaluate_host_snapshot(
    snapshot: Mapping[str, Any],
    policy: Mapping[str, Any],
    *,
    swap_activity_start: Mapping[str, Any],
) -> dict[str, Any]:
    """Recompute host eligibility exclusively from raw snapshot measurements."""
    violations = [f"invalidPolicy:{item}" for item in validate_host_eligibility_policy(policy)]
    computed: dict[str, float] = {}
    if swap_activity_start.get("schemaVersion") != HOST_SNAPSHOT_SCHEMA_VERSION:
        violations.append("swapActivityStart.schemaVersion")
    if snapshot.get("schemaVersion") != HOST_SNAPSHOT_SCHEMA_VERSION:
        violations.append("snapshot.schemaVersion")
    violations.extend(_evaluate_load(snapshot, policy, computed))
    violations.extend(_evaluate_memory(snapshot, policy, computed))
    violations.extend(
        _evaluate_swap_activity(swap_activity_start, snapshot, policy, computed)
    )
    violations.extend(_evaluate_pressure(snapshot, policy, computed))
    return {
        "passed": not violations,
        "violations": sorted(set(violations)),
        "computed": computed,
    }


def _sequence_snapshot_values(
    phase: str,
    snapshot: Mapping[str, Any] | None,
) -> tuple[datetime | None, int | None, list[str]]:
    violations: list[str] = []
    captured_at = snapshot.get("capturedAt") if snapshot is not None else None
    try:
        timestamp = (
            datetime.fromisoformat(captured_at)
            if isinstance(captured_at, str)
            else None
        )
    except ValueError:
        timestamp = None
    if timestamp is None or timestamp.tzinfo is None:
        violations.append(f"{phase}.capturedAt")
        timestamp = None
    monotonic_value = (
        snapshot.get("capturedMonotonicNs") if snapshot is not None else None
    )
    if (
        isinstance(monotonic_value, bool)
        or not isinstance(monotonic_value, int)
        or monotonic_value < 0
    ):
        violations.append(f"{phase}.capturedMonotonicNs")
        monotonic_value = None
    return timestamp, monotonic_value, violations


def _strictly_increasing(values: Mapping[str, Any]) -> bool:
    phase_order = ("preStart", "pre", "mid", "post")
    return len(values) == len(phase_order) and all(
        values[earlier] < values[later]
        for earlier, later in zip(phase_order, phase_order[1:])
    )


def evaluate_host_snapshot_sequence(
    snapshots: Mapping[str, Mapping[str, Any]],
) -> dict[str, Any]:
    """Require chronologically ordered preflight-start/pre/mid/post snapshots."""
    violations: list[str] = []
    timestamps: dict[str, datetime] = {}
    monotonic_values: dict[str, int] = {}
    for phase in ("preStart", "pre", "mid", "post"):
        snapshot = snapshots.get(phase)
        timestamp, monotonic_value, phase_violations = _sequence_snapshot_values(
            phase,
            snapshot if isinstance(snapshot, Mapping) else None,
        )
        violations.extend(phase_violations)
        if timestamp is not None:
            timestamps[phase] = timestamp
        if monotonic_value is not None:
            monotonic_values[phase] = monotonic_value
    if len(timestamps) == 4 and not _strictly_increasing(timestamps):
        violations.append("capturedAt:notStrictlyIncreasing")
    if len(monotonic_values) == 4 and not _strictly_increasing(monotonic_values):
        violations.append("capturedMonotonicNs:notStrictlyIncreasing")
    return {"passed": not violations, "violations": violations}


def valid_artifact_digest(value: Any) -> bool:
    return isinstance(value, str) and bool(ARTIFACT_DIGEST_PATTERN.fullmatch(value.strip()))


def normalized_artifact_digest(value: str) -> str:
    normalized = value.strip()
    return normalized.removeprefix("sha256:")


def _sha256_file_value(path: Path) -> str | None:
    try:
        value = path.read_text(encoding="utf-8").strip()
    except OSError:
        return None
    return hashlib.sha256(value.encode("utf-8")).hexdigest() if value else None


def _sha256_first_file_value(paths: Sequence[Path]) -> str | None:
    return next(
        (value for path in paths if (value := _sha256_file_value(path)) is not None),
        None,
    )


def _read_cgroup_value(path: str) -> str:
    try:
        return Path(path).read_text(encoding="utf-8").strip()
    except OSError:
        return "unavailable"


def _read_cgroup_cpu_limit() -> str:
    unified = _read_cgroup_value("/sys/fs/cgroup/cpu.max")
    if unified != "unavailable":
        return unified
    quota = _read_cgroup_value("/sys/fs/cgroup/cpu/cpu.cfs_quota_us")
    period = _read_cgroup_value("/sys/fs/cgroup/cpu/cpu.cfs_period_us")
    return (
        f"{quota} {period}"
        if "unavailable" not in (quota, period)
        else "unavailable"
    )


def _read_cgroup_memory_limit() -> str:
    unified = _read_cgroup_value("/sys/fs/cgroup/memory.max")
    return (
        unified
        if unified != "unavailable"
        else _read_cgroup_value("/sys/fs/cgroup/memory/memory.limit_in_bytes")
    )


def build_environment_identity(
    host_snapshot: Mapping[str, Any],
    *,
    system: str | None = None,
    kernel_release: str | None = None,
    machine: str | None = None,
    host_id_sha256: str | None = None,
    boot_id_sha256: str | None = None,
    cpu_affinity_count: int | None = None,
    cgroup_cpu_max: str | None = None,
    cgroup_memory_max: str | None = None,
) -> dict[str, Any]:
    if cpu_affinity_count is None:
        try:
            cpu_affinity_count = len(os.sched_getaffinity(0))
        except (AttributeError, OSError):
            cpu_affinity_count = os.cpu_count() or 1
    definition = {
        "schemaVersion": ENVIRONMENT_IDENTITY_SCHEMA_VERSION,
        "system": system or platform.system(),
        "kernelRelease": kernel_release or platform.release(),
        "machine": machine or platform.machine(),
        "hostIdSha256": host_id_sha256
        or _sha256_first_file_value(
            (
                Path("/etc/machine-id"),
                Path("/var/lib/dbus/machine-id"),
                Path("/sys/class/dmi/id/product_uuid"),
            )
        ),
        "bootIdSha256": boot_id_sha256
        or _sha256_file_value(Path("/proc/sys/kernel/random/boot_id")),
        "cpuCount": host_snapshot.get("cpuCount"),
        "cpuAffinityCount": cpu_affinity_count,
        "memTotalKiB": host_snapshot.get("MemTotalKiB"),
        "cgroupCpuMax": cgroup_cpu_max
        if cgroup_cpu_max is not None
        else _read_cgroup_cpu_limit(),
        "cgroupMemoryMax": cgroup_memory_max
        if cgroup_memory_max is not None
        else _read_cgroup_memory_limit(),
    }
    return {**definition, "fingerprintSha256": stable_json_sha256(definition)}


def _validate_identity_strings(identity: Mapping[str, Any]) -> list[str]:
    invalid: list[str] = []
    for key in (
        "system",
        "kernelRelease",
        "machine",
        "hostIdSha256",
        "bootIdSha256",
        "cgroupCpuMax",
        "cgroupMemoryMax",
    ):
        value = identity.get(key)
        is_unavailable_cgroup = (
            key in {"cgroupCpuMax", "cgroupMemoryMax"} and value == "unavailable"
        )
        if not isinstance(value, str) or not value.strip() or is_unavailable_cgroup:
            invalid.append(key)
    return invalid


def _validate_identity_fingerprint(identity: Mapping[str, Any]) -> list[str]:
    fingerprint = identity.get("fingerprintSha256")
    if not valid_sha256(fingerprint):
        return ["fingerprintSha256"]
    definition = {
        key: value for key, value in identity.items() if key != "fingerprintSha256"
    }
    return (
        ["fingerprintSha256:stale"]
        if stable_json_sha256(definition) != fingerprint
        else []
    )


def validate_environment_identity(identity: Mapping[str, Any]) -> list[str]:
    invalid = _validate_identity_strings(identity)
    if identity.get("schemaVersion") != ENVIRONMENT_IDENTITY_SCHEMA_VERSION:
        invalid.append("schemaVersion")
    for key in ("hostIdSha256", "bootIdSha256"):
        if key not in invalid and not valid_sha256(identity.get(key)):
            invalid.append(key)
    invalid.extend(
        key
        for key in ("cpuCount", "cpuAffinityCount", "memTotalKiB")
        if finite_number(identity.get(key), minimum=1.0) is None
    )
    invalid.extend(_validate_identity_fingerprint(identity))
    return sorted(set(invalid))


def valid_sha256(value: Any) -> bool:
    return (
        isinstance(value, str)
        and len(value) == 64
        and all(character in "0123456789abcdef" for character in value)
    )


def session_cookie_path(environment: Mapping[str, str]) -> Path | None:
    name = environment.get("IRONRAG_SESSION_COOKIE_FILE", "").strip()
    return Path(name) if name else None


def resolve_session_cookie(environment: Mapping[str, str] | None = None) -> str:
    env = os.environ if environment is None else environment
    direct = env.get("IRONRAG_SESSION_COOKIE", "").strip()
    path = session_cookie_path(env)
    if direct and path:
        raise ValueError(
            "set only one of IRONRAG_SESSION_COOKIE or IRONRAG_SESSION_COOKIE_FILE"
        )
    if path:
        try:
            direct = path.read_text(encoding="utf-8").strip()
        except OSError as error:
            raise ValueError(f"cannot read IRONRAG_SESSION_COOKIE_FILE: {error}") from error
    if not direct:
        raise ValueError(
            "IRONRAG_SESSION_COOKIE or IRONRAG_SESSION_COOKIE_FILE is required"
        )
    return direct


def permute_cases_for_round(
    cases: Sequence[BenchmarkCase],
    round_id: str,
    suite_id: str,
) -> list[BenchmarkCase]:
    """Return a stable pseudo-random case order keyed by paired round and suite."""
    order = permute_case_ids_for_round(
        [case.case_id for case in cases],
        round_id,
        suite_id,
    )
    cases_by_id = {case.case_id: case for case in cases}
    if len(cases_by_id) != len(cases):
        raise ValueError(f"duplicate case id in suite {suite_id}")
    return [cases_by_id[case_id] for case_id in order]


def permute_case_ids_for_round(
    case_ids: Sequence[str],
    round_id: str,
    suite_id: str,
) -> list[str]:
    return sorted(
        case_ids,
        key=lambda case_id: (
            hashlib.sha256(
                f"{CASE_ORDER_POLICY}\0{round_id}\0{suite_id}\0{case_id}".encode(
                    "utf-8"
                )
            ).digest(),
            case_id,
        ),
    )


def case_definition_payload(case: BenchmarkCase) -> dict[str, Any]:
    """Return every suite-controlled input that can affect a case outcome."""
    validate_expected_clarification(case.expected_clarification)
    return {
        "caseId": case.case_id,
        "question": case.question,
        "searchQuery": case.search_query,
        "expectedDocumentsContains": case.expected_documents_contains,
        "searchRequiredAll": case.search_required_all,
        **case.turn_expectations(),
        "minChunkReferenceCount": case.min_chunk_reference_count,
        "minPreparedSegmentReferenceCount": case.min_prepared_segment_reference_count,
        "minTechnicalFactReferenceCount": case.min_technical_fact_reference_count,
        "minEntityReferenceCount": case.min_entity_reference_count,
        "minRelationReferenceCount": case.min_relation_reference_count,
        "expectedEntityReferenceLabelsContains": (
            case.expected_entity_reference_labels_contains
        ),
        "expectedRelationReferenceTextContains": (
            case.expected_relation_reference_text_contains
        ),
        # These values include rank_relevance.json overrides resolved by
        # load_suite, so changing an external relevance label changes the
        # definition hash just like changing the suite JSON itself.
        "relevantDocuments": case.relevant_documents,
        "relevantChunks": case.relevant_chunks,
        **({"expectedFacts": case.expected_facts} if case.expected_facts else {}),
        **({"mandatoryCaveats": case.mandatory_caveats} if case.mandatory_caveats else {}),
        **({"precedingTurns": case.preceding_turns} if case.preceding_turns else {}),
        **(
            {"expectedClarification": case.expected_clarification}
            if case.expected_clarification is not None else {}
        ),
    }


def case_definition_sha256(case: BenchmarkCase) -> str:
    return stable_json_sha256(
        {
            "schemaVersion": BENCHMARK_INTEGRITY_SCHEMA_VERSION,
            "case": case_definition_payload(case),
        }
    )


def corpus_bytes_sha256(document_bytes: list[bytes]) -> str:
    """Hash ordered corpus bytes with unambiguous length framing."""
    digest = hashlib.sha256()
    digest.update(b"ironrag-grounded-corpus-v1\0")
    digest.update(len(document_bytes).to_bytes(8, byteorder="big", signed=False))
    for index, payload in enumerate(document_bytes):
        digest.update(index.to_bytes(8, byteorder="big", signed=False))
        digest.update(len(payload).to_bytes(8, byteorder="big", signed=False))
        digest.update(payload)
    return digest.hexdigest()


def corpus_sha256(document_paths: list[Path]) -> str:
    return corpus_bytes_sha256([document_path.read_bytes() for document_path in document_paths])


def build_suite_integrity(
    suite_payload: dict[str, Any],
    cases: list[BenchmarkCase],
    document_paths: list[Path],
    server_document_bytes: dict[Path, bytes],
) -> dict[str, Any]:
    document_references = [
        Path(str(item)).as_posix() for item in suite_payload.get("documents", [])
    ]
    suite_definition = {
        "schemaVersion": BENCHMARK_INTEGRITY_SCHEMA_VERSION,
        "sessionPolicy": "isolated_per_case",
        "caseOrderPolicy": CASE_ORDER_POLICY,
        "suiteId": suite_payload.get("suiteId"),
        "strictBlocking": suite_payload.get("strictBlocking", True),
        "documents": document_references,
        "cases": [case_definition_payload(case) for case in cases],
    }
    local_corpus_sha256 = corpus_sha256(document_paths)
    server_corpus_sha256 = corpus_bytes_sha256(
        [server_document_bytes[path] for path in document_paths]
    )
    if server_corpus_sha256 != local_corpus_sha256:
        raise RuntimeError(
            f"server corpus bytes do not match local fixtures for suite {suite_payload.get('suiteId')}"
        )
    return {
        "schemaVersion": BENCHMARK_INTEGRITY_SCHEMA_VERSION,
        "suiteDefinitionSha256": stable_json_sha256(suite_definition),
        "corpusSha256": local_corpus_sha256,
        "serverCorpusSha256": server_corpus_sha256,
        "corpusVerification": "server_source_bytes",
    }


def build_matrix_integrity(
    suite_results: list[dict[str, Any]],
    *,
    query_top_k: int,
    skip_upload: bool,
    normalize_reused_library: bool,
    cache_policy: str = "cold",
    round_id: str = "round-1",
) -> dict[str, Any]:
    if cache_policy not in CACHE_POLICIES:
        raise ValueError(f"unsupported cache policy: {cache_policy}")
    definition = {
        "schemaVersion": BENCHMARK_INTEGRITY_SCHEMA_VERSION,
        "sessionPolicy": "isolated_per_case",
        "caseOrderPolicy": CASE_ORDER_POLICY,
        "queryTopK": query_top_k,
        "skipUpload": skip_upload,
        "canonicalizeReusedLibrary": normalize_reused_library,
        "cachePolicy": cache_policy,
        "roundId": round_id,
        "answerBeforeRankProbe": True,
        "suites": [
            {
                "suiteId": (suite.get("suite") or {}).get("suiteId"),
                "suiteDefinitionSha256": (suite.get("integrity") or {}).get(
                    "suiteDefinitionSha256"
                ),
                "corpusSha256": (suite.get("integrity") or {}).get("corpusSha256"),
                "serverCorpusSha256": (suite.get("integrity") or {}).get(
                    "serverCorpusSha256"
                ),
                "corpusVerification": (suite.get("integrity") or {}).get(
                    "corpusVerification"
                ),
                "caseOrder": suite.get("caseOrder"),
            }
            for suite in suite_results
        ],
    }
    return {
        "schemaVersion": BENCHMARK_INTEGRITY_SCHEMA_VERSION,
        "sessionPolicy": "isolated_per_case",
        "caseOrderPolicy": CASE_ORDER_POLICY,
        "queryTopK": query_top_k,
        "skipUpload": skip_upload,
        "canonicalizeReusedLibrary": normalize_reused_library,
        "cachePolicy": cache_policy,
        "roundId": round_id,
        "answerBeforeRankProbe": True,
        "matrixDefinitionSha256": stable_json_sha256(definition),
    }


class OrdinaryAttestationError(RuntimeError):
    """The ordinary guard or process witness did not validate."""


def _ordinary_sha256(value: Any, label: str) -> str:
    if not isinstance(value, str) or re.fullmatch(r"[0-9a-f]{64}", value) is None:
        raise ValueError(f"{label} must be lowercase SHA-256")
    return value


def canonical_uuid(value: Any, label: str) -> str:
    if not isinstance(value, str):
        raise ValueError(f"{label} must be a UUID")
    try:
        parsed = UUID(value)
    except ValueError:
        raise ValueError(f"{label} must be a UUID") from None
    if str(parsed) != value:
        raise ValueError(f"{label} must be a canonical UUID")
    return value


def _ordinary_text(value: Any, label: str) -> str:
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"{label} must be non-empty text")
    return value


def _ordinary_release(value: Any) -> str:
    release = _ordinary_text(value, "release")
    if release == "unversioned-local-build":
        raise ValueError("ordinary attestation requires an identified release")
    return release


def _ordinary_url(value: Any) -> str:
    text = _ordinary_text(value, "baseUrl").strip().rstrip("/")
    try:
        parsed = urllib.parse.urlsplit(text)
        port = parsed.port
    except ValueError:
        raise ValueError("baseUrl must be a canonical HTTPS /v1 endpoint") from None
    if (
        parsed.scheme != "https"
        or not parsed.hostname
        or port == 0
        or parsed.username is not None
        or parsed.password is not None
        or parsed.query
        or parsed.fragment
        or parsed.path != "/v1"
    ):
        raise ValueError("baseUrl must be a canonical HTTPS /v1 endpoint")
    return text


@dataclass(frozen=True)
class OrdinaryTarget:
    base_url: str
    release_bundle_sha256: str
    release_pipeline_id: str
    source_commit: str
    backend_image_digest: str
    release: str
    service: str
    environment: str
    role: str
    executable_sha256: str
    postgres_deployment_id: str
    postgres_instance_fingerprint_sha256: str
    redis_run_id_sha256: str
    redis_logical_db: int


def _read_pinned_ordinary_json(
    path: Path, sha256: str, label: str, *, private: bool = False
) -> Any:
    max_bytes = 128 * 1024
    try:
        with path.open("rb") as source:
            info = os.fstat(source.fileno())
            if not stat.S_ISREG(info.st_mode):
                raise ValueError(f"{label} must be a regular file")
            if private and (info.st_uid != os.getuid() or info.st_mode & 0o077):
                raise ValueError(f"{label} must be owner-only")
            raw = source.read(max_bytes + 1)
    except OSError:
        raise ValueError(f"{label} is not readable") from None
    if len(raw) > max_bytes or hashlib.sha256(raw).hexdigest() != sha256:
        raise ValueError(f"{label} does not match the trusted SHA-256")
    try:
        return json.loads(raw)
    except (UnicodeError, json.JSONDecodeError):
        raise ValueError(f"{label} is not valid JSON") from None


VERSION_ENDPOINT_PATH = "/version"


def _validate_ordinary_bundle_backend(images: Any) -> str:
    if not isinstance(images, list) or not all(isinstance(image, dict) for image in images):
        raise ValueError("release bundle images are invalid")
    backends = [image for image in images if image.get("artifact_key") == "backend"]
    if len(backends) != 1 or backends[0].get("build_job") != "image:backend:build":
        raise ValueError("release bundle must identify exactly one backend build")
    backend = backends[0]
    backend_digest = backend.get("digest")
    if not isinstance(backend_digest, str) or re.fullmatch(
        r"sha256:[0-9a-f]{64}", backend_digest
    ) is None:
        raise ValueError("release bundle backend digest must be lowercase SHA-256")
    repository = _ordinary_text(backend.get("repository"), "release bundle backend repository")
    if backend.get("digest_ref") != f"{repository}@{backend_digest}":
        raise ValueError("release bundle backend digest_ref does not match its digest")
    return backend_digest


def _validate_ordinary_bundle(release_bundle: Path, bundle_sha256: str) -> tuple[str, str, str, Any]:
    bundle = _read_pinned_ordinary_json(release_bundle, bundle_sha256, "release bundle")
    if not isinstance(bundle, dict) or bundle.get("schema") != "ci-components.release/v1":
        raise ValueError("ordinary release bundle has an unsupported schema")
    source_commit = bundle.get("commit")
    if not isinstance(source_commit, str) or re.fullmatch(
        r"(?:[0-9a-f]{40}|[0-9a-f]{64})", source_commit
    ) is None:
        raise ValueError("release bundle commit must be a full lowercase Git object ID")
    pipeline_id = bundle.get("pipeline_id")
    if not isinstance(pipeline_id, str) or re.fullmatch(r"[1-9][0-9]*", pipeline_id) is None:
        raise ValueError("release bundle pipeline_id is invalid")
    backend_digest = _validate_ordinary_bundle_backend(bundle.get("images"))
    return source_commit, pipeline_id, backend_digest, bundle.get("version")


def load_ordinary_target(
    path: Path, target_sha256: str, release_bundle: Path
) -> OrdinaryTarget:
    payload = _read_pinned_ordinary_json(
        path, target_sha256, "ordinary target", private=True
    )
    if not isinstance(payload, dict) or set(payload) != {
        "baseUrl", "releaseBundleSha256", "service", "environment", "role",
        "executableSha256", "postgres", "redis",
    }:
        raise ValueError("ordinary target has an unsupported schema")
    postgres = payload.get("postgres")
    redis = payload.get("redis")
    if not isinstance(postgres, dict) or set(postgres) != ORDINARY_POSTGRES_KEYS:
        raise ValueError("ordinary target postgres schema is unsupported")
    if not isinstance(redis, dict) or set(redis) != ORDINARY_REDIS_KEYS:
        raise ValueError("ordinary target redis schema is unsupported")
    bundle_sha256 = _ordinary_sha256(
        payload.get("releaseBundleSha256"), "releaseBundleSha256"
    )
    source_commit, pipeline_id, backend_digest, bundle_version = _validate_ordinary_bundle(
        release_bundle, bundle_sha256
    )
    logical_db = redis.get("logicalDb")
    if isinstance(logical_db, bool) or not isinstance(logical_db, int) or logical_db < 0:
        raise ValueError("redis.logicalDb must be a non-negative integer")
    return OrdinaryTarget(
        base_url=_ordinary_url(payload.get("baseUrl")),
        release_bundle_sha256=bundle_sha256,
        release_pipeline_id=pipeline_id,
        source_commit=source_commit,
        backend_image_digest=backend_digest,
        release=_ordinary_release(bundle_version),
        service=_ordinary_text(payload.get("service"), "service"),
        environment=_ordinary_text(payload.get("environment"), "environment"),
        role=_ordinary_text(payload.get("role"), "role"),
        executable_sha256=_ordinary_sha256(payload.get("executableSha256"), "executableSha256"),
        postgres_deployment_id=canonical_uuid(
            postgres.get("deploymentId"), "postgres.deploymentId"
        ),
        postgres_instance_fingerprint_sha256=_ordinary_sha256(
            postgres.get("instanceFingerprintSha256"), "postgres.instanceFingerprintSha256"
        ),
        redis_run_id_sha256=_ordinary_sha256(redis.get("runIdSha256"), "redis.runIdSha256"),
        redis_logical_db=logical_db,
    )


def _validate_ordinary_witness_fields(
    witness: dict[str, Any], postgres: dict[str, Any], redis: dict[str, Any]
) -> None:
    canonical_uuid(witness.get("startupId"), "startupId")
    for field in ("identitySha256", "binarySha256", "resolvedConfigSha256", "runtimeResourcesSha256"):
        _ordinary_sha256(witness.get(field), field)
    canonical_uuid(postgres.get("deploymentId"), "postgres.deploymentId")
    _ordinary_sha256(
        postgres.get("instanceFingerprintSha256"),
        "postgres.instanceFingerprintSha256",
    )
    _ordinary_sha256(redis.get("runIdSha256"), "redis.runIdSha256")
    logical_db = redis.get("logicalDb")
    if isinstance(logical_db, bool) or not isinstance(logical_db, int) or logical_db < 0:
        raise ValueError("redis.logicalDb must be a non-negative integer")
    for key in ("service", "environment", "role"):
        _ordinary_text(witness.get(key), key)
    _ordinary_release(witness["version"])


def _validate_ordinary_witness_matches(witness: dict[str, Any], target: OrdinaryTarget) -> None:
    expected = {
        "service": target.service,
        "version": target.release,
        "environment": target.environment,
        "role": target.role,
        "binarySha256": target.executable_sha256,
    }
    for key, value in expected.items():
        if witness.get(key) != value:
            raise OrdinaryAttestationError(f"benchmark witness {key} differs from ordinary target")


def validate_ordinary_witness(witness: Any, target: OrdinaryTarget) -> dict[str, Any]:
    if not isinstance(witness, dict) or set(witness) != ORDINARY_WITNESS_KEYS:
        raise OrdinaryAttestationError("benchmark witness schema is unsupported")
    postgres = witness.get("postgres")
    redis = witness.get("redis")
    if not isinstance(postgres, dict) or set(postgres) != ORDINARY_POSTGRES_KEYS:
        raise OrdinaryAttestationError("benchmark witness postgres schema is unsupported")
    if not isinstance(redis, dict) or set(redis) != ORDINARY_REDIS_KEYS:
        raise OrdinaryAttestationError("benchmark witness redis schema is unsupported")
    try:
        _validate_ordinary_witness_fields(witness, postgres, redis)
    except ValueError as error:
        raise OrdinaryAttestationError(str(error)) from None
    _validate_ordinary_witness_matches(witness, target)
    if postgres.get("deploymentId") != target.postgres_deployment_id:
        raise OrdinaryAttestationError("benchmark witness postgres.deploymentId differs")
    if (
        postgres.get("instanceFingerprintSha256")
        != target.postgres_instance_fingerprint_sha256
    ):
        raise OrdinaryAttestationError("benchmark witness postgres instance differs")
    if redis.get("runIdSha256") != target.redis_run_id_sha256:
        raise OrdinaryAttestationError("benchmark witness redis run id differs")
    if redis.get("logicalDb") != target.redis_logical_db:
        raise OrdinaryAttestationError("benchmark witness redis logicalDb differs")
    return witness


def validate_ordinary_version(version: Any, witness: Mapping[str, Any], target: OrdinaryTarget) -> dict[str, Any]:
    if not isinstance(version, dict):
        raise OrdinaryAttestationError("/version is not a JSON object")
    expected = {
        "service": target.service,
        "version": target.release,
        "environment": target.environment,
        "role": target.role,
        "deploymentId": target.postgres_deployment_id,
        "binarySha256": target.executable_sha256,
        "resolvedConfigSha256": witness.get("resolvedConfigSha256"),
        "runtimeResourcesSha256": witness.get("runtimeResourcesSha256"),
    }
    for key, value in expected.items():
        if version.get(key) != value:
            raise OrdinaryAttestationError(f"/version {key} differs from the process witness")
    for key in PINNED_DEPENDENCY_FIELDS:
        if key not in version or version[key] is not None:
            raise OrdinaryAttestationError(f"/version {key} must be present and null in ordinary mode")
    return version


class BenchmarkClient:
    def __init__(
        self,
        base_url: str,
        session_cookie: str,
        trusted_certificate_sha256: str,
        ordinary_target: OrdinaryTarget | None = None,
    ) -> None:
        canonical_url = base_url.strip().rstrip("/")
        invalid_url = "benchmark base URL must be a canonical HTTPS /v1 endpoint"
        try:
            parsed_base_url = urllib.parse.urlsplit(canonical_url)
            host = parsed_base_url.hostname
            port = parsed_base_url.port
        except ValueError:
            raise ValueError(invalid_url) from None
        if (
            parsed_base_url.scheme != "https"
            or not host
            or port == 0
            or parsed_base_url.username is not None
            or parsed_base_url.password is not None
            or parsed_base_url.query
            or parsed_base_url.fragment
            or parsed_base_url.path != "/v1"
        ):
            raise ValueError(invalid_url)
        if ordinary_target is not None and ordinary_target.base_url != canonical_url:
            raise ValueError("ordinary target baseUrl differs from --base-url")
        self.base_url = canonical_url
        self.session_cookie = session_cookie
        self.trusted_certificate_sha256 = trusted_certificate_sha256
        self.ordinary_target = ordinary_target
        self.ordinary_witness: dict[str, Any] | None = None
        self.ordinary_identity: str | None = None
        self.ordinary_version: dict[str, Any] | None = None
        self.ordinary_receipts: list[dict[str, str]] = []
        self._ordinary_failure: str | None = None
        self.http = self._new_session()

    @property
    def ordinary_mode(self) -> bool:
        return self.ordinary_target is not None

    def _require_ordinary_transport(self) -> None:
        if self._ordinary_failure is not None:
            raise OrdinaryAttestationError(self._ordinary_failure)

    def _ordinary_receipt_failure(self, message: str) -> OrdinaryAttestationError:
        self._ordinary_failure = message
        return OrdinaryAttestationError(message)

    def _ordinary_guarded_request(
        self, method: str, path: str, *, payload: Mapping[str, Any] | None = None
    ) -> requests.Response:
        self._require_ordinary_transport()
        if self.ordinary_target is None or self.ordinary_identity is None:
            raise OrdinaryAttestationError("ordinary witness is not established")
        nonce = str(uuid4())
        headers = {
            ORDINARY_IDENTITY_HEADER: self.ordinary_identity,
            ORDINARY_NONCE_HEADER: nonce,
        }
        data = None
        if payload is not None:
            headers["Content-Type"] = ORDINARY_MEDIA_TYPE
            data = json.dumps(payload).encode("utf-8")
        try:
            response = self.http.request(
                method,
                f"{self.base_url}{path}",
                data=data,
                headers=headers,
                timeout=300 if method == "POST" else 120,
                allow_redirects=False,
            )
        except requests.RequestException:
            raise self._ordinary_receipt_failure(
                "guarded exchange produced no verifiable receipt"
            ) from None
        receipt_identity = response.headers.get(ORDINARY_IDENTITY_HEADER)
        receipt_nonce = response.headers.get(ORDINARY_NONCE_HEADER)
        if receipt_identity != self.ordinary_identity or receipt_nonce != nonce:
            raise self._ordinary_receipt_failure(
                "guarded response receipt is missing or does not match this request"
            )
        self.ordinary_receipts.append(
            {
                "method": method,
                "path": path,
                "nonce": nonce,
                "identitySha256": self.ordinary_identity,
            }
        )
        return response

    def _ordinary_json(self, method: str, path: str, payload: Mapping[str, Any] | None = None) -> Any:
        response = self._ordinary_guarded_request(method, path, payload=payload)
        self._require_2xx(response)
        return response.json()

    def _ordinary_bytes(self, path: str) -> bytes:
        response = self._ordinary_guarded_request("GET", path)
        self._require_2xx(response)
        return response.content

    def preflight_ordinary(self) -> dict[str, Any]:
        self._require_ordinary_transport()
        if self.ordinary_target is None:
            raise OrdinaryAttestationError("ordinary target is not configured")
        witness_response = self.http.get(
            f"{self.base_url}/ops/benchmark-witness",
            timeout=120,
            allow_redirects=False,
        )
        self._require_2xx(witness_response)
        witness = validate_ordinary_witness(witness_response.json(), self.ordinary_target)
        self.ordinary_witness = witness
        self.ordinary_identity = witness["identitySha256"]
        version = self._ordinary_json("GET", VERSION_ENDPOINT_PATH)
        self.ordinary_version = validate_ordinary_version(
            version, witness, self.ordinary_target
        )
        return self.ordinary_version

    def finalize_ordinary(self) -> None:
        self._require_ordinary_transport()
        if self.ordinary_target is None:
            return
        response = self.http.get(
            f"{self.base_url}/ops/benchmark-witness",
            timeout=120,
            allow_redirects=False,
        )
        self._require_2xx(response)
        final_witness = validate_ordinary_witness(response.json(), self.ordinary_target)
        if final_witness != self.ordinary_witness:
            raise OrdinaryAttestationError("ordinary process witness changed during the run")
        final_version = self._ordinary_json("GET", VERSION_ENDPOINT_PATH)
        validate_ordinary_version(final_version, final_witness, self.ordinary_target)
        if final_version != self.ordinary_version:
            raise OrdinaryAttestationError("ordinary /version changed during the run")

    @staticmethod
    def _require_2xx(response: requests.Response) -> None:
        if not 200 <= response.status_code < 300:
            raise requests.HTTPError(
                f"unexpected benchmark API HTTP status {response.status_code}",
                response=response,
            )

    def _new_session(self) -> requests.Session:
        http = pinned_requests_session(self.trusted_certificate_sha256)
        http.cookies.set("ironrag_ui_session", self.session_cookie, path="/")
        return http

    def get_json(self, path: str, **kwargs: Any) -> Any:
        if self.ordinary_mode:
            if kwargs:
                raise OrdinaryAttestationError("ordinary GET does not accept transport overrides")
            return self._ordinary_json("GET", path)
        kwargs.setdefault("allow_redirects", False)
        attempts = 1 if path.startswith(BILLING_EXECUTIONS) else 3
        for attempt in range(1, attempts + 1):
            try:
                response = self.http.get(f"{self.base_url}{path}", timeout=120, **kwargs)
                break
            except requests.ConnectionError:
                if attempt == attempts:
                    raise
                self.http = self._new_session()
                time.sleep(0.5 * attempt)
        self._require_2xx(response)
        return response.json()

    def get_bytes(self, path: str) -> bytes:
        if self.ordinary_mode:
            return self._ordinary_bytes(path)
        response = self.http.get(
            f"{self.base_url}{path}",
            timeout=120,
            allow_redirects=False,
        )
        self._require_2xx(response)
        return response.content

    def post_json(self, path: str, payload: dict[str, Any], **kwargs: Any) -> Any:
        if self.ordinary_mode:
            if kwargs:
                raise OrdinaryAttestationError("ordinary POST does not accept transport overrides")
            return self._ordinary_json("POST", path, payload=payload)
        kwargs.setdefault("allow_redirects", False)
        response = self.http.post(
            f"{self.base_url}{path}",
            json=payload,
            timeout=300,
            **kwargs,
        )
        self._require_2xx(response)
        return response.json()

    def post_multipart(self, path: str, fields: dict[str, str], file_path: Path) -> Any:
        if self.ordinary_mode:
            raise OrdinaryAttestationError("ordinary benchmark does not support uploads")
        mime_type = mimetypes.guess_type(file_path.name)[0] or "application/octet-stream"
        with file_path.open("rb") as handle:
            files = {"file": (file_path.name, handle, mime_type)}
            response = self.http.post(
                f"{self.base_url}{path}",
                data=fields,
                files=files,
                timeout=300,
                allow_redirects=False,
            )
        self._require_2xx(response)
        return response.json()


def load_rank_relevance(path: Path) -> dict[str, Any]:
    relevance_path = path.parent / RANK_RELEVANCE_FILE_NAME
    if not relevance_path.exists():
        return {}
    payload = json.loads(relevance_path.read_text(encoding="utf-8"))
    return payload.get("suites", {})


def suite_case_rank_relevance(
    rank_relevance: dict[str, Any],
    suite_id: str | None,
    case_id: str,
) -> dict[str, Any]:
    if not suite_id:
        return {}
    suite_relevance = rank_relevance.get(suite_id, {})
    if not isinstance(suite_relevance, dict):
        return {}
    cases = suite_relevance.get("cases", {})
    if not isinstance(cases, dict):
        return {}
    value = cases.get(case_id, {})
    return value if isinstance(value, dict) else {}


def load_suite(path: Path) -> tuple[list[Path], list[BenchmarkCase], dict[str, Any]]:
    payload = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(payload, dict) or not isinstance(payload.get("strictBlocking", True), bool):
        raise ValueError("benchmark suite must be an object with a boolean strictBlocking flag")
    suite_id = payload.get("suiteId")
    rank_relevance = load_rank_relevance(path)
    documents = []
    for item in payload["documents"]:
        candidate = Path(item)
        if not candidate.is_absolute():
            candidate = (path.parent / candidate).resolve()
        documents.append(candidate)

    cases = []
    case_ids: set[str] = set()
    for item in payload["cases"]:
        if not isinstance(item.get("id"), str) or not item["id"].strip():
            raise ValueError("empty benchmark case id")
        if item["id"] in case_ids:
            raise ValueError("duplicate benchmark case id")
        case_ids.add(item["id"])
        if not isinstance(item.get("question"), str) or not item["question"].strip():
            raise ValueError("empty benchmark question")
        expected_clarification = validate_expected_clarification(
            item.get("expectedClarification")
        )
        validate_turn_expectations(
            item, allow_not_run=not payload.get("strictBlocking", True)
        )
        validate_preceding_turns(
            item.get("precedingTurns", []), root=path.parent, documents=documents,
            final_id=item["id"],
        )
        validate_answer_items(
            item.get("expectedFacts", []),
            item.get("mandatoryCaveats", []),
            root=path.parent,
            documents=documents,
        )
        relevance = suite_case_rank_relevance(rank_relevance, suite_id, item["id"])
        cases.append(
            BenchmarkCase(
                case_id=item["id"],
                question=item["question"],
                preceding_turns=item.get("precedingTurns", []),
                search_query=item.get("searchQuery", item["question"]),
                expected_documents_contains=item.get("expectedDocumentsContains", []),
                search_required_all=item.get("searchRequiredAll", []),
                min_chunk_reference_count=item.get("minChunkReferenceCount", 0),
                min_prepared_segment_reference_count=item.get(
                    "minPreparedSegmentReferenceCount", 0
                ),
                min_technical_fact_reference_count=item.get("minTechnicalFactReferenceCount", 0),
                min_entity_reference_count=item.get("minEntityReferenceCount", 0),
                min_relation_reference_count=item.get("minRelationReferenceCount", 0),
                expected_entity_reference_labels_contains=item.get(
                    "expectedEntityReferenceLabelsContains", []
                ),
                expected_relation_reference_text_contains=item.get(
                    "expectedRelationReferenceTextContains", []
                ),
                relevant_documents=item.get(
                    "relevantDocuments",
                    relevance.get(
                        "relevantDocuments",
                        item.get("expectedDocumentsContains", []),
                    ),
                ),
                relevant_chunks=item.get(
                    "relevantChunks",
                    relevance.get("relevantChunks", []),
                ),
                expected_facts=item.get("expectedFacts", []),
                mandatory_caveats=item.get("mandatoryCaveats", []),
                expected_clarification=expected_clarification,
                **turn_expectation_fields(item),
            )
        )
    return documents, cases, payload


def default_suite_paths() -> list[Path]:
    base = Path(__file__).resolve().parent
    suites = sorted(base.glob("golden_*_suite.json"))
    if not suites:
        raise ValueError("no golden benchmark suites are registered")
    return suites


def load_selected_suites(
    paths: Sequence[Path], *, upload_only: bool
) -> list[tuple[Path, list[Path], list[BenchmarkCase], dict[str, Any]]]:
    suites = []
    seen: set[str] = set()
    for path in paths:
        documents, cases, payload = load_suite(path)
        suite_id = payload.get("suiteId")
        if not isinstance(suite_id, str) or not suite_id.strip():
            raise ValueError(f"missing benchmark suite id: {path}")
        if suite_id in seen:
            raise ValueError(f"duplicate benchmark suite id: {suite_id}")
        if not cases and not upload_only:
            raise ValueError(f"no cases selected in suite: {suite_id}")
        seen.add(suite_id)
        suites.append((path, documents, cases, payload))
    return suites


def resolve_upload_library(client: BenchmarkClient, args: argparse.Namespace) -> dict[str, Any]:
    if args.library_id:
        library = client.get_json(f"/catalog/libraries/{args.library_id}")
    else:
        library = client.post_json(
            f"/catalog/workspaces/{args.workspace_id}/libraries",
            {
                "displayName": args.library_name or f"Grounded Benchmark {datetime.now():%H%M%S}",
                "description": "Neutral benchmark corpus for grounded QA evaluation",
            },
        )
    if not isinstance(library, dict) or library.get("workspaceId") != args.workspace_id:
        raise ValueError("benchmark upload library does not match the workspace")
    library_id = canonical_uuid(library.get("id"), "library.id")
    if args.library_id and args.library_id != library_id:
        raise ValueError("benchmark upload library does not match --library-id")
    return library


def upload_documents(
    client: BenchmarkClient,
    library_id: str,
    document_paths: list[Path],
) -> list[dict[str, Any]]:
    uploads: list[dict[str, Any]] = []
    for document_path in document_paths:
        uploads.append(
            client.post_multipart(
                f"/content/libraries/{library_id}/documents",
                {"external_key": document_path.name},
                document_path,
            )
        )
    return uploads


def snapshot_library_state(
    client: BenchmarkClient,
    library_id: str,
    started_monotonic: float,
) -> dict[str, Any]:
    snapshot = require_object(client.get_json(f"/ops/libraries/{library_id}"), "library state")
    state = require_object(snapshot.get("state"), "state")
    if state.get("libraryId") != library_id:
        raise ValueError("benchmark state belongs to another library")
    return {
        "elapsedSeconds": round(time.monotonic() - started_monotonic, 3),
        **{
            key: require_integer(state.get(key), key, minimum=0)
            for key in ("queueDepth", "runningAttempts", "readableDocumentCount")
        },
        "degradedState": state["degradedState"],
        "knowledgeGenerationState": state["knowledgeGenerationState"],
        "latestKnowledgeGenerationId": state["latestKnowledgeGenerationId"],
    }


def fetch_library_summary(client: BenchmarkClient, library_id: str) -> dict[str, Any]:
    summary = client.get_json(f"/knowledge/libraries/{library_id}/summary")
    if not isinstance(summary, dict) or summary.get("libraryId") != library_id:
        raise ValueError("benchmark summary belongs to another library")
    return summary


GRAPH_FRAME_SECTIONS = {
    "docs": "documents", "nodes": "entities", "edges": "relations", "doc_links": "documentLinks",
}
GRAPH_FRAME_ORDER = {
    name: index
    for index, name in enumerate(("meta", "id_map", "docs", "nodes", "edges", "doc_links", "end"))
}
GRAPH_PENDING_STATUSES = frozenset({"queued", "validating", "building", "publishing", "retrying"})
GRAPH_FAILED_STATUSES = frozenset({"failed", "superseded", "expired"})


def graph_preparation_identity(preparation: dict[str, Any], library_id: str) -> dict[str, Any]:
    """Bind the admitted preparation receipt to its library and versions."""
    preparation_id = preparation["id"]
    identity = {
        "libraryId": library_id,
        "id": preparation_id,
        "formatVersion": 1,
        "projectionVersion": preparation["projectionVersion"],
        "topologyGeneration": preparation["topologyGeneration"],
        "sourceTruthVersion": preparation["sourceTruthVersion"],
    }
    if not isinstance(preparation_id, str) or not preparation_id or any(
        type(identity[key]) is not int or identity[key] < 0
        for key in ("projectionVersion", "topologyGeneration", "sourceTruthVersion")
    ) or any(preparation.get(key) != value for key, value in identity.items()):
        raise RuntimeError("Invalid graph preparation receipt")
    return identity


def wait_for_graph_preparation(
    client: BenchmarkClient,
    base: str,
    preparation: dict[str, Any],
    identity: dict[str, Any],
) -> None:
    """Poll until ready; failure states, unknown states and identity drift are terminal."""
    preparation_id = identity["id"]
    while preparation["status"] != "ready":
        if preparation["status"] in GRAPH_FAILED_STATUSES:
            raise RuntimeError(f"Graph preparation {preparation['status']}: {preparation.get('errorCode')}")
        if preparation["status"] not in GRAPH_PENDING_STATUSES:
            raise RuntimeError(f"Unknown graph preparation status: {preparation['status']}")
        time.sleep(max(0.1, min(preparation["retryAfterMs"] / 1000, 30)))
        response = client.http.get(f"{base}/{preparation_id}", timeout=120, allow_redirects=False)
        client._require_2xx(response)
        preparation = response.json()
        if any(preparation.get(key) != value for key, value in identity.items()):
            raise RuntimeError("Graph preparation identity changed")


def graph_frame_position(section: Any, previous: int, ended: bool) -> int:
    """Frames must arrive once, in canonical order, starting with metadata."""
    if ended or section not in GRAPH_FRAME_ORDER or GRAPH_FRAME_ORDER[section] < previous or (previous == -1 and section != "meta"):
        raise RuntimeError("Invalid graph frame order")
    return GRAPH_FRAME_ORDER[section]


def validate_graph_meta(frame: dict[str, Any], identity: dict[str, Any], meta: Any) -> None:
    if meta is not None or any(frame.get(field) != identity[key] for field, key in (
        ("v", "formatVersion"), ("library_id", "libraryId"), ("preparation_id", "id"),
        ("projection_version", "projectionVersion"), ("topology_generation", "topologyGeneration"),
        ("source_truth_version", "sourceTruthVersion"),
    )) or any(type(frame.get(key)) is not int or frame[key] < 0 for key in ("node_count", "edge_count", "document_count")):
        raise RuntimeError("Invalid graph metadata")


def validate_graph_terminal(
    frame: dict[str, Any], meta: Any, preparation_id: str, counts: dict[str, int]
) -> None:
    if meta is None or frame.get("preparation_id") != preparation_id or any(
        frame.get(key) != meta[key] for key in ("node_count", "edge_count", "document_count")
    ) or meta["node_count"] != counts["documents"] + counts["entities"] or meta["edge_count"] != counts["relations"] + counts["documentLinks"] or meta["document_count"] != counts["documents"]:
        raise RuntimeError("Invalid graph terminal counts")


def collect_graph_counts(
    response: Any, preparation_id: str, identity: dict[str, Any]
) -> dict[str, int]:
    """Consume the NDJSON result stream and prove the terminal counts."""
    counts = {"documents": 0, "entities": 0, "relations": 0, "documentLinks": 0}
    previous = -1
    meta = None
    ended = False
    for line in response.iter_lines():
        if not line.strip():
            raise RuntimeError("Empty graph frame")
        frame = json.loads(line)
        if not isinstance(frame, dict):
            raise RuntimeError("Invalid graph frame")
        section = frame.get("s")
        previous = graph_frame_position(section, previous, ended)
        if section == "meta":
            validate_graph_meta(frame, identity, meta)
            meta = frame
        elif section in GRAPH_FRAME_SECTIONS:
            if not isinstance(frame.get("d"), list):
                raise RuntimeError("Invalid graph rows")
            counts[GRAPH_FRAME_SECTIONS[section]] += len(frame["d"])
        elif section == "end":
            validate_graph_terminal(frame, meta, preparation_id, counts)
            ended = True
    if not ended:
        raise RuntimeError("Graph terminal frame missing")
    return counts


def fetch_topology_counts(client: BenchmarkClient, library_id: str) -> dict[str, int]:
    base = f"{client.base_url}/knowledge/libraries/{library_id}/graph/preparations"
    response = client.http.post(base, timeout=120, allow_redirects=False)
    client._require_2xx(response)
    preparation = response.json()
    identity = graph_preparation_identity(preparation, library_id)
    preparation_id = identity["id"]
    wait_for_graph_preparation(client, base, preparation, identity)
    response = client.http.get(
        f"{base}/{preparation_id}/result",
        headers={"Accept": "application/x-ndjson"},
        timeout=120,
        allow_redirects=False,
        stream=True,
    )
    try:
        client._require_2xx(response)
        return collect_graph_counts(response, preparation_id, identity)
    finally:
        response.close()


def pipeline_is_idle(point: dict[str, Any]) -> bool:
    """No work queued and nothing running: ingestion has nothing left to do."""
    return point["queueDepth"] == 0 and point["runningAttempts"] == 0


def pipeline_made_progress(point: dict[str, Any], previous: dict[str, Any] | None) -> bool:
    """Did anything move between two polls?

    Progress is either a document becoming readable or the queue getting
    shorter. It is what extends the deadline, so a slow-but-moving ingest is
    waited out while a wedged one still times out. Written inline this was the
    only rule in the wait loop nothing could reach.
    """
    if previous is None:
        return False
    return (
        point["readableDocumentCount"] > previous["readableDocumentCount"]
        or point["queueDepth"] < previous["queueDepth"]
    )


def wait_for_library_state(
    client: BenchmarkClient,
    library_id: str,
    minimum_readable_count: int,
    poll_interval_seconds: float,
    wait_timeout_seconds: float,
) -> tuple[list[dict[str, Any]], float | None, float | None]:
    timeline: list[dict[str, Any]] = []
    started = time.monotonic()
    readable_elapsed: float | None = None
    deadline_elapsed = wait_timeout_seconds
    previous_point: dict[str, Any] | None = None

    while True:
        point = snapshot_library_state(client, library_id, started)
        timeline.append(point)

        if readable_elapsed is None and point["readableDocumentCount"] >= minimum_readable_count:
            readable_elapsed = point["elapsedSeconds"]

        if pipeline_is_idle(point):
            quiet_elapsed = (
                point["elapsedSeconds"]
                if point["readableDocumentCount"] >= minimum_readable_count
                else None
            )
            return timeline, readable_elapsed, quiet_elapsed

        if pipeline_made_progress(point, previous_point):
            deadline_elapsed = point["elapsedSeconds"] + wait_timeout_seconds

        if point["elapsedSeconds"] >= deadline_elapsed:
            return timeline, readable_elapsed, None

        previous_point = point
        time.sleep(poll_interval_seconds)


def create_query_session(client: BenchmarkClient, library_id: str) -> str:
    session = client.post_json(
        f"/query/libraries/{library_id}/sessions",
        {
            "title": f"Benchmark {utc_now_iso()}",
        },
    )
    return canonical_uuid(require_object(session, "session").get("id"), "session.id")


def stable_key(value: str | None) -> str:
    return normalize_match_text(Path(value).stem if value else "")


def document_stable_keys(document: dict[str, Any]) -> list[str]:
    candidates = [
        document.get("fileName"),
        document.get("externalKey"),
    ]
    keys: list[str] = []
    for value in candidates:
        if not value:
            continue
        text = str(value)
        for candidate in (text, Path(text).name, Path(text).stem):
            key = stable_key(candidate)
            if key and key not in keys:
                keys.append(key)
    return keys


def primary_document_stable_key(document: dict[str, Any]) -> str | None:
    keys = document_stable_keys(document)
    return keys[0] if keys else None


@dataclass(frozen=True)
class VerifiedCorpusDocument:
    document_id: str
    revision_id: str
    file_name: str


class VerifiedCatalog:
    def __init__(
        self,
        documents: Sequence[VerifiedCorpusDocument],
        *,
        ambiguous_name_keys: Sequence[str] = (),
    ) -> None:
        self.by_id = {document.document_id: document for document in documents}
        self.by_revision = {document.revision_id: document for document in documents}
        name_counts = Counter(stable_key(document.file_name) for document in documents)
        self.ambiguous_name_keys = frozenset(ambiguous_name_keys).union(
            key for key, count in name_counts.items() if count > 1
        )


@dataclass(frozen=True)
class VerifiedCorpus:
    document_bytes: dict[Path, bytes]
    catalog: VerifiedCatalog


def validate_full_document_names(names: Iterable[str]) -> None:
    seen: set[str] = set()
    for name in names:
        key = normalize_match_text(Path(name).name)
        if key in seen:
            raise ValueError(f"benchmark normalized filename is ambiguous: {name}")
        seen.add(key)


def _expected_documents_by_name(document_paths: list[Path]) -> dict[str, Path]:
    expected_by_name: dict[str, Path] = {}
    for path in document_paths:
        if path.name in expected_by_name:
            raise ValueError(f"benchmark fixture filename is ambiguous: {path.name}")
        expected_by_name[path.name] = path
    validate_full_document_names(expected_by_name)
    return expected_by_name


def _next_corpus_page_path(
    page: Mapping[str, Any],
    base: str,
    remaining: int,
    has_items: bool,
    cursors: set[str],
) -> str | None:
    if "nextCursor" not in page:
        if remaining:
            raise ValueError("incomplete benchmark document list")
        return None
    cursor = page["nextCursor"]
    if (
        not has_items or not remaining or not isinstance(cursor, str)
        or not re.fullmatch(r"[A-Za-z0-9_-]+", cursor) or cursor in cursors
    ):
        raise ValueError("invalid or repeated benchmark document cursor")
    cursors.add(cursor)
    return f"{base}&cursor={cursor}"


def _validate_corpus_page(
    page: Mapping[str, Any], expected_count: int, snapshot: Any, remaining: int, limit: int
) -> tuple[Any, list[Any]]:
    if page.get("scopePending") is not False:
        raise ValueError("benchmark document list is not ready")
    if require_integer(page.get("totalCount"), "totalCount") != expected_count:
        raise ValueError(f"benchmark document count differs from {expected_count}")
    if snapshot is None:
        snapshot = page.get("snapshotAt")
        require_datetime(snapshot, "document list snapshotAt")
    elif page.get("snapshotAt") != snapshot:
        raise ValueError("benchmark document list snapshotAt changed")
    items = page.get("items")
    if not isinstance(items, list) or len(items) > min(remaining, limit):
        raise ValueError("invalid benchmark document page")
    return snapshot, items


def _corpus_rows(
    client: BenchmarkClient, library_id: str, expected_count: int
) -> Iterator[Mapping[str, Any]]:
    limit = 100
    base = f"/content/libraries/{library_id}/documents?limit={limit}"
    path: str | None = base
    snapshot = None
    cursors: set[str] = set()
    remaining = expected_count
    while path is not None:
        page = require_object(client.get_json(path), "document list")
        snapshot, items = _validate_corpus_page(page, expected_count, snapshot, remaining, limit)
        remaining -= len(items)
        path = _next_corpus_page_path(page, base, remaining, bool(items), cursors)
        for item in items:
            yield require_object(item, "document list item")
        if not remaining:
            return


def _index_corpus_row(
    row: Mapping[str, Any],
    expected_by_name: Mapping[str, Path],
    *,
    workspace_id: str,
    library_id: str,
    ids_by_name: dict[str, tuple[str, str]],
    seen_ids: set[str],
    revisions: set[str],
) -> None:
    if row.get("workspaceId") != workspace_id or row.get("libraryId") != library_id:
        raise ValueError("benchmark document belongs to a different workspace or library")
    if row.get("documentState") != "active" or row.get("status") != "ready":
        raise ValueError("benchmark library contains an inactive or unready document")
    name = row.get("fileName")
    if not isinstance(name, str) or name not in expected_by_name or name in ids_by_name:
        raise ValueError("unexpected or duplicate benchmark filename")
    document_id = canonical_uuid(row.get("id"), "document.id")
    revision = canonical_uuid(row.get("readableRevisionId"), "readableRevisionId")
    if document_id in seen_ids or revision in revisions:
        raise ValueError("duplicate benchmark document or revision")
    ids_by_name[name] = document_id, revision
    seen_ids.add(document_id)
    revisions.add(revision)


def verify_server_corpus_bytes(
    client: BenchmarkClient,
    expected_by_name: Mapping[str, Path],
    *,
    workspace_id: str,
    library_id: str,
) -> VerifiedCorpus:
    """Prove that a benchmark library contains exactly the expected primary sources."""
    validate_full_document_names(expected_by_name)
    ids_by_name: dict[str, tuple[str, str]] = {}
    seen_ids: set[str] = set()
    revisions: set[str] = set()
    for row in _corpus_rows(client, library_id, len(expected_by_name)):
        _index_corpus_row(
            row,
            expected_by_name,
            workspace_id=workspace_id,
            library_id=library_id,
            ids_by_name=ids_by_name,
            seen_ids=seen_ids,
            revisions=revisions,
        )

    verified = {}
    catalog = []
    for name, path in expected_by_name.items():
        document_id, revision = ids_by_name[name]
        data = client.get_bytes(f"/content/documents/{document_id}/source?revisionId={revision}")
        if data != path.read_bytes():
            raise RuntimeError(f"benchmark source bytes differ from fixture: {name}")
        verified[path] = data
        catalog.append(VerifiedCorpusDocument(document_id, revision, name))
    return VerifiedCorpus(document_bytes=verified, catalog=VerifiedCatalog(catalog))


def compact_verified_catalog(
    catalog: VerifiedCatalog | None,
    references: Sequence[Mapping[str, Any]],
) -> list[dict[str, Any]] | None:
    if catalog is None:
        return None
    validate_full_document_names(document.file_name for document in catalog.by_id.values())
    referenced = dict.fromkeys(reference.get("documentId") for reference in references)
    return [
        {
            "documentId": document.document_id,
            "revisionId": document.revision_id,
            "fileName": document.file_name,
            "ambiguousFileName": stable_key(document.file_name) in catalog.ambiguous_name_keys,
        }
        for identity in referenced
        if (document := catalog.by_id.get(identity)) is not None
    ]


def parse_verified_catalog(
    record: Any,
    references: Sequence[Mapping[str, Any]],
) -> VerifiedCatalog | None:
    if record is None:
        return None
    catalog = parse_catalog_documents(record)
    if compact_verified_catalog(catalog, references) != record:
        raise ValueError("rawEvaluationEvidence verified chunk identity differs from the canonical projection")
    return catalog


def parse_catalog_documents(record: Any) -> VerifiedCatalog:
    if not isinstance(record, list):
        raise ValueError("verified chunk identities are malformed")
    documents = []
    ambiguous_keys = []
    seen_documents, seen_revisions, seen_names = set(), set(), set()
    label = "verified chunk identity"
    for item in record:
        if not isinstance(item, dict) or set(item) != {
            "documentId", "revisionId", "fileName", "ambiguousFileName",
        }:
            raise ValueError(f"{label} is malformed")
        document_id = canonical_uuid(item["documentId"], label)
        revision_id = canonical_uuid(item["revisionId"], label)
        file_name = _ordinary_text(item["fileName"], label)
        if not isinstance(item["ambiguousFileName"], bool):
            raise ValueError(f"{label} is malformed")
        if document_id in seen_documents or revision_id in seen_revisions or file_name in seen_names:
            raise ValueError(f"{label} is ambiguous")
        seen_documents.add(document_id)
        seen_revisions.add(revision_id)
        seen_names.add(file_name)
        if item["ambiguousFileName"]:
            ambiguous_keys.append(stable_key(file_name))
        documents.append(VerifiedCorpusDocument(document_id, revision_id, file_name))
    catalog = VerifiedCatalog(documents, ambiguous_name_keys=ambiguous_keys)
    validate_full_document_names(document.file_name for document in documents)
    if any(
        not item["ambiguousFileName"] and stable_key(item["fileName"]) in catalog.ambiguous_name_keys
        for item in record
    ):
        raise ValueError(f"{label} has inconsistent name ambiguity")
    return catalog


def relevant_document_matchers(values: Sequence[str]) -> tuple[set[str], set[str]]:
    identities: set[str] = set()
    keys: set[str] = set()
    for value in values:
        normalized = normalize_match_text(value)
        if not normalized:
            continue
        try:
            identities.add(str(UUID(normalized)))
        except ValueError:
            key = normalize_match_text(Path(value).name)
            if key:
                keys.add(key)
    return identities, keys


def document_matches(
    identity: str | None,
    file_name: str | None,
    matchers: tuple[set[str], set[str]],
    ambiguous_keys: set[str] | frozenset[str],
    ambiguous_names: set[str] | frozenset[str],
) -> bool:
    identities, names = matchers
    if identity in identities:
        return True
    if not file_name:
        return False
    name = normalize_match_text(Path(file_name).name)
    stem = stable_key(file_name)
    return (name in names and name not in ambiguous_names and bool(Path(name).suffix)) or (
        stem in names and not Path(stem).suffix and stem not in ambiguous_keys
    )


def search_document_identities(
    summaries: Sequence[Mapping[str, Any]], catalog: VerifiedCatalog | None,
) -> tuple[list[tuple[str | None, str | None]], set[str], set[str]]:
    ambiguous = set(catalog.ambiguous_name_keys) if catalog else set()
    documents = []
    for hit in summaries:
        identity = hit["documentId"]
        verified = catalog.by_id.get(identity) if catalog else None
        name = verified.file_name if verified else hit.get("fileName") or hit.get("title")
        documents.append((identity, name))
    owners_by_stem: dict[str, set[str]] = {}
    owners_by_name: dict[str, set[str]] = {}
    catalog_documents = (
        [(document.document_id, document.file_name) for document in catalog.by_id.values()]
        if catalog else []
    )
    for identity, name in [*catalog_documents, *documents]:
        if name:
            owners_by_stem.setdefault(stable_key(name), set()).add(identity)
            owners_by_name.setdefault(normalize_match_text(Path(name).name), set()).add(identity)
    ambiguous.update(key for key, owners in owners_by_stem.items() if len(owners) > 1)
    ambiguous_names = {key for key, owners in owners_by_name.items() if len(owners) > 1}
    return documents, ambiguous, ambiguous_names


def register_chunk_owner(
    owners: dict[str, tuple[str | None, str | None]],
    chunk_id: str,
    document_id: str | None,
    revision_id: str | None,
) -> None:
    owner = (document_id, revision_id)
    if owners.setdefault(chunk_id, owner) != owner:
        raise ValueError("conflicting document revisions for the same chunk")


def count_relevant_chunk_references(
    references: Sequence[Mapping[str, Any]],
    relevant_documents: Sequence[str],
    *,
    search_summaries: Sequence[Mapping[str, Any]] = (),
    verified_catalog: VerifiedCatalog | None = None,
) -> int:
    """Attribute chunks to named documents, without claiming semantic support."""
    search_documents, ambiguous, ambiguous_names = search_document_identities(search_summaries, verified_catalog)
    names_by_id = dict(search_documents)
    matchers = relevant_document_matchers(relevant_documents)
    # Check ownership before filtering: a stale duplicate must not disappear
    # behind a valid reference to the same chunk.
    owners: dict[str, tuple[str | None, str | None]] = {}
    for reference in references:
        register_chunk_owner(
            owners, canonical_uuid(reference.get("chunkId"), "chunk reference"),
            reference.get("documentId"), reference.get("revisionId"),
        )
    count = 0
    for identity, revision in owners.values():
        if verified_catalog is not None:
            document = verified_catalog.by_id.get(identity)
            if document is None or revision != document.revision_id:
                continue
            name = document.file_name
        else:
            name = names_by_id.get(identity)
        if not relevant_documents or document_matches(identity, name, matchers, ambiguous, ambiguous_names):
            count += 1
    return count


def compute_rank_metrics(
    ranked_ids: list[str],
    relevant_ids: set[str],
    cutoffs: tuple[int, ...] = RANK_METRIC_CUTOFFS,
) -> dict[str, Any] | None:
    relevant = {item for item in relevant_ids if item}
    if not relevant:
        return None
    ranked = [item for item in ranked_ids if item]
    return compute_match_rank_metrics([item in relevant for item in ranked], len(relevant), cutoffs)


def compute_match_rank_metrics(
    matches: Sequence[bool], relevant_count: int,
    cutoffs: tuple[int, ...] = RANK_METRIC_CUTOFFS,
) -> dict[str, Any] | None:
    if not relevant_count:
        return None
    first_rank = next(
        (index + 1 for index, matched in enumerate(matches) if matched),
        None,
    )
    metrics: dict[str, Any] = {
        "rankedCount": len(matches),
        "relevantCount": relevant_count,
        "firstRelevantRank": first_rank,
        "mrr": round(1.0 / first_rank, 6) if first_rank else 0.0,
    }
    for cutoff in cutoffs:
        metrics[f"hit@{cutoff}"] = any(matches[:cutoff])
    return metrics


def compute_marker_rank_metrics(
    ranked_texts: list[str],
    relevant_markers: list[str],
    cutoffs: tuple[int, ...] = RANK_METRIC_CUTOFFS,
) -> dict[str, Any] | None:
    markers = [normalize_match_text(marker) for marker in relevant_markers if marker.strip()]
    normalized_ranked = [normalize_match_text(item) for item in ranked_texts]
    return compute_match_rank_metrics(
        [any(marker in text for marker in markers) for text in normalized_ranked],
        len(markers),
        cutoffs,
    )


def canonical_hit_document(hit: dict[str, Any]) -> tuple[str, str | None, str]:
    """The document of one search hit, refusing snake_case wire aliases.

    An alias reaching the benchmark means the API changed shape underneath it,
    so the measurement would silently compare two different contracts.
    """
    if not isinstance(hit, dict):
        raise ValueError("search document hit must be an object")
    document = hit.get("document")
    if not isinstance(document, dict):
        raise ValueError("search hit requires canonical document")
    document_id = document.get("documentId")
    if "document_id" in document or not isinstance(document_id, str) or not document_id:
        raise ValueError("search document requires canonical documentId")
    if "file_name" in document or "external_key" in document:
        raise ValueError("search document contains a noncanonical wire alias")
    file_name = document.get("fileName")
    external_key = document.get("externalKey")
    if file_name is not None and not isinstance(file_name, str):
        raise ValueError("search document fileName is invalid")
    if not isinstance(external_key, str) or not external_key:
        raise ValueError("search document requires canonical externalKey")
    return document_id, file_name, external_key


def canonical_chunk_hit(chunk: Any) -> tuple[str, str]:
    """The identifier and content of one lexical chunk hit."""
    if not isinstance(chunk, dict):
        raise ValueError("search chunk hit must be an object")
    if any(alias in chunk for alias in ("chunk_id", "content_text", "normalized_text")):
        raise ValueError("search chunk contains a noncanonical wire alias")
    chunk_id = chunk.get("chunkId")
    content = chunk.get("contentText")
    normalized = chunk.get("normalizedText")
    if not isinstance(chunk_id, str) or not chunk_id:
        raise ValueError("search chunk requires canonical chunkId")
    if not isinstance(content, str) or not isinstance(normalized, str):
        raise ValueError("search chunk requires canonical contentText and normalizedText")
    return chunk_id, content


def canonical_vector_chunk_id(chunk: Any) -> str:
    """The identifier of one vector chunk hit."""
    if not isinstance(chunk, dict) or "chunk_id" in chunk:
        raise ValueError("vector chunk contains a noncanonical wire alias")
    chunk_id = chunk.get("chunkId")
    if not isinstance(chunk_id, str) or not chunk_id:
        raise ValueError("vector chunk requires canonical chunkId")
    return chunk_id


def hit_list(hit: dict[str, Any], field: str, message: str) -> list[Any]:
    """One list-valued field of a search hit."""
    values = hit.get(field)
    if not isinstance(values, list):
        raise ValueError(message)
    return values


def summarized_chunk_hits(
    hit: dict[str, Any], document_id: str
) -> tuple[list[dict[str, Any]], list[str]]:
    """The lexical chunk summaries of one hit, and the texts they carry."""
    summaries: list[dict[str, Any]] = []
    texts: list[str] = []
    for chunk in hit_list(hit, "chunkHits", "search hit requires canonical chunkHits"):
        chunk_id, content = canonical_chunk_hit(chunk)
        texts.append(content)
        summaries.append(
            {
                "chunkId": chunk_id,
                "documentId": document_id,
                "score": require_number(chunk.get("score"), "chunkHits.score"),
                "contentPreview": content[:600],
            }
        )
    return summaries, texts


def summarized_vector_chunk_hits(
    hit: dict[str, Any], document_id: str
) -> list[dict[str, Any]]:
    """The vector chunk summaries of one hit."""
    return [
        {
            "chunkId": canonical_vector_chunk_id(chunk),
            "documentId": document_id,
            "score": require_number(chunk.get("score"), "vectorChunkHits.score"),
        }
        for chunk in hit_list(
            hit, "vectorChunkHits", "search hit requires canonical vectorChunkHits"
        )
    ]


def summarize_search_hits(
    search_payload: dict[str, Any],
) -> tuple[list[dict[str, Any]], str, list[str]]:
    summaries: list[dict[str, Any]] = []
    chunk_texts: list[str] = []

    document_hits = search_payload.get("documentHits")
    if not isinstance(document_hits, list):
        raise ValueError("search response requires canonical documentHits")
    for hit in document_hits:
        document_id, file_name, external_key = canonical_hit_document(hit)
        document_key = primary_document_stable_key(hit["document"])
        chunk_summaries, texts = summarized_chunk_hits(hit, document_id)
        chunk_texts.extend(texts)
        summaries.append(
            {
                "documentId": document_id,
                "fileName": file_name,
                "title": file_name or external_key,
                "stableKey": document_key,
                "score": require_number(hit.get("score"), "documentHits.score"),
                "chunkHits": chunk_summaries,
                "vectorChunkHits": summarized_vector_chunk_hits(hit, document_id),
            }
        )

    return summaries, "\n".join(chunk_texts), list(chunk_texts)


def case_metadata(case: BenchmarkCase) -> dict[str, Any]:
    return {
        "caseId": case.case_id,
        "caseDefinitionSha256": case_definition_sha256(case),
        "question": case.question,
        "searchQuery": case.search_query,
        "relevantDocuments": case.relevant_documents,
        "relevantChunks": case.relevant_chunks,
        "minChunkReferenceCount": case.min_chunk_reference_count,
        "minPreparedSegmentReferenceCount": case.min_prepared_segment_reference_count,
        "minTechnicalFactReferenceCount": case.min_technical_fact_reference_count,
        "minEntityReferenceCount": case.min_entity_reference_count,
        "minRelationReferenceCount": case.min_relation_reference_count,
        "expectedEntityReferenceLabelsContains": case.expected_entity_reference_labels_contains,
        "expectedRelationReferenceTextContains": case.expected_relation_reference_text_contains,
        "allowedVerificationStates": case.allowed_verification_states,
    }


def cost_decimal(value: Any) -> Decimal:
    """Read a nonnegative decimal string without binary floating-point loss."""
    if not isinstance(value, str) or not value or len(value) > 100:
        raise ValueError("cost must be a decimal string")
    if not re.fullmatch(r"\d+(?:\.\d+)?", value, re.ASCII):
        raise ValueError("cost must use plain nonnegative decimal notation")
    try:
        amount = Decimal(value)
    except InvalidOperation as error:
        raise ValueError("invalid cost decimal") from error
    if not amount.is_finite() or amount < 0 or abs(amount.as_tuple().exponent) > 100:
        raise ValueError("cost must be finite, nonnegative and bounded")
    return amount


TOOL_BILLING_KINDS = {
    "search_documents": "knowledge_search",
    "read_document": "mcp_document_read",
}


def validate_cost_ownership(
    payload: dict[str, Any], execution_id: str, execution_kind: str = "query_execution"
) -> None:
    if (
        payload.get("owningExecutionKind") != execution_kind
        or payload.get("owningExecutionId") != execution_id
    ):
        raise ValueError("cost evidence belongs to another execution")


def validate_cost_scope(
    payload: dict[str, Any],
    execution: dict[str, Any] | None,
    execution_kind: str = "query_execution",
) -> None:
    """Historical query receipts predate both scope fields. Tool receipts never do."""
    scope = ("workspaceId", "libraryId")
    if execution_kind != "query_execution" or any(key in payload for key in scope):
        for key in scope:
            identity = cost_execution_id(payload.get(key))
            if execution is not None and identity != execution[key]:
                raise ValueError("cost evidence belongs to another scope")


def _validate_cost_amount(payload: dict[str, Any], unpriced: int) -> None:
    amount, currency = payload["totalCost"], payload["currencyCode"]
    coverage = payload.get("costCoverage")
    if coverage == "unknown":
        if amount is not None or currency is not None:
            raise ValueError("unknown cost must not report amount or currency")
        return
    amount = cost_decimal(amount)
    if not isinstance(currency, str) or not re.fullmatch(r"[A-Z]{3}", currency):
        raise ValueError("invalid cost currency")
    if not (
        (coverage == "complete" and unpriced == 0)
        or (coverage == "partial" and unpriced > 0 and amount > 0)
    ):
        raise ValueError("cost coverage contradicts evidence")


def validate_execution_cost(
    payload: Any,
    execution_id: str,
    *,
    execution_kind: str = "query_execution",
    execution: dict[str, Any] | None = None,
) -> dict[str, Any]:
    if not isinstance(execution_id, str) or not execution_id:
        raise ValueError("cost evidence requires an execution identity")
    if not isinstance(payload, dict):
        raise TypeError("cost evidence must be an object")
    validate_cost_ownership(payload, execution_id, execution_kind)
    validate_cost_scope(payload, execution, execution_kind)
    calls = payload.get("providerCallCount")
    unpriced = payload.get("unpricedProviderCallCount")
    if any(type(value) is not int or value < 0 for value in (calls, unpriced)):
        raise ValueError("invalid provider call counts")
    if calls == 0 and unpriced == 0:
        raise ValueError("cost row has no observed provider calls")
    if "totalCost" not in payload or "currencyCode" not in payload:
        raise ValueError("missing cost fields")
    _validate_cost_amount(payload, unpriced)
    return payload


MAX_COST_EXECUTIONS = 64
MAX_COST_DEPTH = 8
MAX_COST_REFERENCES = 256
FAILED_COST_STATES = ("failed", "canceled")
LOCAL_COST_RESPONSE_ERRORS = (requests.RequestException, ValueError, TypeError, KeyError)
COST_LINEAGE_LIMIT_MESSAGE = "unavailable or excessive cost lineage"


class ExcessiveCostLineage(ValueError):
    """A cost tree exceeded one of its hard traversal bounds."""


def cost_execution_id(value: Any) -> str:
    if not isinstance(value, str) or str(UUID(value)) != value:
        raise ValueError("invalid cost execution identity")
    return value


def cost_timestamp(value: Any) -> datetime:
    if not isinstance(value, str):
        raise ValueError("missing cost attribution timestamp")
    timestamp = datetime.fromisoformat(value.replace("Z", "+00:00"))
    if timestamp.tzinfo is None:
        raise ValueError("cost attribution timestamp requires timezone")
    return timestamp


def validate_cost_snapshot(
    snapshot: Any, execution_id: str, execution: dict[str, Any], detail: dict[str, Any]
) -> None:
    """The captured snapshot must belong to this execution and lie inside its lifetime."""
    start = cost_timestamp(execution["startedAt"])
    end = cost_timestamp(detail["runtimeSummary"]["completedAt"])
    if (
        not isinstance(snapshot, dict)
        or snapshot.get("executionId") != execution_id
        or snapshot.get("libraryId") != execution["libraryId"]
        or not start <= cost_timestamp(snapshot.get("capturedAt")) <= end
    ):
        raise ValueError("snapshot attribution is unavailable")


@dataclass(frozen=True)
class CostChild:
    query_id: str
    runtime_id: str
    tool_error: bool


@dataclass(frozen=True)
class CostEdge:
    child: CostChild
    parent: dict[str, Any]


def tool_billing_references(call: dict[str, Any]) -> list[tuple[str, str]]:
    """Return the typed billing references of one search or document-read call."""
    if call.get("replayedQueryExecutionId") is not None:
        raise ValueError("unexpected child execution")
    if call.get("childStartedBeforeError") is not None:
        raise ValueError("unexpected failure marker")
    expected_kind = TOOL_BILLING_KINDS[call["name"]]
    billing = call.get("billingExecutions")
    if not isinstance(billing, list) or len(billing) > 1:
        raise ValueError("missing or excessive tool billing references")
    references = []
    for reference in billing:
        if (
            not isinstance(reference, dict)
            or reference.get("owningExecutionKind") != expected_kind
            or "owningExecutionId" not in reference
        ):
            raise ValueError("invalid tool billing reference")
        references.append(
            (expected_kind, cost_execution_id(reference["owningExecutionId"]))
        )
    return references


def _grounded_answer_error_flag(call: dict[str, Any], previous: set[str]) -> bool | None:
    replay = call.get("replayedQueryExecutionId")
    started = call.get("childStartedBeforeError")
    if call["isError"]:
        if type(started) is not bool or replay is not None:
            raise ValueError("unknown admission of failed grounded answer")
        return True if started else None
    if started is not None:
        raise ValueError("unexpected failure marker")
    if replay is not None:
        if cost_execution_id(replay) not in previous:
            raise ValueError("unattributed child replay")
        return None
    return False


def _admit_child_call(
    call: Any, previous: set[str], errors: list[bool], tool_references: list[tuple[str, str]]
) -> None:
    if (
        not isinstance(call, dict)
        or not isinstance(call.get("name"), str)
        or type(call.get("isError")) is not bool
    ):
        raise ValueError("invalid tool call")
    if call["name"] in TOOL_BILLING_KINDS:
        tool_references.extend(tool_billing_references(call))
        return
    if call.get("billingExecutions") is not None:
        raise ValueError("unexpected tool billing references")
    if call["name"] != "grounded_answer":
        if call.get("replayedQueryExecutionId") is not None or call.get("childStartedBeforeError") is not None:
            raise ValueError("unexpected child execution")
        return
    flag = _grounded_answer_error_flag(call, previous)
    if flag is not None:
        errors.append(flag)


def child_call_admissions(
    calls: Any, previous: set[str]
) -> tuple[list[bool], list[tuple[str, str]]]:
    """Return child error flags and tool billing references in dispatch order."""
    if not isinstance(calls, list):
        raise ValueError("missing tool calls")
    errors: list[bool] = []
    tool_references: list[tuple[str, str]] = []
    for call in calls:
        _admit_child_call(call, previous, errors, tool_references)
    return errors, tool_references


def cost_snapshot_children(
    snapshot: dict[str, Any],
) -> tuple[list[CostChild], list[tuple[str, str]]]:
    """Pair query and runtime IDs in dispatch order, independently of answer evidence."""
    iterations = snapshot.get("iterations")
    if (
        not isinstance(iterations, list)
        or type(snapshot.get("totalIterations")) is not int
        or snapshot["totalIterations"] != len(iterations)
    ):
        raise ValueError("incomplete snapshot iterations")
    if len(iterations) > MAX_COST_REFERENCES:
        raise ExcessiveCostLineage("excessive snapshot iterations")
    children: list[CostChild] = []
    tool_references: list[tuple[str, str]] = []
    for number, iteration in enumerate(iterations, 1):
        if (
            not isinstance(iteration, dict)
            or type(iteration.get("iteration")) is not int
            or iteration["iteration"] != number
        ):
            raise ValueError("invalid snapshot iteration")
        references = iteration.get("childQueryExecutionIds")
        runtimes = iteration.get("childRuntimeExecutionIds")
        if (
            not isinstance(references, list)
            or not isinstance(runtimes, list)
            or len(references) != len(runtimes)
        ):
            raise ValueError("invalid typed child references")
        if len(children) + len(references) > MAX_COST_REFERENCES:
            raise ExcessiveCostLineage(COST_LINEAGE_LIMIT_MESSAGE)
        errors, iteration_tools = child_call_admissions(
            iteration.get("responseToolCalls"),
            {child.query_id for child in children if not child.tool_error},
        )
        if (
            len(children)
            + len(references)
            + len(tool_references)
            + len(iteration_tools)
            > MAX_COST_REFERENCES
        ):
            raise ExcessiveCostLineage(COST_LINEAGE_LIMIT_MESSAGE)
        children.extend(
            CostChild(cost_execution_id(child), cost_execution_id(runtime), error)
            for child, runtime, error in zip(references, runtimes, errors, strict=True)
        )
        tool_references.extend(iteration_tools)
    return children, tool_references


def validate_failed_execution(detail: dict[str, Any]) -> None:
    """A terminal failure may have an authenticated request but no answer."""
    execution = detail["execution"]
    verify_canonical_turn_names({}, execution)
    identity, _, question = verify_execution_identity(
        detail,
        execution,
        expected_question=None,
        expected_library_id=None,
        expected_workspace_id=None,
    )
    verify_request_turn(detail, execution, identity, question, expected_question=None)
    verify_runtime_summary(detail, execution)
    verify_runtime_stages(detail)
    if execution["responseTurnId"] is not None:
        raise ValueError("missing persisted response turn")


def validate_cost_detail(detail: Any, execution_id: str) -> dict[str, Any]:
    execution = detail.get("execution") if isinstance(detail, dict) else None
    if not isinstance(execution, dict):
        raise ValueError("missing cost execution detail")
    state = execution.get("lifecycleState")
    failed = state in FAILED_COST_STATES
    if (
        execution.get("id") != execution_id
        or not (failed or state in ("completed", "recovered"))
        or state != detail["runtimeSummary"]["lifecycleState"]
    ):
        raise ValueError("cost component is not the terminal execution")
    if failed and detail["responseTurn"] is None:
        validate_failed_execution(detail)
    else:
        canonical_turn_payload(detail)
        if detail["responseTurn"]["id"] != execution["responseTurnId"]:
            raise ValueError("replayed response turn has ambiguous incurred cost")
    # Cache replay responses point at the historical source execution. They do
    # not establish a newly incurred call and must not re-bill that source.
    if detail["requestTurn"]["id"] != execution["requestTurnId"]:
        raise ValueError("replayed execution has ambiguous incurred cost")
    return execution


def cost_component_lineage(
    detail: dict[str, Any], snapshot: Any
) -> tuple[list[CostChild], list[tuple[str, str]]]:
    """Accept only typed snapshot edges, never IDs in messages or tool results."""
    execution = detail["execution"]
    if execution["lifecycleState"] in FAILED_COST_STATES and snapshot is None:
        return [], []
    validate_cost_snapshot(snapshot, execution["id"], execution, detail)
    return cost_snapshot_children(snapshot)


def validate_tool_billings(
    component: dict[str, Any],
    execution: dict[str, Any],
    references: list[tuple[str, str]],
) -> dict[str, dict[str, Any]]:
    """Each tool receipt must answer exactly the references in this snapshot."""
    entries = component.get("toolBillings")
    if entries is None:
        entries = []
    if not isinstance(entries, list):
        raise ValueError("invalid tool billing components")
    expected = set(references)
    validated: dict[str, dict[str, Any]] = {}
    for entry in entries:
        if not isinstance(entry, dict):
            raise ValueError("invalid tool billing component")
        billing = entry.get("billing")
        if not isinstance(billing, dict):
            raise ValueError("invalid tool billing component")
        kind = billing.get("owningExecutionKind")
        tool_id = cost_execution_id(billing.get("owningExecutionId"))
        key = f"{kind}:{tool_id}"
        if (kind, tool_id) not in expected:
            raise ValueError("unreferenced tool billing component")
        validate_execution_cost(billing, tool_id, execution_kind=kind, execution=execution)
        if key in validated:
            raise ValueError("duplicate tool billing component")
        validated[key] = {"billing": billing}
    if len(validated) != len(expected):
        raise ValueError("missing tool billing component")
    return validated


def collect_tool_components(
    indexed: dict[str, Any], tool_references: dict[str, list[tuple[str, str]]]
) -> dict[str, dict[str, Any]]:
    """Index tool receipts once and reject conflicting shared copies."""
    tools: dict[str, dict[str, Any]] = {}
    for execution_id, component in indexed.items():
        execution = component["executionDetail"]["execution"]
        for key, tool in validate_tool_billings(
            component, execution, tool_references[execution_id]
        ).items():
            if key in tools and not same_json_evidence(tools[key], tool):
                raise ValueError("conflicting tool billing component")
            tools[key] = tool
    return tools


def index_cost_components(
    components: list[Any],
) -> tuple[
    dict[str, Any], dict[str, list[CostChild]], dict[str, list[tuple[str, str]]]
]:
    """Index native components by identity and their typed child edges."""
    indexed: dict[str, Any] = {}
    edges: dict[str, list[CostChild]] = {}
    tool_references: dict[str, list[tuple[str, str]]] = {}
    for component in components:
        child_id = cost_execution_id(component["billing"]["owningExecutionId"])
        if child_id in indexed:
            raise ValueError("duplicate native component")
        indexed[child_id] = component
        detail = component["executionDetail"]
        execution = validate_cost_detail(detail, child_id)
        validate_execution_cost(component["billing"], child_id, execution=execution)
        children, references = cost_component_lineage(detail, component["llmContext"])
        edges[child_id] = children
        tool_references[child_id] = references
    return indexed, edges, tool_references


def validate_cost_child(
    child: CostChild, parent: dict[str, Any], child_detail: dict[str, Any]
) -> None:
    """A typed child edge must resolve and fall inside this turn's attested window."""
    execution = child_detail["execution"]
    if any(execution[key] != parent["execution"][key] for key in ("workspaceId", "libraryId")):
        raise ValueError("cross-scope cost component")
    if execution["runtimeExecutionId"] != child.runtime_id:
        raise ValueError("child runtime does not match the query execution")
    if not child.tool_error and execution["lifecycleState"] in FAILED_COST_STATES:
        raise ValueError("successful tool references a failed execution")
    if not (
        cost_timestamp(parent["execution"]["startedAt"])
        <= cost_timestamp(execution["startedAt"])
        <= cost_timestamp(child_detail["runtimeSummary"]["completedAt"])
        <= cost_timestamp(parent["runtimeSummary"]["completedAt"])
    ):
        raise ValueError("historical child is not attributable to this turn")


def walk_cost_lineage(
    execution_id: str,
    indexed: dict[str, Any],
    edges: dict[str, list[CostChild]],
    tool_references: dict[str, list[tuple[str, str]]],
) -> set[str]:
    """Walk every typed edge and return the components the tree actually reaches."""
    root = indexed[execution_id]["executionDetail"]["execution"]
    if root["lifecycleState"] != "completed":
        raise ValueError("cost root is not the completed turn")
    visited: set[str] = set()
    references = 0

    def visit(current: str, ancestors: set[str]) -> None:
        nonlocal references
        if current in ancestors or len(ancestors) > MAX_COST_DEPTH:
            raise ValueError("cyclic or excessive cost lineage depth")
        parent = indexed[current]["executionDetail"]
        # Check every path, including repeated edges, so a diamond cannot hide
        # an excessive depth or a back edge behind a previously visited node.
        visited.add(current)
        references += len(tool_references[current]) + len(edges[current])
        if references > MAX_COST_REFERENCES:
            raise ValueError(COST_LINEAGE_LIMIT_MESSAGE)
        if tool_references[current] and len(ancestors) == MAX_COST_DEPTH:
            raise ValueError("cyclic or excessive cost lineage depth")
        for child in edges[current]:
            if child.query_id not in indexed:
                raise ValueError("missing descendant cost component")
            validate_cost_child(child, parent, indexed[child.query_id]["executionDetail"])
            visit(child.query_id, ancestors | {current})

    visit(execution_id, set())
    return visited


def validate_cost_observation(
    evidence: Any, execution_id: str
) -> dict[str, dict[str, Any]]:
    """Recompute lineage closure from native components, not a saved total."""
    cost_execution_id(execution_id)
    if (
        not isinstance(evidence, dict)
        or evidence.get("rootExecutionId") != execution_id
    ):
        raise ValueError("unsupported cost observation")
    components = evidence.get("components")
    if (
        not isinstance(components, list)
        or not 0 < len(components) <= MAX_COST_EXECUTIONS
    ):
        raise ValueError("missing or excessive cost components")
    indexed, edges, tool_references = index_cost_components(components)
    if execution_id not in indexed:
        raise ValueError("missing root component")
    tools = collect_tool_components(indexed, tool_references)
    if len(indexed) + len(tools) > MAX_COST_EXECUTIONS:
        raise ValueError("missing or excessive cost components")
    visited = walk_cost_lineage(execution_id, indexed, edges, tool_references)
    if visited != indexed.keys():
        raise ValueError("unreferenced native cost component")
    return {**indexed, **tools}


def fetch_cost_snapshot(
    client: BenchmarkClient, current: str, *, failed_child: bool
) -> dict[str, Any] | None:
    try:
        snapshot = client.get_json(f"/query/executions/{current}/llm-context")
    except requests.HTTPError as error:
        # Retrieval can fail after billing but before the first transcript.
        if failed_child and error.response is not None and error.response.status_code == 404:
            return None
        raise
    if not isinstance(snapshot, dict):
        raise ValueError("invalid cost snapshot")
    return snapshot


def fetch_query_component(
    client: BenchmarkClient, current: str, components: list[dict[str, Any]],
    *, detail: Any, parent: dict[str, Any] | None,
) -> dict[str, Any]:
    """Keep receipts on transport failure, but never follow a contradictory detail."""
    billing = validate_execution_cost(
        client.get_json(f"{BILLING_EXECUTIONS}query_execution/{current}"), current,
        execution=parent["execution"] if parent else None,
    )
    if detail is None:
        try:
            detail = client.get_json(f"/query/executions/{current}")
        except LOCAL_COST_RESPONSE_ERRORS:
            components.append({"billing": billing})
            raise
    execution = validate_cost_detail(detail, current)
    validate_cost_scope(billing, execution)
    return {"billing": billing, "executionDetail": detail}


def _load_query_cost_component(
    client: BenchmarkClient,
    current: str,
    edge: CostEdge | None,
    execution_detail: Any,
    components: list[dict[str, Any]],
    query_cache: dict[str, dict[str, Any] | None],
    tool_cache: dict[tuple[str, str], dict[str, Any] | None],
) -> dict[str, Any] | None:
    if current not in query_cache:
        if len(query_cache) + len(tool_cache) >= MAX_COST_EXECUTIONS:
            raise ExcessiveCostLineage("excessive cost components")
        try:
            query_cache[current] = fetch_query_component(
                client,
                current,
                components,
                detail=execution_detail if edge is None else None,
                parent=edge.parent if edge else None,
            )
        except LOCAL_COST_RESPONSE_ERRORS:
            query_cache[current] = None
            raise
    return query_cache[current]


def _attach_tool_billings(
    client: BenchmarkClient,
    component: dict[str, Any],
    tool_references: list[tuple[str, str]],
    query_cache: dict[str, dict[str, Any] | None],
    tool_cache: dict[tuple[str, str], dict[str, Any] | None],
    failure: str | None,
) -> str | None:
    for key in dict.fromkeys(tool_references):
        kind, tool_id = key
        if key not in tool_cache:
            if len(query_cache) + len(tool_cache) >= MAX_COST_EXECUTIONS:
                raise ValueError("excessive cost components")
            try:
                tool_cache[key] = validate_execution_cost(
                    client.get_json(f"{BILLING_EXECUTIONS}{kind}/{tool_id}"),
                    tool_id,
                    execution_kind=kind,
                    execution=component["executionDetail"]["execution"],
                )
            except LOCAL_COST_RESPONSE_ERRORS as error:
                # Do not retry a failed lookup or hide the remaining receipts.
                tool_cache[key] = None
                failure = failure or type(error).__name__
        if tool_cache[key] is not None:
            component.setdefault("toolBillings", []).append({"billing": tool_cache[key]})
    return failure


def _expand_cost_edge(
    client: BenchmarkClient,
    depth: int,
    edge: CostEdge | None,
    execution_id: str,
    execution_detail: Any,
    components: list[dict[str, Any]],
    query_cache: dict[str, dict[str, Any] | None],
    tool_cache: dict[tuple[str, str], dict[str, Any] | None],
    expanded: set[str],
) -> tuple[dict[str, Any], dict[str, Any], list[CostChild], list[tuple[str, str]]] | None:
    current = edge.child.query_id if edge else execution_id
    if depth > MAX_COST_DEPTH:
        raise ValueError("excessive cost lineage depth")
    component = _load_query_cost_component(
        client, current, edge, execution_detail, components, query_cache, tool_cache
    )
    if component is None:
        return None
    detail = component["executionDetail"]
    # Cache the GETs, not the verdict: another edge can bind the same child.
    if edge is not None:
        validate_cost_child(edge.child, edge.parent, detail)
    if current in expanded:
        return None
    expanded.add(current)
    components.append(component)
    failed = detail["execution"]["lifecycleState"] in FAILED_COST_STATES
    snapshot = fetch_cost_snapshot(client, current, failed_child=edge is not None and failed)
    children, tool_references = cost_component_lineage(detail, snapshot)
    component["llmContext"] = snapshot
    return component, detail, children, tool_references


def _validate_cost_step_limits(
    depth: int, references: int, tool_references: Sequence[Any]
) -> None:
    if references > MAX_COST_REFERENCES:
        raise ValueError("excessive cost lineage references")
    if tool_references and depth + 1 > MAX_COST_DEPTH:
        raise ValueError("excessive cost lineage depth")


def _traverse_execution_cost(
    client: BenchmarkClient,
    execution_id: str,
    execution_detail: Any,
    components: list[dict[str, Any]],
    evidence: dict[str, Any],
) -> str | None:
    cost_execution_id(execution_id)
    pending: list[tuple[int, CostEdge | None]] = [(0, None)]
    query_cache: dict[str, dict[str, Any] | None] = {}
    expanded: set[str] = set()
    tool_cache: dict[tuple[str, str], dict[str, Any] | None] = {}
    references = 0
    failure = None
    while pending:
        depth, edge = pending.pop()
        try:
            step = _expand_cost_edge(
                client, depth, edge, execution_id, execution_detail,
                components, query_cache, tool_cache, expanded,
            )
        except ExcessiveCostLineage:
            raise
        except LOCAL_COST_RESPONSE_ERRORS as error:
            failure = failure or type(error).__name__
            continue
        if step is None:
            continue
        component, detail, children, tool_references = step
        references += len(children) + len(tool_references)
        _validate_cost_step_limits(depth, references, tool_references)
        failure = _attach_tool_billings(
            client, component, tool_references, query_cache, tool_cache, failure
        )
        pending.extend((depth + 1, CostEdge(child, detail)) for child in children)
    if failure is None:
        validate_cost_observation(evidence, execution_id)
    return failure


def fetch_execution_cost(
    client: BenchmarkClient, execution_id: str, *, execution_detail: Any = None
) -> dict[str, Any]:
    components: list[dict[str, Any]] = []
    evidence = {"rootExecutionId": execution_id, "components": components}
    try:
        failure = _traverse_execution_cost(client, execution_id, execution_detail, components, evidence)
    except OrdinaryAttestationError:
        raise
    except Exception as error:  # noqa: BLE001 - cost observability must not discard the answer
        failure = type(error).__name__
    if failure is not None:
        # Exception messages can contain authenticated URLs; record only the type.
        return {
            "status": "unavailable",
            "evidence": evidence if components else None,
            "error": failure,
        }
    return {"status": "measured", "evidence": evidence, "error": None}


COST_STATUSES = ("complete", "partial", "unknown", "unavailable", "not_measured")


def is_http_turn(turn: dict[str, Any]) -> bool:
    return (
        "querySessionId" in turn
        or turn.get("surface") == "http_query_session"
        or turn.get("invocationPolicy") == "durable_same_conversation"
    )


def same_query_turn(left: Mapping[str, Any], right: Mapping[str, Any]) -> bool:
    return all(
        same_json_evidence(left.get(key), right.get(key))
        for key in ("execution", "requestTurn", "responseTurn")
    )


def http_turn_in_session(
    turn: dict[str, Any], session_id: str | None, *, cost_detail: dict[str, Any] | None = None,
) -> bool:
    """The POST identifies the turn even when the subsequent detail read failed."""
    raw = turn["rawEvaluationEvidence"]
    posted = raw["turnPayload"]
    detail = raw["executionDetail"]
    return (
        isinstance(session_id, str)
        and turn.get("querySessionId") == session_id
        and posted["execution"]["conversationId"] == session_id
        and posted["execution"]["id"] == turn.get("executionId")
        and (detail is None or same_query_turn(posted, detail))
        and (cost_detail is None or same_query_turn(posted, cost_detail))
    )


def _verify_cost_root_matches_case(
    case: dict[str, Any], turns: Any, root_detail: dict[str, Any]
) -> None:
    if is_http_turn(case):
        session_id = case.get("querySessionId")
        for turn in ([case, turns[-1]] if turns else [case]):
            if not http_turn_in_session(turn, session_id, cost_detail=root_detail):
                raise ValueError("cost root differs from submitted turn")
        return
    evaluated_detail = case.get("rawEvaluationEvidence", {}).get("executionDetail")
    if evaluated_detail is not None and not same_json_evidence(
        root_detail["execution"], evaluated_detail["execution"]
    ):
        raise ValueError("cost root differs from evaluated execution")


def classify_cost_case(case: dict[str, Any]) -> tuple[str, dict[str, Any] | None]:
    """Return the case cost status and its validated components, when measured."""
    observation = case.get("executionCost")
    turns = case.get("turnExecutions")
    if "turnExecutions" in case and (
        not isinstance(turns, list)
        or not turns
        or not isinstance(turns[-1], dict)
        or turns[-1].get("executionId") != case.get("executionId")
        or not same_json_evidence(turns[-1].get("executionCost"), observation)
    ):
        raise ValueError("final turn cost disagrees with conversation history")
    if observation is None:
        return "not_measured", None
    if not isinstance(observation, dict):
        raise TypeError("invalid cost observation")
    status = observation.get("status")
    if status in ("unavailable", "not_measured"):
        return status, None
    if status != "measured":
        raise ValueError("invalid cost status")
    components = validate_cost_observation(
        observation.get("evidence"), case.get("executionId")
    )
    _verify_cost_root_matches_case(case, turns, components[case["executionId"]]["executionDetail"])
    return status, components


def merge_shared_cost_components(
    components: dict[str, Any], shared: dict[str, str], conflicting: set[str]
) -> None:
    for identity, component in components.items():
        digest = evidence_sha256(component)
        if digest is None or shared.setdefault(identity, digest) != digest:
            conflicting.add(identity)


def accumulate_cost_totals(
    components: dict[str, Any], included: set[str], totals: dict[str, Decimal]
) -> None:
    """Add every not-yet-included component to its currency total."""
    for identity, component in components.items():
        if identity in included:
            continue
        included.add(identity)
        billing = component["billing"]
        if billing["costCoverage"] == "unknown":
            continue
        currency = billing["currencyCode"]
        with localcontext() as context:
            context.prec = 256
            totals[currency] = totals.get(currency, Decimal(0)) + cost_decimal(
                billing["totalCost"]
            )


def valid_cost_case_coverage(
    case: dict[str, Any],
    components: dict[str, Any],
    roots: dict[str, int],
    conflicting: set[str],
) -> str | None:
    """Coverage of one valid case, or None when its evidence cannot be attributed."""
    if roots[case["executionId"]] > 1 or conflicting.intersection(components):
        return None
    billings = [item["billing"] for item in components.values()]
    if all(
        part["billing"]["costCoverage"] == "complete"
        and part.get("llmContext", True) is not None
        for part in components.values()
    ):
        return "complete"
    if any(
        item["totalCost"] is not None and cost_decimal(item["totalCost"]) > 0
        for item in billings
    ):
        return "partial"
    return "unknown"


def history_ends_with_final_turn(case: dict[str, Any], last: Any) -> bool:
    # Preceding turn IDs cannot equal the case ID, even in an interrupted run.
    return case.get("executionId") is not None or (
        isinstance(last, dict)
        and isinstance(case.get("caseId"), str)
        and last.get("caseId") == case["caseId"]
    )


def declared_cost_roots(case: dict[str, Any]) -> set[str]:
    """A conflicting final turn makes both declared IDs ambiguous, not just the case ID."""
    root = case.get("executionId")
    roots = {root} if isinstance(root, str) else set()
    turns = case.get("turnExecutions")
    if isinstance(turns, list) and turns and isinstance(turns[-1], dict):
        final = turns[-1].get("executionId")
        if isinstance(final, str) and history_ends_with_final_turn(case, turns[-1]):
            roots.add(final)
    return roots


def build_cost_summary(cases: list[dict[str, Any]]) -> dict[str, Any]:
    counts = dict.fromkeys(COST_STATUSES, 0)
    totals: dict[str, Decimal] = {}
    invalid: list[str] = []
    valid: list[tuple[dict[str, Any], dict[str, Any]]] = []
    roots: dict[str, int] = {}
    shared: dict[str, str] = {}
    conflicting: set[str] = set()
    for case in cases:
        # A refused or malformed receipt cannot disambiguate a repeated root.
        for root in declared_cost_roots(case):
            roots[root] = roots.get(root, 0) + 1
        try:
            status, components = classify_cost_case(case)
        except (ValueError, TypeError, KeyError, AttributeError):
            counts["unavailable"] += 1
            invalid.append(str(case.get("caseId")))
            continue
        if components is None:
            counts[status] += 1
            continue
        merge_shared_cost_components(components, shared, conflicting)
        valid.append((case, components))
    included: set[str] = set()
    for case, components in valid:
        coverage = valid_cost_case_coverage(case, components, roots, conflicting)
        if coverage is None:
            counts["unavailable"] += 1
            invalid.append(str(case.get("caseId")))
            continue
        counts[coverage] += 1
        accumulate_cost_totals(components, included, totals)
    return {
        "scope": "final_turn_query_execution_tree",
        "coverageCounts": counts,
        "observedTotalsByCurrency": {
            key: format(value, "f") for key, value in sorted(totals.items())
        },
        "invalidCaseIds": invalid,
        "complete": bool(cases) and counts["complete"] == len(cases),
    }


def _normalize_history_turn_cost(case: dict[str, Any], turn: Any) -> dict[str, Any]:
    if not isinstance(turn, dict):
        return {"executionCost": {"status": "unavailable"}}
    if turn.get("executionId") and turn.get("querySessionId") != case.get("querySessionId"):
        return {
            "caseId": turn.get("caseId"),
            "executionId": turn["executionId"],
            "executionCost": {"status": "unavailable"},
        }
    return turn


def conversation_cost_records(cases: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Flatten explicit history only; historical final-query cost is not conversation cost."""
    records = []
    for case in cases:
        turns = case.get("turnExecutions")
        if not isinstance(turns, list) or not turns:
            records.append({"caseId": case.get("caseId"), "executionId": case.get("executionId")})
            continue
        has_final = history_ends_with_final_turn(case, turns[-1])
        records.extend(
            _normalize_history_turn_cost(case, turn)
            for turn in (turns[:-1] if has_final else turns)
        )
        if has_final:
            # Use the same final observation and consistency check for both scopes.
            records.append(case)
    return records


def build_conversation_cost_summary(
    cases: list[dict[str, Any]], *, validated_history_complete: bool | None = None
) -> dict[str, Any]:
    """Summarize cost after surface-owned history validation.

    HTTP histories are revalidated here by default. Other surfaces may supply
    their validation result only after checking every actual exchange; this
    argument is not a saved capture flag. Cost lineage and accounting remain
    independently validated by build_cost_summary in either path.
    """
    summary = build_cost_summary(conversation_cost_records(cases))
    summary["scope"] = "conversation_query_execution_union"
    summary["historyComplete"] = bool(cases) and (
        all(conversation_history_complete(case) for case in cases)
        if validated_history_complete is None
        else validated_history_complete is True
    )
    summary["complete"] = summary["complete"] and summary["historyComplete"]
    return summary


def history_turn_matches(
    index: int,
    turn: dict[str, Any],
    definitions: list[dict[str, Any]],
    case: dict[str, Any],
    seen: set[str],
) -> bool:
    """One recorded turn must be the expected turn, execution and session."""
    expected_id = (
        definitions[index]["id"] if index < len(definitions) else case.get("caseId")
    )
    expected_question = (
        definitions[index]["question"]
        if index < len(definitions)
        else case.get("question")
    )
    if not isinstance(turn, dict) or turn.get("caseExecutionError") or turn.get("caseId") != expected_id:
        return False
    try:
        raw = turn["rawEvaluationEvidence"]
        canonical = canonical_turn_payload(
            raw["turnPayload"], expected_question=expected_question
        )
        detail = canonical_turn_payload(
            raw["executionDetail"], expected_question=expected_question
        )
        execution_id = canonical["executionId"]
        if (
            execution_id in seen
            or execution_id != turn.get("executionId")
            or detail["executionId"] != execution_id
        ):
            return False
        if not http_turn_in_session(turn, case.get("querySessionId")):
            return False
        seen.add(execution_id)
    except (KeyError, ValueError, TypeError):
        return False
    return True


def conversation_history_complete(case: dict[str, Any]) -> bool:
    policy = case.get("casePolicy") or {}
    definitions = policy.get("preceding_turns", [])
    history = case.get("turnExecutions")
    if case.get("conversationHistoryComplete") is not True or not isinstance(
        history, list
    ):
        return False
    if len(history) != len(definitions) + 1:
        return False
    seen: set[str] = set()
    for index, turn in enumerate(history):
        if not history_turn_matches(index, turn, definitions, case, seen):
            return False
    return history[-1].get("executionId") == case.get("executionId")


class TurnIdentityError(ValueError):
    """A response cannot be attributed to the submitted turn."""


class InvalidTurnResponse(ValueError):
    """Keep the request duration without retaining an unverified response."""

    def __init__(self, error: Exception, latency_ms: float):
        super().__init__(str(error))
        self.latency_ms = latency_ms


def failed_case_turns(
    case: BenchmarkCase,
    policy: BenchmarkCase,
    error: Exception,
    progress: dict[str, Any],
    *,
    final_policy: bool,
) -> tuple[dict[str, Any], dict[str, Any]]:
    """Preserve the failed turn and the case-level result for a broken conversation."""
    error_name = type(error).__name__
    turn = failed_case_result(policy, error)
    turn.update(progress)
    turn["caseExecutionError"] = error_name
    final = failed_case_result(case, error)
    if final_policy:
        final.update(progress)
    final["caseExecutionError"] = error_name
    return turn, final


def record_conversation_verdict(
    final: dict[str, Any], history: list[dict[str, Any]], *, complete: bool
) -> None:
    final["turnExecutions"] = history
    final["conversationHistoryComplete"] = complete
    failures = [
        f"turn:{turn['caseId']}:{failure}"
        for turn in history[:-1]
        for failure in turn["failedChecks"]
    ]
    if not complete:
        failures.append("conversation_incomplete")
    final["failedChecks"] = [*final["failedChecks"], *failures]
    final["answerPass"] = complete and all(turn["answerPass"] for turn in history)
    final["strictCasePass"] = complete and all(turn["strictCasePass"] for turn in history)


def run_case(
    client: BenchmarkClient,
    workspace_id: str,
    library_id: str,
    session_id: str,
    case: BenchmarkCase,
    query_top_k: int,
    *,
    verified_catalog: VerifiedCatalog | None = None,
) -> dict[str, Any]:
    validate_preceding_turns(
        case.preceding_turns,
        root=Path(__file__).resolve().parent,
        final_id=case.case_id,
    )
    started = time.monotonic()
    history: list[dict[str, Any]] = []
    policies = [preceding_turn_case(case, turn) for turn in case.preceding_turns]
    policies.append(replace(case, preceding_turns=[]))
    for index, policy in enumerate(policies):
        progress: dict[str, Any] = {}
        try:
            result = run_turn(
                client,
                workspace_id,
                library_id,
                session_id,
                policy,
                query_top_k,
                progress=progress,
                history=history,
                probe_search=index == len(policies) - 1,
                verified_catalog=verified_catalog,
            )
        except (requests.RequestException, ValueError, KeyError, TypeError) as error:
            if isinstance(error, InvalidTurnResponse) and not case.preceding_turns:
                raise
            result, final = failed_case_turns(
                case, policy, error, progress, final_policy=index == len(policies) - 1
            )
            history.append(result)
            break
        history.append(result)
    else:
        final = dict(history[-1])
    final["casePolicy"] = asdict(case)
    final.update(case_metadata(case))
    final["querySessionId"] = session_id
    complete = len(history) == len(policies) and not any(
        turn.get("caseExecutionError") for turn in history
    )
    final["conversationLatencyMs"] = round((time.monotonic() - started) * 1000.0, 1)
    record_conversation_verdict(final, history, complete=complete)
    final["conversationCost"] = build_conversation_cost_summary([final])
    return final


def run_turn(
    client: BenchmarkClient,
    workspace_id: str,
    library_id: str,
    session_id: str,
    case: BenchmarkCase,
    query_top_k: int,
    *,
    progress: dict[str, Any],
    history: list[dict[str, Any]],
    probe_search: bool = True,
    verified_catalog: VerifiedCatalog | None = None,
) -> dict[str, Any]:
    # The timed answer must run before the auxiliary rank probe. Otherwise the
    # search endpoint can warm Postgres/index/provider caches and make the
    # answer latency look artificially better than a real first turn.
    answer_started = time.monotonic()
    turn_payload = client.post_json(
        f"/query/sessions/{session_id}/turns",
        {"contentText": case.question, "topK": query_top_k, "includeDebug": True},
    )
    answer_latency_ms = round((time.monotonic() - answer_started) * 1000.0, 1)
    progress["answerLatencyMs"] = answer_latency_ms
    try:
        execution = require_object(require_object(turn_payload, "turn").get("execution"), "execution")
        if (
            execution.get("conversationId") != session_id
            or execution.get("workspaceId") != workspace_id
            or execution.get("libraryId") != library_id
        ):
            raise TurnIdentityError("turn belongs to another query session or library")
        progress["rawEvaluationEvidence"] = {
            "turnPayload": turn_payload,
            "executionDetail": None,
            "searchPayload": None,
            "verifiedChunkDocuments": None,
        }
        canonical_turn = canonical_turn_payload(
            turn_payload,
            expected_question=case.question,
        )
    except TurnIdentityError:
        raise
    except (ValueError, KeyError, TypeError) as error:
        raise InvalidTurnResponse(error, answer_latency_ms) from error
    execution_id = canonical_turn["executionId"]
    progress.update(
        executionId=execution_id, answer=canonical_turn["answerText"], querySessionId=session_id,
    )
    if any(turn.get("executionId") == execution_id for turn in history):
        progress["executionCost"] = {
            "status": "unavailable", "evidence": None, "error": "duplicate_execution",
        }
        raise TurnIdentityError("duplicate actual turn execution")
    try:
        execution_detail = client.get_json(f"/query/executions/{execution_id}")
    except OrdinaryAttestationError:
        raise
    except Exception:
        # A lost detail response does not invalidate the completed POST.
        progress["executionCost"] = fetch_execution_cost(
            client, execution_id, execution_detail=turn_payload
        )
        raise
    if isinstance(execution_detail, dict) and isinstance(execution_detail.get("execution"), dict):
        if execution_detail["execution"].get("conversationId") != session_id:
            raise TurnIdentityError("detail belongs to another query session")
    canonical_turn_payload(
        require_object(execution_detail, "executionDetail"),
        expected_question=case.question,
        expected_library_id=library_id,
        expected_workspace_id=workspace_id,
    )
    if not same_query_turn(execution_detail, turn_payload):
        raise TurnIdentityError("execution detail belongs to another turn")
    progress["rawEvaluationEvidence"]["executionDetail"] = execution_detail
    progress["rawEvaluationEvidence"]["verifiedChunkDocuments"] = compact_verified_catalog(
        verified_catalog, execution_detail["chunkReferences"]
    )
    progress["executionCost"] = fetch_execution_cost(client, execution_id, execution_detail=turn_payload)

    search_payload = None
    progress["searchLatencyMs"] = None
    if probe_search:
        search_started = time.monotonic()
        search_payload = client.post_json(
            f"/knowledge/libraries/{library_id}/search",
            {
                "text": case.search_query,
                "limit": max(RANK_METRIC_SEARCH_LIMIT, query_top_k),
                "chunkHitLimitPerDocument": RANK_METRIC_SEARCH_LIMIT,
                "evidenceSampleLimit": 0,
            },
        )
        progress["searchLatencyMs"] = round((time.monotonic() - search_started) * 1000.0, 1)
        require_object(search_payload, "search")
        progress["rawEvaluationEvidence"]["searchPayload"] = {
            "workspaceId": workspace_id,
            "libraryId": library_id,
            "queryText": case.search_query,
            "responsePayload": search_payload,
        }
    return {
        **progress,
        **evaluate_execution_detail(
            case,
            execution_detail,
            search_payload=search_payload,
            search_required=probe_search,
            turn_payload=turn_payload,
            verified_catalog=verified_catalog,
        ),
        "surface": "http_query_session",
        "invocationPolicy": "durable_same_conversation",
    }


def answer_requirement_checks(case: BenchmarkCase, answer_text: str) -> dict[str, Any]:
    """Literal, regex and completeness gates on the answer text."""
    opening = first_answer_sentence(answer_text)
    completeness = evaluate_answer_items(
        answer_text, case.expected_facts, case.mandatory_caveats
    )
    return {
        "hasRequired": contains_all(answer_text, case.answer_required_all)
        and (
            not case.answer_required_any
            or contains_any(answer_text, case.answer_required_any)
        )
        and (
            not case.answer_required_regex_any
            or matches_any_regex(answer_text, case.answer_required_regex_any)
        ),
        "opening": opening,
        "openingHasRequired": not case.answer_opening_required_any
        or contains_any(opening, case.answer_opening_required_any),
        "hasForbidden": contains_any_whole_word(
            answer_text, case.answer_forbidden_any
        ) or matches_any_regex(answer_text, case.answer_forbidden_regex_any),
        "completeness": completeness,
        "completenessFailures": answer_item_failures(completeness),
    }


def evaluate_answer_evidence(
    case: BenchmarkCase,
    *,
    answer_text: str,
    chunk_reference_count: int,
    prepared_segment_reference_count: int,
    document_window_reference_count: int,
    technical_fact_reference_count: int,
    entity_references: list[dict[str, Any]],
    relation_references: list[dict[str, Any]],
    verification_state: str | None,
    verification_warnings: list[dict[str, Any]],
    clarification_required: bool | None,
) -> dict[str, Any]:
    """Shared literal, reference and verification rubric for a visible answer.

    Retrieval checks stay with evaluate_execution_detail because a preserved
    visible receipt does not carry the auxiliary search payload.
    """
    answers = answer_requirement_checks(case, answer_text)
    entity_reference_count = len(entity_references)
    relation_reference_count = len(relation_references)
    entity_reference_labels_pass = references_contain_all_labels(
        entity_references,
        case.expected_entity_reference_labels_contains,
    )
    relation_reference_text_pass = relation_references_contain_all_text(
        relation_references,
        case.expected_relation_reference_text_contains,
    )
    clarification_matches = clarification_required_matches(
        case.expected_clarification, clarification_required
    )
    graph_usage_pass = (
        chunk_reference_count >= case.min_chunk_reference_count
        and entity_reference_count >= case.min_entity_reference_count
        and relation_reference_count >= case.min_relation_reference_count
    )
    structured_evidence_pass = (
        prepared_segment_reference_count >= case.min_prepared_segment_reference_count
        and technical_fact_reference_count >= case.min_technical_fact_reference_count
    )
    # Optional suites may describe not_run for collection, never as verification.
    verification_pass = (
        verification_state in {"verified", "partially_supported"}
        and verification_state in case.allowed_verification_states
    )
    failed_checks: list[str] = []
    append_failure_if(not answers["hasRequired"], failed_checks, "answer_required")
    append_failure_if(
        not answers["openingHasRequired"],
        failed_checks,
        "answer_opening_required",
    )
    append_failure_if(answers["hasForbidden"], failed_checks, "answer_forbidden")
    append_failure_if(not clarification_matches, failed_checks, "answer_clarification")
    append_failure_if(
        chunk_reference_count < case.min_chunk_reference_count,
        failed_checks,
        "chunk_references",
    )
    append_failure_if(
        prepared_segment_reference_count < case.min_prepared_segment_reference_count,
        failed_checks,
        "prepared_segment_references",
    )
    append_failure_if(
        technical_fact_reference_count < case.min_technical_fact_reference_count,
        failed_checks,
        "technical_fact_references",
    )
    append_failure_if(
        entity_reference_count < case.min_entity_reference_count,
        failed_checks,
        "entity_references",
    )
    append_failure_if(
        relation_reference_count < case.min_relation_reference_count,
        failed_checks,
        "relation_references",
    )
    append_failure_if(
        not entity_reference_labels_pass,
        failed_checks,
        "entity_reference_labels",
    )
    append_failure_if(
        not relation_reference_text_pass,
        failed_checks,
        "relation_reference_text",
    )
    append_failure_if(not verification_pass, failed_checks, "verification_state")
    failed_checks.extend(answers["completenessFailures"])
    return {
        "answerHasRequired": answers["hasRequired"],
        "answerOpening": answers["opening"],
        "answerOpeningHasRequired": answers["openingHasRequired"],
        "answerHasForbidden": answers["hasForbidden"],
        "answerCompleteness": answers["completeness"],
        "answerPass": (
            answers["hasRequired"]
            and answers["openingHasRequired"]
            and not answers["hasForbidden"]
            and not answers["completenessFailures"]
            and clarification_matches
        ),
        "graphUsagePass": graph_usage_pass,
        "entityReferenceLabelsPass": entity_reference_labels_pass,
        "relationReferenceTextPass": relation_reference_text_pass,
        "structuredEvidencePass": structured_evidence_pass,
        "verificationState": verification_state,
        "verificationWarnings": verification_warnings,
        "verificationPass": verification_pass,
        "failedChecks": failed_checks,
        "chunkReferenceCount": chunk_reference_count,
        "preparedSegmentReferenceCount": prepared_segment_reference_count,
        "documentWindowReferenceCount": document_window_reference_count,
        "technicalFactReferenceCount": technical_fact_reference_count,
        "entityReferenceCount": entity_reference_count,
        "relationReferenceCount": relation_reference_count,
        "entityReferences": entity_references,
        "relationReferences": relation_references,
    }


def terminal_answer(detail: Mapping[str, Any]) -> bool:
    """A well-formed response can still be a failed turn or a service message."""
    runtime = detail["runtimeSummary"]
    if any(
        row["lifecycleState"] != "completed" or row.get("failureCode") is not None
        for row in (detail["execution"], runtime)
    ) or runtime.get("completedAt") is None:
        return False
    answer = detail["responseTurn"]["contentText"].strip()
    clarification = detail.get("clarification") or {}
    if clarification.get("required"):
        question = (clarification.get("question") or "").strip()
        return (
            detail.get("answerDisposition") == "clarification"
            and bool(question)
            and (answer == question or answer.startswith(question + "\n\n"))
        )
    return bool(answer) and detail.get("answerDisposition") == "factual_ready"


def _top_search_document_matches(
    case: BenchmarkCase,
    search_payload: Mapping[str, Any] | None,
    search_documents: list[tuple[Any, str]],
    ambiguous: Any,
    ambiguous_names: Any,
) -> bool:
    if search_payload is None:
        return False
    if not case.expected_documents_contains:
        return True
    if not search_documents:
        return False
    expected_ids, _ = relevant_document_matchers(case.expected_documents_contains)
    exact_expected = [
        value for value in case.expected_documents_contains
        if Path(value).suffix or normalize_match_text(value) in expected_ids
    ]
    partial_expected = [
        value for value in case.expected_documents_contains if value not in exact_expected
    ]
    expected_matchers = relevant_document_matchers(exact_expected)
    return document_matches(
        *search_documents[0], expected_matchers, ambiguous, ambiguous_names
    ) or any(lower_text(value) in lower_text(search_documents[0][1]) for value in partial_expected)


def _turn_answer_matches_execution(
    execution_detail: Mapping[str, Any], turn_payload: Mapping[str, Any] | None
) -> bool:
    if not terminal_answer(execution_detail):
        return False
    if turn_payload is None:
        return True
    return terminal_answer(turn_payload) and all(
        same_json_evidence(turn_payload.get(key), execution_detail.get(key))
        for key in ("answerDisposition", "verificationState", "clarification")
    )


def _build_search_rank_metrics(
    case: BenchmarkCase,
    search_payload: Mapping[str, Any] | None,
    search_documents: Sequence[tuple[str | None, str | None]],
    ranked_chunk_texts: Sequence[str],
    ambiguous: set[str],
    ambiguous_names: set[str],
) -> dict[str, Any]:
    if search_payload is None:
        return {}
    matchers = relevant_document_matchers(case.relevant_documents)
    document_rank_metrics = compute_match_rank_metrics(
        [document_matches(identity, name, matchers, ambiguous, ambiguous_names)
         for identity, name in search_documents],
        len(matchers[0]) + len(matchers[1]),
    )
    chunk_rank_metrics = compute_marker_rank_metrics(ranked_chunk_texts, case.relevant_chunks)
    return {
        key: value
        for key, value in {
            "documents": document_rank_metrics,
            "chunks": chunk_rank_metrics,
        }.items()
        if value is not None
    }


def evaluate_execution_detail(
    case: BenchmarkCase,
    execution_detail: Mapping[str, Any],
    *,
    search_payload: Mapping[str, Any] | None,
    search_required: bool = True,
    turn_payload: Mapping[str, Any] | None = None,
    verified_catalog: VerifiedCatalog | None = None,
) -> dict[str, Any]:
    """Score genuine complete execution evidence independently of transport."""
    canonical = canonical_turn_payload(execution_detail, expected_question=case.question)
    answer_text = canonical["answerText"]
    search_summaries, aggregated_chunk_text, ranked_chunk_texts = summarize_search_hits(
        search_payload if search_payload is not None else {"documentHits": []}
    )
    search_documents, ambiguous, ambiguous_names = search_document_identities(
        search_summaries, verified_catalog
    )
    top_document_title = search_summaries[0]["title"] if search_summaries else None
    top_document_ok = _top_search_document_matches(
        case, search_payload, search_documents, ambiguous, ambiguous_names
    )
    retrieval_contains_required = search_payload is not None and contains_all(
        aggregated_chunk_text, case.search_required_all
    )
    rank_metrics = _build_search_rank_metrics(
        case, search_payload, search_documents, ranked_chunk_texts, ambiguous, ambiguous_names
    )

    evidence = evaluate_answer_evidence(
        case,
        answer_text=answer_text,
        chunk_reference_count=count_relevant_chunk_references(
            execution_detail["chunkReferences"],
            case.relevant_documents,
            search_summaries=search_summaries,
            verified_catalog=verified_catalog,
        ),
        prepared_segment_reference_count=len(execution_detail["preparedSegmentReferences"]),
        document_window_reference_count=len(execution_detail["documentWindowReferences"]),
        technical_fact_reference_count=len(execution_detail["technicalFactReferences"]),
        entity_references=execution_detail["entityReferences"],
        relation_references=execution_detail["relationReferences"],
        verification_state=execution_detail.get("verificationState") or "not_run",
        verification_warnings=execution_detail.get("verificationWarnings", []),
        clarification_required=(execution_detail.get("clarification") or {}).get("required"),
    )
    failed_checks: list[str] = []
    if search_required:
        append_failure_if(search_payload is None, failed_checks, "auxiliary_search_unavailable")
        append_failure_if(not top_document_ok, failed_checks, "top_document")
        append_failure_if(not retrieval_contains_required, failed_checks, "retrieval_contains_required")
    if not _turn_answer_matches_execution(execution_detail, turn_payload):
        evidence["answerPass"] = False
        failed_checks.append("answer_terminal")
    failed_checks.extend(evidence["failedChecks"])

    return {
        **case_metadata(case),
        "casePolicy": asdict(case),
        "topSearchDocumentTitle": top_document_title,
        "topSearchDocumentOk": top_document_ok if search_required else None,
        "retrievalContainsRequired": retrieval_contains_required if search_required else None,
        **evidence,
        "strictCasePass": not failed_checks,
        "failedChecks": failed_checks,
        "searchResultCount": len(search_summaries) if search_required else None,
        "searchResults": search_summaries if search_required else None,
        "rankMetrics": rank_metrics if search_required else None,
        "answer": answer_text,
        "executionId": canonical["executionId"],
        "executionState": canonical["lifecycleState"],
    }


def failed_case_result(case: BenchmarkCase, error: Exception) -> dict[str, Any]:
    """Authoritative record for a case whose execution failed outright.

    A transient server error on one case must not discard the whole
    multi-suite run; the case is recorded as failed with an explicit
    ``case_execution_error`` check so strict mode still fails loudly.
    """
    return {
        **case_metadata(case),
        "casePolicy": asdict(case),
        "rawEvaluationEvidence": None,
        "caseExecutionError": f"{type(error).__name__}: {error}",
        "executionCost": {
            "status": "not_measured", "evidence": None, "error": "case_execution_error",
        },
        "topSearchDocumentTitle": None,
        "topSearchDocumentOk": False,
        "retrievalContainsRequired": False,
        "answerHasRequired": False,
        "answerOpening": None,
        "answerOpeningHasRequired": False,
        "answerHasForbidden": False,
        "answerCompleteness": {"status": "unavailable"},
        "answerPass": False,
        "graphUsagePass": False,
        "entityReferenceLabelsPass": False,
        "relationReferenceTextPass": False,
        "structuredEvidencePass": False,
        "verificationState": None,
        "verificationWarnings": [],
        "verificationPass": False,
        "strictCasePass": False,
        "failedChecks": ["case_execution_error"],
        "searchResultCount": 0,
        "searchLatencyMs": None,
        "searchResults": [],
        "rankMetrics": {},
        "answerLatencyMs": None,
        "answer": None,
        "executionId": None,
        "querySessionId": None,
        "executionState": None,
        "chunkReferenceCount": 0,
        "preparedSegmentReferenceCount": 0,
        "documentWindowReferenceCount": 0,
        "technicalFactReferenceCount": 0,
        "entityReferenceCount": 0,
        "relationReferenceCount": 0,
        "entityReferences": [],
        "relationReferences": [],
    }


def build_summary(case_results: list[dict[str, Any]]) -> dict[str, Any]:
    total = len(case_results)
    top_doc_pass = sum(1 for item in case_results if item["topSearchDocumentOk"])
    retrieval_pass = sum(1 for item in case_results if item["retrievalContainsRequired"])
    answer_pass = sum(1 for item in case_results if item["answerPass"])
    graph_usage_pass = sum(1 for item in case_results if item["graphUsagePass"])
    entity_label_pass = sum(1 for item in case_results if item["entityReferenceLabelsPass"])
    relation_text_pass = sum(1 for item in case_results if item["relationReferenceTextPass"])
    structured_evidence_pass = sum(1 for item in case_results if item["structuredEvidencePass"])
    verification_pass = sum(1 for item in case_results if item["verificationPass"])
    strict_case_pass = sum(1 for item in case_results if item["strictCasePass"])
    forbidden_failures = [item["caseId"] for item in case_results if item["answerHasForbidden"]]
    verification_failures = [item["caseId"] for item in case_results if not item["verificationPass"]]
    failure_reason_counts: dict[str, int] = {}
    for item in case_results:
        for failure_code in item.get("failedChecks", []):
            failure_reason_counts[failure_code] = failure_reason_counts.get(failure_code, 0) + 1
    rank_metrics = build_rank_metric_summary(case_results)
    answer_latency_ms = build_answer_latency_summary(case_results)
    return {
        "totalCases": total,
        "executionCost": build_cost_summary(case_results),
        "conversationCost": build_conversation_cost_summary(case_results),
        "answerCompleteness": build_completeness_summary(case_results),
        "topDocumentPassCount": top_doc_pass,
        "retrievalPassCount": retrieval_pass,
        "answerPassCount": answer_pass,
        "graphUsagePassCount": graph_usage_pass,
        "entityReferenceLabelsPassCount": entity_label_pass,
        "relationReferenceTextPassCount": relation_text_pass,
        "structuredEvidencePassCount": structured_evidence_pass,
        "verificationPassCount": verification_pass,
        "strictCasePassCount": strict_case_pass,
        "topDocumentPassRate": round(top_doc_pass / total, 3) if total else 0.0,
        "retrievalPassRate": round(retrieval_pass / total, 3) if total else 0.0,
        "answerPassRate": round(answer_pass / total, 3) if total else 0.0,
        "graphUsagePassRate": round(graph_usage_pass / total, 3) if total else 0.0,
        "entityReferenceLabelsPassRate": round(entity_label_pass / total, 3) if total else 0.0,
        "relationReferenceTextPassRate": round(relation_text_pass / total, 3) if total else 0.0,
        "structuredEvidencePassRate": round(structured_evidence_pass / total, 3) if total else 0.0,
        "verificationPassRate": round(verification_pass / total, 3) if total else 0.0,
        "strictCasePassRate": round(strict_case_pass / total, 3) if total else 0.0,
        "forbiddenAnswerFailures": forbidden_failures,
        "verificationFailures": verification_failures,
        "failureReasonCounts": failure_reason_counts,
        "rankMetrics": rank_metrics,
        "answerLatencyMs": answer_latency_ms,
    }


def average(values: list[float]) -> float:
    return round(sum(values) / len(values), 6) if values else 0.0


def nearest_rank_percentile(values: list[float], percentile: int) -> float | None:
    """Return a conservative nearest-rank percentile for benchmark samples."""
    if not values:
        return None
    if percentile < 0 or percentile > 100:
        raise ValueError("percentile must be between 0 and 100")

    sorted_values = sorted(values)
    if percentile == 0:
        return round(sorted_values[0], 3)
    rank = math.ceil((percentile / 100.0) * len(sorted_values))
    return round(sorted_values[rank - 1], 3)


def build_answer_latency_summary(case_results: list[dict[str, Any]]) -> dict[str, Any]:
    """Aggregate valid per-case answerLatencyMs samples for JSON benchmark output."""
    latencies: list[float] = []
    for item in case_results:
        latency = finite_number(item.get("answerLatencyMs"), minimum=0.0)
        if latency is not None:
            latencies.append(latency)

    return {
        "sampleCount": len(latencies),
        **{
            f"p{percentile}": nearest_rank_percentile(latencies, percentile)
            for percentile in ANSWER_LATENCY_PERCENTILES
        },
    }


def build_rank_metric_summary(case_results: list[dict[str, Any]]) -> dict[str, Any]:
    summary: dict[str, Any] = {}
    for family in ("documents", "chunks"):
        cases = [
            item.get("rankMetrics", {}).get(family)
            for item in case_results
            if item.get("rankMetrics", {}).get(family)
        ]
        family_metrics = [item for item in cases if isinstance(item, dict)]
        metric_summary: dict[str, Any] = {
            "caseCount": len(family_metrics),
            "mrr": average([float(item.get("mrr", 0.0)) for item in family_metrics]),
        }
        for cutoff in RANK_METRIC_CUTOFFS:
            key = f"hit@{cutoff}"
            metric_summary[key] = average(
                [1.0 if item.get(key) else 0.0 for item in family_metrics]
            )
        summary[family] = metric_summary
    return summary


def build_matrix_summary(suite_results: list[dict[str, Any]]) -> dict[str, Any]:
    total_suites = len(suite_results)
    strict_blocking_suites = sum(1 for suite in suite_results if suite["strictBlocking"])
    strict_blocking_suites_passed = sum(
        1
        for suite in suite_results
        if suite["strictBlocking"]
        and suite["summary"]["strictCasePassCount"] == suite["summary"]["totalCases"]
    )
    total_cases = sum(suite["summary"]["totalCases"] for suite in suite_results)
    strict_case_pass_count = sum(suite["summary"]["strictCasePassCount"] for suite in suite_results)
    failing_suites = [
        suite["suite"]["suiteId"]
        for suite in suite_results
        if suite["strictBlocking"]
        and suite["summary"]["strictCasePassCount"] != suite["summary"]["totalCases"]
    ]
    rank_metrics = build_matrix_rank_metric_summary(suite_results)
    answer_latency_ms = build_matrix_answer_latency_summary(suite_results)
    return {
        "totalSuites": total_suites,
        "answerCompleteness": build_completeness_summary(
            [case for suite in suite_results for case in suite.get("cases", [])]
        ),
        "executionCost": build_cost_summary(
            [case for suite in suite_results for case in suite.get("cases", [])]
        ),
        "conversationCost": build_conversation_cost_summary(
            [case for suite in suite_results for case in suite.get("cases", [])]
        ),
        "strictBlockingSuites": strict_blocking_suites,
        "strictBlockingSuitesPassed": strict_blocking_suites_passed,
        "totalCases": total_cases,
        "strictCasePassCount": strict_case_pass_count,
        "strictCasePassRate": round(strict_case_pass_count / total_cases, 3)
        if total_cases
        else 0.0,
        "failingSuites": failing_suites,
        "rankMetrics": rank_metrics,
        "answerLatencyMs": answer_latency_ms,
    }


def build_matrix_rank_metric_summary(suite_results: list[dict[str, Any]]) -> dict[str, Any]:
    synthetic_cases: list[dict[str, Any]] = []
    for suite in suite_results:
        synthetic_cases.extend(suite.get("cases", []))
    return build_rank_metric_summary(synthetic_cases)


def build_matrix_answer_latency_summary(suite_results: list[dict[str, Any]]) -> dict[str, Any]:
    cases: list[dict[str, Any]] = []
    for suite in suite_results:
        cases.extend(suite.get("cases", []))
    return build_answer_latency_summary(cases)


@dataclass(frozen=True)
class ResultPaths:
    reports: list[Path]
    suites: list[Path]
    rank_trend: Path | None


def existing_file_id(path: Path) -> tuple[int, int] | None:
    try:
        info = path.stat()
    except FileNotFoundError:
        return None
    if not stat.S_ISREG(info.st_mode):
        raise ValueError(f"benchmark path is not a regular file: {path}")
    return info.st_dev, info.st_ino


def _validate_distinct_output_paths(outputs: list[Path]) -> tuple[set[Path], set[tuple[int, int]]]:
    names = set(outputs)
    if len(names) != len(outputs):
        raise ValueError("benchmark outputs must have distinct paths")
    files: set[tuple[int, int]] = set()
    for path in outputs:
        for parent in path.parents:
            if parent in names:
                raise ValueError(f"benchmark output also used as a directory: {parent}")
        identity = existing_file_id(path)
        if identity is None:
            continue
        if identity in files:
            raise ValueError("benchmark outputs refer to the same file")
        files.add(identity)
    return names, files


def _reject_input_overwrite(
    inputs: set[Path | None], names: set[Path], files: set[tuple[int, int]]
) -> None:
    for source in inputs:
        if source is None:
            continue
        if source.resolve() in names or (files and existing_file_id(source) in files):
            raise ValueError("benchmark output would overwrite an input")


def plan_results(
    args: argparse.Namespace, suite_paths: Sequence[Path], documents: Sequence[Path]
) -> ResultPaths:
    reports = [Path(args.output).resolve()] if args.output else []
    suites: list[Path] = []
    rank_trend = None
    if args.output_dir:
        directory = Path(args.output_dir)
        report_name = "upload.result.json" if args.upload_only else "matrix.result.json"
        report = (directory / report_name).resolve()
        if report not in reports:
            reports.append(report)
        if not args.upload_only:
            suites = [(directory / f"{path.stem}.result.json").resolve() for path in suite_paths]
            rank_trend = (directory / RANK_TREND_FILE_NAME).resolve()

    outputs = reports + suites + ([rank_trend] if rank_trend else [])
    if not outputs:
        return ResultPaths(reports, suites, rank_trend)
    names, files = _validate_distinct_output_paths(outputs)
    inputs = {
        *suite_paths,
        *documents,
        *(path.parent / RANK_RELEVANCE_FILE_NAME for path in suite_paths),
        args.ordinary_target,
        args.ordinary_release_bundle,
        args.data_state_file,
        session_cookie_path(os.environ),
    }
    _reject_input_overwrite(inputs, names, files)
    return ResultPaths(reports, suites, rank_trend)


def write_json(path: Path, payload: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def append_rank_trend(path: Path, matrix_result: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    record = {
        "generatedAt": matrix_result.get("generatedAt"),
        "suiteMatrix": matrix_result.get("suiteMatrix", []),
        "benchmarkIntegrity": matrix_result.get("benchmarkIntegrity"),
        "libraryId": (matrix_result.get("library") or {}).get("id"),
        "summary": matrix_result.get("summary", {}),
        "suites": [
            {
                "suiteId": suite.get("suite", {}).get("suiteId"),
                "integrity": suite.get("integrity"),
                "rankMetrics": suite.get("summary", {}).get("rankMetrics", {}),
            }
            for suite in matrix_result.get("suites", [])
        ],
    }
    with path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(record, ensure_ascii=False, sort_keys=True) + "\n")


def build_measurement_protocol(
    *,
    cache_policy: str,
    round_id: str,
    environment_identity: dict[str, Any],
    host_policy: dict[str, Any],
    host_preflight_start: dict[str, Any],
    host_preflight: dict[str, Any],
    host_midflight: dict[str, Any],
    host_postflight: dict[str, Any],
    busy_host_override: bool,
) -> dict[str, Any]:
    snapshots = {
        "preStart": host_preflight_start,
        "pre": host_preflight,
        "mid": host_midflight,
        "post": host_postflight,
    }
    evaluations = {
        phase: evaluate_host_snapshot(
            snapshots[end_phase],
            host_policy,
            swap_activity_start=snapshots[start_phase],
        )
        for phase, start_phase, end_phase in (
            ("pre", "preStart", "pre"),
            ("mid", "pre", "mid"),
            ("post", "mid", "post"),
        )
    }
    sequence_evaluation = evaluate_host_snapshot_sequence(snapshots)
    release_evidence_eligible = (
        not busy_host_override
        and not validate_environment_identity(environment_identity)
        and not validate_release_host_eligibility_policy(host_policy)
        and all(evaluation["passed"] for evaluation in evaluations.values())
        and sequence_evaluation["passed"]
    )
    return {
        "cachePolicy": cache_policy,
        "roundId": round_id,
        "sessionPolicy": "isolated_per_case",
        "caseOrderPolicy": CASE_ORDER_POLICY,
        "answerBeforeRankProbe": True,
        "environmentIdentity": environment_identity,
        "hostEligibilityPolicy": host_policy,
        "hostPreflightStart": host_preflight_start,
        "hostPreflight": host_preflight,
        "hostMidflight": host_midflight,
        "hostPostflight": host_postflight,
        "hostEligibility": evaluations,
        "hostSnapshotSequence": sequence_evaluation,
        "busyHostOverride": busy_host_override,
        "releaseEvidenceEligible": release_evidence_eligible,
    }


def main() -> int:
    args = parse_args()
    experiment_fields = (
        args.experiment_id,
        args.artifact_role,
        args.pair_id,
        args.sequence_position,
    )
    if any(experiment_fields) and not all(
        isinstance(value, str) and value.strip() for value in experiment_fields
    ):
        print(
            "--experiment-id, --artifact-role, --pair-id, and --sequence-position "
            "must be supplied together.",
            file=sys.stderr,
        )
        return 2
    if not args.base_url:
        print(
            "IronRAG base URL is required via --base-url or IRONRAG_BENCHMARK_BASE_URL.",
            file=sys.stderr,
        )
        return 2
    if (
        not isinstance(args.tls_certificate_sha256, str)
        or not re.fullmatch(r"[0-9a-f]{64}", args.tls_certificate_sha256)
        or args.tls_certificate_sha256 == "0" * 64
    ):
        print("A non-zero lowercase API TLS certificate SHA-256 is required.", file=sys.stderr)
        return 2
    if not args.workspace_id:
        print(
            "IronRAG workspace id is required via --workspace-id or IRONRAG_BENCHMARK_WORKSPACE_ID.",
            file=sys.stderr,
        )
        return 2
    try:
        session_cookie = resolve_session_cookie()
    except ValueError as error:
        print(str(error), file=sys.stderr)
        return 2
    ordinary_target = None
    if args.ordinary_target is not None:
        try:
            trusted_target_sha256 = _ordinary_sha256(
                args.ordinary_target_sha256, "--ordinary-target-sha256"
            )
            if args.ordinary_release_bundle is None:
                raise ValueError("--ordinary-release-bundle is required")
            ordinary_target = load_ordinary_target(
                args.ordinary_target, trusted_target_sha256, args.ordinary_release_bundle
            )
        except ValueError as error:
            print(f"invalid --ordinary-target: {error}", file=sys.stderr)
            return 2
        if args.upload_only:
            print("--ordinary-target is measurement-only; --upload-only is not supported.", file=sys.stderr)
            return 2
        if not args.skip_upload or not args.library_id:
            print("--ordinary-target requires --skip-upload and an explicit --library-id.", file=sys.stderr)
            return 2
        if not args.normalize_reused_library:
            print("--ordinary-target requires --canonicalize-reused-library.", file=sys.stderr)
            return 2
    elif args.ordinary_target_sha256 is not None or args.ordinary_release_bundle is not None:
        print("Ordinary release evidence requires --ordinary-target.", file=sys.stderr)
        return 2
    data_state_identity = None
    if args.data_state_file is not None:
        try:
            data_state_identity = load_data_state_identity(args.data_state_file)
        except (OSError, ValueError) as error:
            print(f"invalid --data-state-file: {error}", file=sys.stderr)
            return 2
        if not args.library_id:
            print("--data-state-file requires an existing --library-id.", file=sys.stderr)
            return 2
        if data_state_identity.get("libraryId") != args.library_id:
            print("--data-state-file libraryId does not match --library-id.", file=sys.stderr)
            return 2
    if not isinstance(args.round_id, str) or not args.round_id.strip():
        print("--round-id must be non-empty.", file=sys.stderr)
        return 2
    if args.query_top_k <= 0:
        print("--query-top-k must be positive.", file=sys.stderr)
        return 2
    if (
        not math.isfinite(args.wait_timeout_seconds)
        or args.wait_timeout_seconds <= 0.0
        or not math.isfinite(args.poll_interval_seconds)
        or args.poll_interval_seconds <= 0.0
    ):
        print("wait timeout and poll interval must be positive finite numbers.", file=sys.stderr)
        return 2
    if args.skip_upload and not args.library_id:
        print("--skip-upload requires --library-id.", file=sys.stderr)
        return 2
    if args.skip_upload and not args.normalize_reused_library:
        print(
            "--skip-upload requires --canonicalize-reused-library so latency is "
            "measured against a quiet corpus.",
            file=sys.stderr,
        )
        return 2
    if args.upload_only and args.skip_upload:
        print("--upload-only cannot be combined with --skip-upload.", file=sys.stderr)
        return 2
    try:
        if args.suite is not None and (not args.suite or not all(item.strip() for item in args.suite)):
            raise ValueError("empty benchmark suite selection")
        selection = default_suite_paths() if args.suite is None else args.suite
        suite_paths = [Path(item).resolve() for item in selection]
        suite_payloads = load_selected_suites(suite_paths, upload_only=args.upload_only)
        all_documents = list(dict.fromkeys(
            path for _, documents, _, _ in suite_payloads for path in documents
        ))
        expected_documents = _expected_documents_by_name(all_documents)
        results = plan_results(args, suite_paths, all_documents)
        canonical_uuid(args.workspace_id, "--workspace-id")
        if args.library_id is not None:
            canonical_uuid(args.library_id, "--library-id")
    except (OSError, ValueError) as error:
        print(str(error), file=sys.stderr)
        return 2
    host_policy = build_host_eligibility_policy(
        max_load_per_cpu=args.max_host_load_per_cpu,
        min_available_memory_percent=args.min_host_available_memory_percent,
        max_swap_io_pages_per_second=args.max_host_swap_io_pages_per_second,
        max_cpu_psi_some_avg10=args.max_host_cpu_psi_some_avg10,
        max_memory_psi_some_avg10=args.max_host_memory_psi_some_avg10,
        max_memory_psi_full_avg10=args.max_host_memory_psi_full_avg10,
        max_io_psi_some_avg10=args.max_host_io_psi_some_avg10,
        max_io_psi_full_avg10=args.max_host_io_psi_full_avg10,
    )
    invalid_host_policy = validate_host_eligibility_policy(host_policy)
    if invalid_host_policy:
        print(
            f"invalid host eligibility policy: {', '.join(invalid_host_policy)}",
            file=sys.stderr,
        )
        return 2
    weakened_host_policy = validate_release_host_eligibility_policy(host_policy)
    if weakened_host_policy and not args.allow_busy_host:
        print(
            "release host thresholds may only be made stricter; use "
            "--allow-busy-host for a diagnostic run: "
            + ", ".join(weakened_host_policy),
            file=sys.stderr,
        )
        return 2

    host_preflight_start, host_preflight = capture_host_activity_sample()
    host_preflight_evaluation = evaluate_host_snapshot(
        host_preflight,
        host_policy,
        swap_activity_start=host_preflight_start,
    )
    if not host_preflight_evaluation["passed"] and not args.allow_busy_host:
        print(
            json.dumps(
                {
                    "error": "benchmark_host_is_busy",
                    "hostEligibilityPolicy": host_policy,
                    "hostPreflightStart": host_preflight_start,
                    "host": host_preflight,
                    "evaluation": host_preflight_evaluation,
                    "hint": (
                        "wait for a quiet host or use --allow-busy-host for a "
                        "non-release diagnostic run"
                    ),
                },
                ensure_ascii=False,
                indent=2,
            ),
            file=sys.stderr,
        )
        return 2

    missing_paths = [str(path) for path in all_documents if not path.is_file()]
    # Even a reused library needs the fixture bytes locally: without them the
    # result cannot carry a corpus fingerprint and must not be compared as a
    # no-regression measurement.
    if missing_paths:
        print(
            json.dumps(
                {"error": "missing_documents", "paths": sorted(set(missing_paths))},
                ensure_ascii=False,
                indent=2,
            ),
            file=sys.stderr,
        )
        return 2

    environment_identity = build_environment_identity(host_preflight)
    if args.strict and not args.upload_only:
        invalid_fields = validate_environment_identity(environment_identity)
        if invalid_fields:
            print(
                "Invalid benchmark client identity: " + ", ".join(invalid_fields),
                file=sys.stderr,
            )
            return 2
    try:
        client = BenchmarkClient(
            args.base_url,
            session_cookie,
            args.tls_certificate_sha256,
            ordinary_target=ordinary_target,
        )
    except ValueError as error:
        print(str(error), file=sys.stderr)
        return 2
    if ordinary_target is not None:
        try:
            runtime_version = client.preflight_ordinary()
        except (OrdinaryAttestationError, requests.RequestException) as error:
            print(f"ordinary preflight failed: {error}", file=sys.stderr)
            return 2
    else:
        runtime_version = client.get_json(VERSION_ENDPOINT_PATH)
    if not isinstance(runtime_version, dict) or any(
        not isinstance(runtime_version.get(key), str)
        or not runtime_version[key].strip()
        for key in ("service", "version", "environment", "role")
    ):
        print(
            "IronRAG /version response is missing service/version/environment/role identity.",
            file=sys.stderr,
        )
        return 2
    required_version_digests = (
        "binarySha256", "resolvedConfigSha256", "runtimeResourcesSha256",
    ) + (() if ordinary_target is not None else PINNED_DEPENDENCY_FIELDS)
    if not all(
        valid_artifact_digest(runtime_version.get(key))
        for key in required_version_digests
    ):
        print("IronRAG /version response is missing runtime attestation digests.", file=sys.stderr)
        return 2
    if stable_json_sha256(runtime_version.get("runtimeResources")) != runtime_version.get(
        "runtimeResourcesSha256"
    ):
        print("IronRAG /version runtime resource attestation is stale.", file=sys.stderr)
        return 2
    if data_state_identity is not None:
        runtime_deployment_id = runtime_version.get("deploymentId")
        state_deployment_id = data_state_identity["databaseIdentity"]["deploymentId"]
        if runtime_deployment_id != state_deployment_id:
            print(
                "IronRAG runtime deploymentId does not match the collected database state.",
                file=sys.stderr,
            )
            return 2
    runtime_identity = {
        "label": args.runtime_label or runtime_version.get("version") or "unlabelled",
        "artifactDigest": runtime_version["binarySha256"],
        "attestationMode": (
            ORDINARY_ATTESTATION_MODE if ordinary_target is not None else PINNED_ATTESTATION_MODE
        ),
        "versionEndpoint": runtime_version,
    }
    if ordinary_target is not None:
        witness = client.ordinary_witness or {}
        runtime_identity["ordinaryAttestation"] = {
            "startupId": witness.get("startupId"),
            "identitySha256": witness.get("identitySha256"),
            "operatorEvidenceSha256": args.ordinary_target_sha256,
            "releaseBundleSha256": ordinary_target.release_bundle_sha256,
            "releasePipelineId": ordinary_target.release_pipeline_id,
            "sourceCommit": ordinary_target.source_commit,
            "backendImageDigest": ordinary_target.backend_image_digest,
            "release": ordinary_target.release,
            "service": ordinary_target.service,
            "environment": ordinary_target.environment,
            "role": ordinary_target.role,
            "executableSha256": ordinary_target.executable_sha256,
            "postgresDeploymentId": ordinary_target.postgres_deployment_id,
            "postgresInstanceFingerprintSha256": ordinary_target.postgres_instance_fingerprint_sha256,
            "redisRunIdSha256": ordinary_target.redis_run_id_sha256,
            "redisLogicalDb": ordinary_target.redis_logical_db,
            "guardedReceipts": client.ordinary_receipts,
        }
    created_library = None
    library_id = args.library_id
    uploads = []
    minimum_readable_count = len(all_documents)
    failure_code = "benchmark_library_preparation_failed"
    try:
        if not args.skip_upload:
            target_library = resolve_upload_library(client, args)
            if not library_id:
                created_library = target_library
                library_id = target_library["id"]
            uploads = upload_documents(client, library_id, all_documents)
        timeline, answer_ready_seconds, quiet_seconds = wait_for_library_state(
            client,
            library_id,
            minimum_readable_count,
            args.poll_interval_seconds,
            args.wait_timeout_seconds,
        )
        if answer_ready_seconds is None or quiet_seconds is None:
            print(json.dumps({
                "error": "benchmark_library_not_ready",
                "expectedReadableDocumentCount": minimum_readable_count,
                "lastState": timeline[-1] if timeline else None,
            }, ensure_ascii=False, indent=2), file=sys.stderr)
            return 2
        failure_code = "benchmark_corpus_verification_failed"
        verified_corpus = verify_server_corpus_bytes(
            client,
            expected_documents,
            workspace_id=args.workspace_id,
            library_id=library_id,
        )
        server_document_bytes = verified_corpus.document_bytes
        verified_catalog = verified_corpus.catalog
        library_summary = fetch_library_summary(client, library_id)
    except (RuntimeError, ValueError, requests.RequestException, KeyError) as error:
        detail = type(error).__name__ if isinstance(error, requests.RequestException) else str(error)
        print(json.dumps({"error": failure_code, "detail": detail}), file=sys.stderr)
        return 2

    graph_topology = None
    if ordinary_target is None:
        topology_counts = fetch_topology_counts(client, library_id)
    else:
        topology_counts = {}
        graph_topology = {
            "status": "unavailable",
            "source": "knowledge_library_summary",
            "reason": "ordinary_does_not_run_graph_preparation",
        }

    if args.upload_only:
        host_midflight = capture_host_snapshot()
        host_postflight = capture_host_snapshot()
        measurement_protocol = build_measurement_protocol(
            cache_policy=args.cache_policy,
            round_id=args.round_id,
            environment_identity=environment_identity,
            host_policy=host_policy,
            host_preflight_start=host_preflight_start,
            host_preflight=host_preflight,
            host_midflight=host_midflight,
            host_postflight=host_postflight,
            busy_host_override=args.allow_busy_host,
        )
        payload = {
            "generatedAt": utc_now_iso(),
            "mode": "upload_only",
            "workspaceId": args.workspace_id,
            "library": created_library or {"id": library_id},
            "uploadedDocumentCount": len(uploads),
            "uploadedDocumentPaths": [str(path) for path in all_documents],
            "pipeline": {
                "answerReadySeconds": answer_ready_seconds,
                "quietSeconds": quiet_seconds,
                "timeline": timeline,
            },
            "librarySummary": library_summary,
            "topologyCounts": topology_counts,
            "suitePaths": [str(path) for path in suite_paths],
            "runtimeIdentity": runtime_identity,
            "measurementProtocol": measurement_protocol,
        }
        if data_state_identity is not None:
            payload["dataStateIdentity"] = data_state_identity
        for path in results.reports:
            write_json(path, payload)
        print(json.dumps(payload, ensure_ascii=False, indent=2))
        return 0

    suite_results = []
    seen_sessions: set[str] = set()
    host_midflight = None
    completed_case_count = 0
    total_case_count = sum(len(cases) for _, _, cases, _ in suite_payloads)
    midpoint_case_count = max(1, math.ceil(total_case_count / 2))
    for suite_path, documents, cases, payload in suite_payloads:
        case_results = []
        query_session_ids = []
        ordered_cases = permute_cases_for_round(
            cases,
            args.round_id,
            payload["suiteId"],
        )
        for case in ordered_cases:
            try:
                session_id = create_query_session(client, library_id)
                if session_id in seen_sessions:
                    raise TurnIdentityError("query session was already used by another case")
                seen_sessions.add(session_id)
                query_session_ids.append(session_id)
                case_results.append(
                    run_case(
                        client,
                        args.workspace_id,
                        library_id,
                        session_id,
                        case,
                        args.query_top_k,
                        verified_catalog=verified_catalog,
                    )
                )
            except OrdinaryAttestationError as error:
                print(f"ordinary benchmark aborted: {error}", file=sys.stderr)
                return 2
            except InvalidTurnResponse as error:
                failed = failed_case_result(case, error)
                failed.update(querySessionId=session_id, answerLatencyMs=error.latency_ms)
                case_results.append(failed)
            except (requests.RequestException, ValueError) as error:
                print(
                    f"case {case.case_id} failed to execute: "
                    f"{type(error).__name__}: {error}",
                    file=sys.stderr,
                )
                case_results.append(failed_case_result(case, error))
            completed_case_count += 1
            if host_midflight is None and completed_case_count >= midpoint_case_count:
                host_midflight = capture_host_snapshot()
        suite_result = {
            "generatedAt": utc_now_iso(),
            "suite": {
                "suiteId": payload["suiteId"],
                "description": payload.get("description"),
                "path": str(suite_path),
            },
            "strictBlocking": payload.get("strictBlocking", True),
            "integrity": build_suite_integrity(
                payload,
                cases,
                documents,
                server_document_bytes,
            ),
            "workspaceId": args.workspace_id,
            "library": created_library or {"id": library_id},
            "querySessionPolicy": "isolated_per_case",
            "caseOrderPolicy": CASE_ORDER_POLICY,
            "caseOrder": [case.case_id for case in ordered_cases],
            "querySessionIds": query_session_ids,
            "topologyCounts": topology_counts,
            "librarySummary": library_summary,
            "timing": {
                "answerReadySeconds": answer_ready_seconds,
                "pipelineQuietSeconds": quiet_seconds,
                "pollIntervalSeconds": args.poll_interval_seconds,
                "waitTimeoutSeconds": args.wait_timeout_seconds,
            },
            "summary": build_summary(case_results),
            "cases": case_results,
        }
        suite_results.append(suite_result)

    if host_midflight is None:
        host_midflight = capture_host_snapshot()
    host_postflight = capture_host_snapshot()
    measurement_protocol = build_measurement_protocol(
        cache_policy=args.cache_policy,
        round_id=args.round_id,
        environment_identity=environment_identity,
        host_policy=host_policy,
        host_preflight_start=host_preflight_start,
        host_preflight=host_preflight,
        host_midflight=host_midflight,
        host_postflight=host_postflight,
        busy_host_override=args.allow_busy_host,
    )
    if ordinary_target is not None:
        try:
            client.finalize_ordinary()
        except (OrdinaryAttestationError, requests.RequestException) as error:
            print(f"ordinary final preflight failed: {error}", file=sys.stderr)
            return 2
    release_evidence_eligible = measurement_protocol["releaseEvidenceEligible"]
    matrix_result = {
        "generatedAt": utc_now_iso(),
        "experimentId": args.experiment_id,
        "artifactRole": args.artifact_role,
        "pairId": args.pair_id,
        "roundId": args.round_id,
        "sequencePosition": args.sequence_position,
        "suiteMatrix": [str(path) for path in suite_paths],
        "workspaceId": args.workspace_id,
        "library": created_library or {"id": library_id},
        "benchmarkIntegrity": build_matrix_integrity(
            suite_results,
            query_top_k=args.query_top_k,
            skip_upload=args.skip_upload,
            normalize_reused_library=args.normalize_reused_library,
            cache_policy=args.cache_policy,
            round_id=args.round_id,
        ),
        "runtimeIdentity": runtime_identity,
        "measurementProtocol": measurement_protocol,
        "uploads": [
            {
                "documentId": item["document"]["document"]["id"],
                "fileName": item["document"]["fileName"],
                "jobId": item["mutation"].get("jobId"),
                "mutationId": item["mutation"]["mutation"]["id"],
            }
            for item in uploads
        ],
        "timing": {
            "answerReadySeconds": answer_ready_seconds,
            "pipelineQuietSeconds": quiet_seconds,
            "pollIntervalSeconds": args.poll_interval_seconds,
            "waitTimeoutSeconds": args.wait_timeout_seconds,
        },
        "opsTimeline": timeline,
        "topologyCounts": topology_counts,
        "librarySummary": library_summary,
        "summary": build_matrix_summary(suite_results),
        "suites": suite_results,
    }
    if data_state_identity is not None:
        matrix_result["dataStateIdentity"] = data_state_identity
    if graph_topology is not None:
        matrix_result["graphTopology"] = graph_topology

    for path in results.reports:
        write_json(path, matrix_result)
    if results.rank_trend:
        for path, suite_result in zip(results.suites, suite_results, strict=True):
            write_json(path, suite_result)
        append_rank_trend(results.rank_trend, matrix_result)

    print(json.dumps(matrix_result, ensure_ascii=False, indent=2))

    if args.strict:
        if not release_evidence_eligible:
            return 1
        if (
            matrix_result["summary"]["strictBlockingSuites"]
            != matrix_result["summary"]["strictBlockingSuitesPassed"]
        ):
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
