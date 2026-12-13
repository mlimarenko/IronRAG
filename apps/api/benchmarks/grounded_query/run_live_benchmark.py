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
    load_collector_document,
    validate_data_state_identity as validate_collector_data_state_identity,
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
        description="Run live grounded QA benchmarks against a IronRAG deployment."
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
        help="Path to one benchmark suite JSON. Can be provided multiple times.",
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
        help="Exit non-zero if any strict-blocking suite fails.",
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


def validate_expected_clarification(value: Any) -> bool | None:
    if value is not None and not isinstance(value, bool):
        raise ValueError("expectedClarification must be boolean or null")
    return value


def clarification_required_matches(expected: Any, required: bool | None) -> bool:
    expected = validate_expected_clarification(expected)
    return expected is None or required is expected


def clarification_expectation_matches(
    expected: Any, execution_detail: Mapping[str, Any]
) -> bool:
    return clarification_required_matches(
        expected, (execution_detail.get("clarification") or {}).get("required")
    )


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


def turn_regex_expectations(key: str, values: list[str]) -> None:
    """Regex expectations must compile and must not match empty text."""
    if "Regex" not in key:
        return
    for pattern in values:
        try:
            compiled = re.compile(pattern, re.IGNORECASE)
        except re.error as error:
            raise ValueError("invalid turn regex") from error
        if compiled.search(""):
            raise ValueError("turn regex matches empty text")


def validate_turn_expectations(turn: dict[str, Any]) -> None:
    for key in TURN_EXPECTATIONS:
        values = turn.get(key, [])
        if not isinstance(values, list) or any(
            not isinstance(value, str) or not value.strip() for value in values
        ):
            raise ValueError("turn expectations must be arrays of nonempty strings")
        turn_regex_expectations(key, values)
    if "allowedVerificationStates" in turn and (
        not turn["allowedVerificationStates"]
        or set(turn["allowedVerificationStates"])
        - {"verified", "partially_supported"}
    ):
        raise ValueError("turn verification expectations must be successful states")
    if not any(
        turn.get(key)
        for key in TURN_EXPECTATIONS
        if key != "allowedVerificationStates"
    ) and not (turn.get("expectedFacts") or turn.get("mandatoryCaveats")):
        raise ValueError("preceding turn requires answer expectations")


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
        validate_answer_items(
            turn.get("expectedFacts", []),
            turn.get("mandatoryCaveats", []),
            root=root,
            documents=documents,
        )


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
        **{
            attribute: turn.get(
                key, ["verified"] if key == "allowedVerificationStates" else []
            )
            for key, attribute in TURN_EXPECTATIONS.items()
        },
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
        matchers = item[key]
        if not isinstance(matchers, list) or any(
            not isinstance(value, str) or not normalize_match_text(value)
            for value in matchers
        ):
            raise ValueError("answer item matchers must be nonempty strings")
    if not any(item[key] for key in ("requiredAll", "requiredAny", "requiredRegexAny")):
        raise ValueError("answer item has no matchers")
    for pattern in item["requiredRegexAny"]:
        try:
            compiled = re.compile(pattern, re.IGNORECASE)
        except re.error as error:
            raise ValueError("invalid answer item regex") from error
        if compiled.search(""):
            raise ValueError("answer item regex matches empty text")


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


def stable_json_sha256(payload: Any) -> str:
    encoded = json.dumps(
        payload,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def build_data_state_identity(payload: Mapping[str, Any]) -> dict[str, Any]:
    return build_collector_data_state_identity(payload)


def validate_data_state_identity(identity: Mapping[str, Any]) -> list[str]:
    return validate_collector_data_state_identity(identity)


def load_data_state_identity(path: Path) -> dict[str, Any]:
    return load_collector_document(path)[1]


def _finite_number(value: Any, *, minimum: float = 0.0) -> float | None:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    number = float(value)
    if not math.isfinite(number) or number < minimum:
        return None
    return number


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
        value = _finite_number(policy.get(key))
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
            value = _finite_number(thresholds.get(resource))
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
    cpu_count = _finite_number(snapshot.get("cpuCount"), minimum=1.0)
    load_1m = _finite_number(snapshot.get("load1m"))
    max_load = _finite_number(policy.get("maxLoad1mPerCpu"))
    if cpu_count is None or load_1m is None or max_load is None:
        return ["load.invalid"]
    computed["load1mPerCpu"] = round(load_1m / cpu_count, 6)
    return ["load1mPerCpu"] if computed["load1mPerCpu"] > max_load else []


def _evaluate_memory(
    snapshot: Mapping[str, Any],
    policy: Mapping[str, Any],
    computed: dict[str, float],
) -> list[str]:
    memory_total = _finite_number(snapshot.get("MemTotalKiB"), minimum=1.0)
    memory_available = _finite_number(snapshot.get("MemAvailableKiB"))
    min_memory = _finite_number(policy.get("minAvailableMemoryPercent"))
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
    max_swap_io = _finite_number(policy.get("maxSwapIoPagesPerSecond"))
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
        _finite_number(pressure_values.get("avg10"))
        if isinstance(pressure_values, Mapping)
        else None
    )
    threshold = (
        _finite_number(thresholds.get(resource))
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
        if _finite_number(identity.get(key), minimum=1.0) is None
    )
    invalid.extend(_validate_identity_fingerprint(identity))
    return sorted(set(invalid))


def valid_sha256(value: Any) -> bool:
    return (
        isinstance(value, str)
        and len(value) == 64
        and all(character in "0123456789abcdef" for character in value)
    )


def resolve_session_cookie(environment: Mapping[str, str] | None = None) -> str:
    env = os.environ if environment is None else environment
    direct = env.get("IRONRAG_SESSION_COOKIE", "").strip()
    file_name = env.get("IRONRAG_SESSION_COOKIE_FILE", "").strip()
    if direct and file_name:
        raise ValueError(
            "set only one of IRONRAG_SESSION_COOKIE or IRONRAG_SESSION_COOKIE_FILE"
        )
    if file_name:
        try:
            direct = Path(file_name).read_text(encoding="utf-8").strip()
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
        "answerRequiredAll": case.answer_required_all,
        "answerRequiredAny": case.answer_required_any,
        "answerRequiredRegexAny": case.answer_required_regex_any,
        "answerOpeningRequiredAny": case.answer_opening_required_any,
        "answerForbiddenAny": case.answer_forbidden_any,
        "answerForbiddenRegexAny": case.answer_forbidden_regex_any,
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
        "allowedVerificationStates": case.allowed_verification_states,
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
        "strictBlocking": bool(suite_payload.get("strictBlocking", True)),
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


def _ordinary_uuid(value: Any, label: str) -> str:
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
    images = bundle.get("images")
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
    logical_db = redis.get("logicalDb")
    if isinstance(logical_db, bool) or not isinstance(logical_db, int) or logical_db < 0:
        raise ValueError("redis.logicalDb must be a non-negative integer")
    return OrdinaryTarget(
        base_url=_ordinary_url(payload.get("baseUrl")),
        release_bundle_sha256=bundle_sha256,
        release_pipeline_id=pipeline_id,
        source_commit=source_commit,
        backend_image_digest=backend_digest,
        release=_ordinary_release(bundle.get("version")),
        service=_ordinary_text(payload.get("service"), "service"),
        environment=_ordinary_text(payload.get("environment"), "environment"),
        role=_ordinary_text(payload.get("role"), "role"),
        executable_sha256=_ordinary_sha256(payload.get("executableSha256"), "executableSha256"),
        postgres_deployment_id=_ordinary_uuid(
            postgres.get("deploymentId"), "postgres.deploymentId"
        ),
        postgres_instance_fingerprint_sha256=_ordinary_sha256(
            postgres.get("instanceFingerprintSha256"), "postgres.instanceFingerprintSha256"
        ),
        redis_run_id_sha256=_ordinary_sha256(redis.get("runIdSha256"), "redis.runIdSha256"),
        redis_logical_db=logical_db,
    )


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
        _ordinary_uuid(witness.get("startupId"), "startupId")
        _ordinary_sha256(witness.get("identitySha256"), "identitySha256")
        _ordinary_sha256(witness.get("binarySha256"), "binarySha256")
        _ordinary_sha256(witness.get("resolvedConfigSha256"), "resolvedConfigSha256")
        _ordinary_sha256(witness.get("runtimeResourcesSha256"), "runtimeResourcesSha256")
        _ordinary_uuid(postgres.get("deploymentId"), "postgres.deploymentId")
        _ordinary_sha256(
            postgres.get("instanceFingerprintSha256"),
            "postgres.instanceFingerprintSha256",
        )
        _ordinary_sha256(redis.get("runIdSha256"), "redis.runIdSha256")
        if isinstance(redis.get("logicalDb"), bool) or not isinstance(
            redis.get("logicalDb"), int
        ) or redis["logicalDb"] < 0:
            raise ValueError("redis.logicalDb must be a non-negative integer")
        for key in ("service", "environment", "role"):
            _ordinary_text(witness.get(key), key)
        _ordinary_release(witness["version"])
    except ValueError as error:
        raise OrdinaryAttestationError(str(error)) from None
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
        version = self._ordinary_json("GET", "/version")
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
        final_version = self._ordinary_json("GET", "/version")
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

    def _refresh_session(self) -> None:
        self.http = self._new_session()

    def get_json(self, path: str, **kwargs: Any) -> Any:
        if self.ordinary_mode:
            if kwargs:
                raise OrdinaryAttestationError("ordinary GET does not accept transport overrides")
            return self._ordinary_json("GET", path)
        kwargs.setdefault("allow_redirects", False)
        last_error: requests.ConnectionError | None = None
        for attempt in range(3):
            try:
                response = self.http.get(f"{self.base_url}{path}", timeout=120, **kwargs)
                self._require_2xx(response)
                return response.json()
            except requests.ConnectionError as error:
                last_error = error
                self._refresh_session()
                if attempt < 2:
                    time.sleep(0.5 * (attempt + 1))
        assert last_error is not None
        raise last_error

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
                answer_required_all=item.get("answerRequiredAll", []),
                answer_required_any=item.get("answerRequiredAny", []),
                answer_opening_required_any=item.get("answerOpeningRequiredAny", []),
                answer_forbidden_any=item.get("answerForbiddenAny", []),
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
                allowed_verification_states=item.get("allowedVerificationStates", ["verified"]),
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
                answer_forbidden_regex_any=item.get("answerForbiddenRegexAny", []),
                answer_required_regex_any=item.get("answerRequiredRegexAny", []),
                expected_facts=item.get("expectedFacts", []),
                mandatory_caveats=item.get("mandatoryCaveats", []),
                expected_clarification=expected_clarification,
            )
        )
    return documents, cases, payload


def default_suite_paths() -> list[Path]:
    base = Path(__file__).resolve().parent
    suites = sorted(base.glob("golden_*_suite.json"))
    if not suites:
        raise ValueError("no golden benchmark suites are registered")
    return suites


def create_library(client: BenchmarkClient, workspace_id: str, library_name: str) -> dict[str, Any]:
    return client.post_json(
        f"/catalog/workspaces/{workspace_id}/libraries",
        {
            "displayName": library_name,
            "description": "Neutral benchmark corpus for grounded QA evaluation",
        },
    )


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
    snapshot = client.get_json(f"/ops/libraries/{library_id}")
    state = snapshot["state"]
    return {
        "elapsedSeconds": round(time.monotonic() - started_monotonic, 3),
        "queueDepth": state["queueDepth"],
        "runningAttempts": state["runningAttempts"],
        "readableDocumentCount": state["readableDocumentCount"],
        "degradedState": state["degradedState"],
        "knowledgeGenerationState": state["knowledgeGenerationState"],
        "latestKnowledgeGenerationId": state["latestKnowledgeGenerationId"],
    }


def fetch_library_summary(client: BenchmarkClient, library_id: str) -> dict[str, Any]:
    return client.get_json(f"/knowledge/libraries/{library_id}/summary")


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


def create_query_session(client: BenchmarkClient, library_id: str) -> dict[str, Any]:
    return client.post_json(
        f"/query/libraries/{library_id}/sessions",
        {
            "title": f"Benchmark {utc_now_iso()}",
        },
    )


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


def _expected_documents_by_name(document_paths: list[Path]) -> dict[str, Path]:
    expected_by_name: dict[str, Path] = {}
    for path in document_paths:
        if path.name in expected_by_name:
            raise RuntimeError(f"benchmark fixture filename is ambiguous: {path.name}")
        expected_by_name[path.name] = path
    return expected_by_name


def _primary_documents_by_name(
    knowledge_documents: list[dict[str, Any]],
) -> dict[str, dict[str, Any]]:
    actual_by_name: dict[str, dict[str, Any]] = {}
    for document in knowledge_documents:
        if document.get("documentState") != "active" or document.get("status") != "ready":
            continue
        file_name = document.get("fileName")
        if not isinstance(file_name, str) or not file_name:
            raise RuntimeError("readable benchmark document is missing file_name")
        if file_name in actual_by_name:
            raise RuntimeError(f"benchmark library has duplicate primary source: {file_name}")
        actual_by_name[file_name] = document
    return actual_by_name


def _ensure_matching_document_inventory(
    expected_by_name: Mapping[str, Path],
    actual_by_name: Mapping[str, dict[str, Any]],
) -> None:
    expected_names = set(expected_by_name)
    actual_names = set(actual_by_name)
    if actual_names == expected_names:
        return
    missing = sorted(expected_names - actual_names)
    unexpected = sorted(actual_names - expected_names)
    raise RuntimeError(
        "benchmark library corpus inventory mismatch: "
        f"missing={missing}, unexpected={unexpected}"
    )


def _verify_document_bytes(
    client: BenchmarkClient,
    file_name: str,
    path: Path,
    document: Mapping[str, Any],
) -> bytes:
    document_id = document.get("id")
    if not isinstance(document_id, str) or not document_id:
        raise RuntimeError(f"benchmark document {file_name} is missing document_id")
    server_bytes = client.get_bytes(f"/content/documents/{document_id}/source")
    if server_bytes != path.read_bytes():
        raise RuntimeError(f"benchmark source bytes differ from fixture: {file_name}")
    return server_bytes


def verify_server_corpus_bytes(
    client: BenchmarkClient,
    library_id: str,
    document_paths: list[Path],
) -> dict[Path, bytes]:
    """Prove that a benchmark library contains exactly the expected primary sources."""
    expected_by_name = _expected_documents_by_name(document_paths)
    knowledge_documents: list[dict[str, Any]] = []
    cursor: str | None = None
    while True:
        path = f"/content/libraries/{library_id}/documents?limit=100"
        if cursor:
            path = f"{path}&cursor={cursor}"
        content_listing = client.get_json(path)
        knowledge_documents.extend(content_listing.get("items", []))
        cursor = content_listing.get("nextCursor")
        if not cursor:
            break
    actual_by_name = _primary_documents_by_name(knowledge_documents)
    _ensure_matching_document_inventory(expected_by_name, actual_by_name)
    return {
        path: _verify_document_bytes(client, file_name, path, actual_by_name[file_name])
        for file_name, path in expected_by_name.items()
    }


def normalize_relevant_keys(values: list[str]) -> set[str]:
    keys = set()
    for value in values:
        key = stable_key(value)
        if key:
            keys.add(key)
    return keys


def compute_rank_metrics(
    ranked_ids: list[str],
    relevant_ids: set[str],
    cutoffs: tuple[int, ...] = RANK_METRIC_CUTOFFS,
) -> dict[str, Any] | None:
    relevant = {item for item in relevant_ids if item}
    if not relevant:
        return None
    ranked = [item for item in ranked_ids if item]
    first_rank = next(
        (index + 1 for index, item in enumerate(ranked) if item in relevant),
        None,
    )
    metrics: dict[str, Any] = {
        "rankedCount": len(ranked),
        "relevantCount": len(relevant),
        "firstRelevantRank": first_rank,
        "mrr": round(1.0 / first_rank, 6) if first_rank else 0.0,
    }
    for cutoff in cutoffs:
        metrics[f"hit@{cutoff}"] = any(item in relevant for item in ranked[:cutoff])
    return metrics


def compute_marker_rank_metrics(
    ranked_texts: list[str],
    relevant_markers: list[str],
    cutoffs: tuple[int, ...] = RANK_METRIC_CUTOFFS,
) -> dict[str, Any] | None:
    markers = [normalize_match_text(marker) for marker in relevant_markers if marker.strip()]
    if not markers:
        return None
    first_rank = None
    normalized_ranked = [normalize_match_text(item) for item in ranked_texts]
    for index, text in enumerate(normalized_ranked):
        if any(marker in text for marker in markers):
            first_rank = index + 1
            break
    metrics: dict[str, Any] = {
        "rankedCount": len(normalized_ranked),
        "relevantCount": len(markers),
        "firstRelevantRank": first_rank,
        "mrr": round(1.0 / first_rank, 6) if first_rank else 0.0,
    }
    for cutoff in cutoffs:
        metrics[f"hit@{cutoff}"] = any(
            any(marker in text for marker in markers) for text in normalized_ranked[:cutoff]
        )
    return metrics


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
                "score": chunk.get("score") or chunk.get("lexicalScore"),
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
            "score": chunk.get("score"),
        }
        for chunk in hit_list(
            hit, "vectorChunkHits", "search hit requires canonical vectorChunkHits"
        )
    ]


def summarize_search_hits(
    search_payload: dict[str, Any],
) -> tuple[list[dict[str, Any]], str, list[str], list[str]]:
    summaries: list[dict[str, Any]] = []
    chunk_texts: list[str] = []
    ranked_document_keys: list[str] = []

    document_hits = search_payload.get("documentHits")
    if not isinstance(document_hits, list):
        raise ValueError("search response requires canonical documentHits")
    for hit in document_hits:
        document_id, file_name, external_key = canonical_hit_document(hit)
        document_key = primary_document_stable_key(hit["document"])
        if document_key:
            ranked_document_keys.append(document_key)
        chunk_summaries, texts = summarized_chunk_hits(hit, document_id)
        chunk_texts.extend(texts)
        summaries.append(
            {
                "documentId": document_id,
                "fileName": file_name,
                "title": file_name or external_key,
                "stableKey": document_key,
                "score": hit.get("score"),
                "chunkHits": chunk_summaries,
                "vectorChunkHits": summarized_vector_chunk_hits(hit, document_id),
            }
        )

    return summaries, "\n".join(chunk_texts), ranked_document_keys, list(chunk_texts)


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


def validate_cost_ownership(payload: dict[str, Any], execution_id: str) -> None:
    if (
        payload.get("owningExecutionKind") != "query_execution"
        or payload.get("owningExecutionId") != execution_id
    ):
        raise ValueError("cost evidence belongs to another execution")


def validate_execution_cost(payload: Any, execution_id: str) -> dict[str, Any]:
    if not isinstance(execution_id, str) or not execution_id:
        raise ValueError("cost evidence requires an execution identity")
    if not isinstance(payload, dict):
        raise TypeError("cost evidence must be an object")
    validate_cost_ownership(payload, execution_id)
    calls = payload.get("providerCallCount")
    unpriced = payload.get("unpricedProviderCallCount")
    if any(type(value) is not int or value < 0 for value in (calls, unpriced)):
        raise ValueError("invalid provider call counts")
    if calls == 0 and unpriced == 0:
        raise ValueError("cost row has no observed provider calls")
    if "totalCost" not in payload or "currencyCode" not in payload:
        raise ValueError("missing cost fields")
    amount, currency = payload["totalCost"], payload["currencyCode"]
    coverage = payload.get("costCoverage")
    if coverage == "unknown":
        if amount is not None or currency is not None:
            raise ValueError("unknown cost must not report amount or currency")
    else:
        amount = cost_decimal(amount)
        if not isinstance(currency, str) or not re.fullmatch(r"[A-Z]{3}", currency):
            raise ValueError("invalid cost currency")
        if not (
            (coverage == "complete" and unpriced == 0)
            or (coverage == "partial" and unpriced > 0 and amount > 0)
        ):
            raise ValueError("cost coverage contradicts evidence")
    return payload


MAX_COST_EXECUTIONS = 64
MAX_COST_DEPTH = 8
MAX_COST_REFERENCES = 256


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


def cost_snapshot_children(snapshot: dict[str, Any]) -> list[str]:
    """Typed child execution references of one captured llm-context snapshot."""
    iterations = snapshot.get("iterations")
    if (
        not isinstance(iterations, list)
        or len(iterations) > MAX_COST_REFERENCES
        or type(snapshot.get("totalIterations")) is not int
        or snapshot["totalIterations"] != len(iterations)
    ):
        raise ValueError("incomplete snapshot iterations")
    children: list[str] = []
    for number, iteration in enumerate(iterations, 1):
        if (
            not isinstance(iteration, dict)
            or type(iteration.get("iteration")) is not int
            or iteration["iteration"] != number
        ):
            raise ValueError("invalid snapshot iteration")
        references = iteration.get("childQueryExecutionIds")
        if not isinstance(references, list) or len(references) > MAX_COST_REFERENCES:
            raise ValueError("missing or excessive typed child references")
        children.extend(cost_execution_id(child) for child in references)
        if len(children) > MAX_COST_REFERENCES:
            raise ValueError("excessive typed child references")
    return children


def cost_component_lineage(component: Any, execution_id: str) -> list[str]:
    """Accept only typed snapshot edges, never IDs in messages or tool results."""
    if not isinstance(component, dict):
        raise ValueError("invalid cost component")
    detail = component["executionDetail"]
    canonical = canonical_turn_payload(detail)
    execution = detail["execution"]
    if (
        canonical["executionId"] != execution_id
        or canonical["lifecycleState"] != "completed"
    ):
        raise ValueError("cost component is not the completed execution")
    # Cache replay responses point at the historical source execution. They do
    # not establish a newly incurred call and must not re-bill that source.
    if (
        detail["requestTurn"]["id"] != execution["requestTurnId"]
        or detail["responseTurn"]["id"] != execution["responseTurnId"]
    ):
        raise ValueError("replayed execution has ambiguous incurred cost")
    snapshot = component["llmContext"]
    validate_cost_snapshot(snapshot, execution_id, execution, detail)
    children = cost_snapshot_children(snapshot)
    validate_execution_cost(component["billing"], execution_id)
    return children


def index_cost_components(
    components: list[Any],
) -> tuple[dict[str, Any], dict[str, list[str]]]:
    """Index native components by identity and their typed child edges."""
    indexed: dict[str, Any] = {}
    edges: dict[str, list[str]] = {}
    for component in components:
        child_id = cost_execution_id(component["billing"]["owningExecutionId"])
        if child_id in indexed:
            raise ValueError("duplicate native component")
        indexed[child_id] = component
        edges[child_id] = cost_component_lineage(component, child_id)
    return indexed, edges


def validate_cost_child(
    child: str, execution: dict[str, Any], parent: dict[str, Any], indexed: dict[str, Any]
) -> None:
    """A typed child edge must resolve and fall inside this turn's attested window."""
    if child not in indexed:
        raise ValueError("unavailable or excessive cost lineage")
    child_detail = indexed[child]["executionDetail"]
    if not (
        cost_timestamp(execution["startedAt"])
        <= cost_timestamp(child_detail["execution"]["startedAt"])
        <= cost_timestamp(child_detail["runtimeSummary"]["completedAt"])
        <= cost_timestamp(parent["runtimeSummary"]["completedAt"])
    ):
        raise ValueError("historical child is not attributable to this turn")


def walk_cost_lineage(
    execution_id: str, indexed: dict[str, Any], edges: dict[str, list[str]]
) -> set[str]:
    """Walk every typed edge and return the components the tree actually reaches."""
    root = indexed[execution_id]["executionDetail"]["execution"]
    visited: set[str] = set()
    references = 0

    def visit(current: str, ancestors: set[str]) -> None:
        nonlocal references
        if current in ancestors or len(ancestors) > MAX_COST_DEPTH:
            raise ValueError("cyclic or excessive cost lineage depth")
        if current not in indexed:
            raise ValueError("missing descendant cost component")
        parent = indexed[current]["executionDetail"]
        execution = parent["execution"]
        if any(execution[key] != root[key] for key in ("workspaceId", "libraryId")):
            raise ValueError("cross-scope cost component")
        # Check every path, including repeated edges, so a diamond cannot hide
        # an excessive depth or a back edge behind a previously visited node.
        visited.add(current)
        for child in edges[current]:
            references += 1
            if references > MAX_COST_REFERENCES:
                raise ValueError("unavailable or excessive cost lineage")
            validate_cost_child(child, execution, parent, indexed)
            visit(child, ancestors | {current})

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
    indexed, edges = index_cost_components(components)
    if execution_id not in indexed:
        raise ValueError("missing root component")
    visited = walk_cost_lineage(execution_id, indexed, edges)
    if visited != indexed.keys():
        raise ValueError("unreferenced native cost component")
    return indexed


def fetch_execution_cost(
    client: BenchmarkClient, execution_id: str, *, execution_detail: Any = None
) -> dict[str, Any]:
    evidence = {"rootExecutionId": execution_id, "components": []}
    try:
        cost_execution_id(execution_id)
        pending = [(execution_id, 0)]
        seen = set()
        references = 0
        while pending:
            current, depth = pending.pop()
            if depth > MAX_COST_DEPTH:
                raise ValueError("excessive cost lineage depth")
            if current in seen:
                continue
            if len(seen) >= MAX_COST_EXECUTIONS:
                raise ValueError("excessive cost components")
            seen.add(current)
            component = {}
            component["billing"] = validate_execution_cost(
                client.get_json(f"/billing/executions/query_execution/{current}"),
                current,
            )
            evidence["components"].append(component)
            component["executionDetail"] = (
                execution_detail
                if current == execution_id and execution_detail is not None
                else client.get_json(f"/query/executions/{current}")
            )
            component["llmContext"] = client.get_json(
                f"/query/executions/{current}/llm-context"
            )
            children = cost_component_lineage(component, current)
            references += len(children)
            if references > MAX_COST_REFERENCES:
                raise ValueError("excessive cost lineage references")
            pending.extend((child, depth + 1) for child in children)
        validate_cost_observation(evidence, execution_id)
    except OrdinaryAttestationError:
        raise
    except Exception as error:  # noqa: BLE001 - cost observability must not discard the answer
        # Cost observability must not discard an otherwise evaluated answer.
        # Exception messages can contain authenticated URLs; record only the type.
        return {
            "status": "unavailable",
            "evidence": evidence if evidence["components"] else None,
            "error": type(error).__name__,
        }
    return {"status": "measured", "evidence": evidence, "error": None}


COST_STATUSES = ("complete", "partial", "unknown", "unavailable", "not_measured")


def classify_cost_case(case: dict[str, Any]) -> tuple[str, dict[str, Any] | None]:
    """Return the case cost status and its validated components, when measured."""
    observation = case.get("executionCost")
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
    root = case["executionId"]
    evaluated_detail = case.get("rawEvaluationEvidence", {}).get(
        "executionDetail"
    )
    if evaluated_detail is not None and (
        components[root]["executionDetail"]["execution"]
        != evaluated_detail["execution"]
    ):
        raise ValueError("cost root differs from evaluated execution")
    return status, components


def merge_shared_cost_components(
    components: dict[str, Any], shared: dict[str, Any], conflicting: set[str]
) -> None:
    for identity, component in components.items():
        if identity in shared and shared[identity] != component:
            conflicting.add(identity)
        shared[identity] = component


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
    if all(item["costCoverage"] == "complete" for item in billings):
        return "complete"
    if any(
        item["totalCost"] is not None and cost_decimal(item["totalCost"]) > 0
        for item in billings
    ):
        return "partial"
    return "unknown"


def build_cost_summary(cases: list[dict[str, Any]]) -> dict[str, Any]:
    counts = dict.fromkeys(COST_STATUSES, 0)
    totals: dict[str, Decimal] = {}
    invalid: list[str] = []
    valid: list[tuple[dict[str, Any], dict[str, Any]]] = []
    roots: dict[str, int] = {}
    shared: dict[str, dict[str, Any]] = {}
    conflicting: set[str] = set()
    for case in cases:
        try:
            status, components = classify_cost_case(case)
        except (ValueError, TypeError, KeyError, AttributeError):
            counts["unavailable"] += 1
            invalid.append(str(case.get("caseId")))
            continue
        if components is None:
            counts[status] += 1
            continue
        roots[case["executionId"]] = roots.get(case["executionId"], 0) + 1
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


def conversation_cost_records(cases: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Flatten explicit history only; historical final-query cost is not conversation cost."""
    records = []
    for case in cases:
        turns = case.get("turnExecutions")
        if not isinstance(turns, list) or not turns:
            records.append({"caseId": case.get("caseId")})
            continue
        records.extend(turns)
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
    if turn.get("caseExecutionError") or turn.get("caseId") != expected_id:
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
        if definitions and raw["turnPayload"]["execution"][
            "conversationId"
        ] != case.get("querySessionId"):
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


def validate_actual_turn(
    result: dict[str, Any], case: BenchmarkCase, session_id: str, history: list[dict[str, Any]]
) -> None:
    """A preceding turn must belong to this session and never repeat an execution."""
    if not case.preceding_turns:
        return
    execution = result["rawEvaluationEvidence"]["turnPayload"]["execution"]
    if execution["conversationId"] != session_id:
        raise ValueError("turn belongs to another query session")
    if any(turn.get("executionId") == result["executionId"] for turn in history):
        raise ValueError("duplicate actual turn execution")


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


def run_case(
    client: BenchmarkClient,
    workspace_id: str,
    library_id: str,
    session_id: str,
    case: BenchmarkCase,
    query_top_k: int,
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
                probe_search=index == len(policies) - 1,
            )
            validate_actual_turn(result, case, session_id, history)
        except Exception as error:  # noqa: BLE001 - retain partial conversation evidence
            if isinstance(error, OrdinaryAttestationError):
                raise
            if not case.preceding_turns and not isinstance(
                error, requests.RequestException
            ):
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
    final["turnExecutions"] = history
    final["conversationHistoryComplete"] = len(history) == len(policies) and not any(
        turn.get("caseExecutionError") for turn in history
    )
    final["conversationLatencyMs"] = round((time.monotonic() - started) * 1000.0, 1)
    failures = [
        f"turn:{turn['caseId']}:{failure}"
        for turn in history[:-1]
        for failure in turn["failedChecks"]
    ]
    if not final["conversationHistoryComplete"]:
        failures.append("conversation_incomplete")
    final["failedChecks"] = list(final["failedChecks"]) + failures
    final["strictCasePass"] = final["strictCasePass"] and not failures
    final["answerPass"] = final["answerPass"] and not failures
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
    probe_search: bool = True,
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
    progress.update(
        {
            "answerLatencyMs": answer_latency_ms,
            "rawEvaluationEvidence": {
                "turnPayload": turn_payload,
                "executionDetail": None,
                "searchPayload": None,
            },
        }
    )
    canonical_turn = canonical_turn_payload(
        turn_payload,
        expected_question=case.question,
        expected_library_id=library_id,
        expected_workspace_id=workspace_id,
    )
    answer_text = canonical_turn["answerText"]
    execution_id = canonical_turn["executionId"]
    progress.update(
        {
            "executionId": execution_id,
            "answer": answer_text,
            "querySessionId": session_id,
        }
    )
    try:
        execution_detail = client.get_json(f"/query/executions/{execution_id}")
    finally:
        # Preserve observed cost even if the detail read fails after a completed turn.
        execution_cost = fetch_execution_cost(
            client, execution_id, execution_detail=turn_payload
        )
        progress["executionCost"] = execution_cost
    progress["rawEvaluationEvidence"]["executionDetail"] = execution_detail
    canonical_detail = canonical_turn_payload(
        execution_detail,
        expected_question=case.question,
        expected_library_id=library_id,
        expected_workspace_id=workspace_id,
    )
    if (
        canonical_detail["executionId"] != execution_id
        or execution_detail["execution"] != turn_payload["execution"]
        or execution_detail["responseTurn"] != turn_payload["responseTurn"]
    ):
        raise ValueError("execution detail belongs to another turn")

    search_started = time.monotonic()
    search_payload = (
        client.post_json(
            f"/knowledge/libraries/{library_id}/search",
            {
                "text": case.search_query,
                "limit": max(RANK_METRIC_SEARCH_LIMIT, query_top_k),
                "chunkHitLimitPerDocument": RANK_METRIC_SEARCH_LIMIT,
                "evidenceSampleLimit": 0,
            },
        )
        if probe_search
        else {"documentHits": []}
    )
    search_latency_ms = round((time.monotonic() - search_started) * 1000.0, 1)
    return {
        **evaluate_execution_detail(case, execution_detail, search_payload=search_payload),
        "surface": "http_query_session",
        "invocationPolicy": "durable_same_conversation",
        "rawEvaluationEvidence": {
            "turnPayload": turn_payload,
            "executionDetail": execution_detail,
            "searchPayload": {
                "workspaceId": workspace_id,
                "libraryId": library_id,
                "queryText": case.search_query,
                "responsePayload": search_payload,
            },
        },
        "searchLatencyMs": search_latency_ms,
        "answerLatencyMs": answer_latency_ms,
        "executionCost": execution_cost,
        "querySessionId": session_id,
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
    verification_pass = verification_state in case.allowed_verification_states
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
        "technicalFactReferenceCount": technical_fact_reference_count,
        "entityReferenceCount": entity_reference_count,
        "relationReferenceCount": relation_reference_count,
        "entityReferences": entity_references,
        "relationReferences": relation_references,
    }


def evaluate_execution_detail(
    case: BenchmarkCase,
    execution_detail: Mapping[str, Any],
    *,
    search_payload: Mapping[str, Any] | None,
) -> dict[str, Any]:
    """Score genuine complete execution evidence independently of transport."""
    canonical = canonical_turn_payload(execution_detail, expected_question=case.question)
    answer_text = canonical["answerText"]
    search_summaries, aggregated_chunk_text, ranked_document_keys, ranked_chunk_texts = (
        summarize_search_hits(
            search_payload if search_payload is not None else {"documentHits": []}
        )
    )
    top_document_title = search_summaries[0]["title"] if search_summaries else None
    top_document_ok = search_payload is not None and (
        not case.expected_documents_contains
        or any(
            lower_text(needle) in lower_text(top_document_title)
            for needle in case.expected_documents_contains
        )
    )
    retrieval_contains_required = search_payload is not None and contains_all(
        aggregated_chunk_text, case.search_required_all
    )
    document_rank_metrics = compute_rank_metrics(
        ranked_document_keys,
        normalize_relevant_keys(case.relevant_documents),
    )
    chunk_rank_metrics = compute_marker_rank_metrics(ranked_chunk_texts, case.relevant_chunks)
    rank_metrics = {
        key: value
        for key, value in {
            "documents": document_rank_metrics,
            "chunks": chunk_rank_metrics,
        }.items()
        if value is not None
    }
    if search_payload is None:
        rank_metrics = {}

    chunk_references = execution_detail.get("chunkReferences", [])
    prepared_segment_references = execution_detail.get("preparedSegmentReferences", [])
    technical_fact_references = execution_detail.get("technicalFactReferences", [])
    entity_references = execution_detail.get("entityReferences", [])
    relation_references = execution_detail.get("relationReferences", [])
    evidence = evaluate_answer_evidence(
        case,
        answer_text=answer_text,
        chunk_reference_count=len(chunk_references),
        prepared_segment_reference_count=len(prepared_segment_references),
        technical_fact_reference_count=len(technical_fact_references),
        entity_references=entity_references,
        relation_references=relation_references,
        verification_state=execution_detail.get("verificationState") or "not_run",
        verification_warnings=execution_detail.get("verificationWarnings", []),
        clarification_required=(execution_detail.get("clarification") or {}).get("required"),
    )
    failed_checks: list[str] = []
    append_failure_if(search_payload is None, failed_checks, "auxiliary_search_unavailable")
    append_failure_if(not top_document_ok, failed_checks, "top_document")
    append_failure_if(not retrieval_contains_required, failed_checks, "retrieval_contains_required")
    failed_checks.extend(evidence["failedChecks"])
    strict_case_pass = (
        search_payload is not None
        and top_document_ok
        and retrieval_contains_required
        and evidence["answerPass"]
        and evidence["graphUsagePass"]
        and evidence["entityReferenceLabelsPass"]
        and evidence["relationReferenceTextPass"]
        and evidence["structuredEvidencePass"]
        and evidence["verificationPass"]
    )

    return {
        **case_metadata(case),
        "casePolicy": asdict(case),
        "topSearchDocumentTitle": top_document_title,
        "topSearchDocumentOk": top_document_ok,
        "retrievalContainsRequired": retrieval_contains_required,
        **evidence,
        "strictCasePass": strict_case_pass,
        "failedChecks": failed_checks,
        "searchResultCount": len(search_summaries),
        "searchResults": search_summaries,
        "rankMetrics": rank_metrics,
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
        "caseId": case.case_id,
        "casePolicy": asdict(case),
        "rawEvaluationEvidence": None,
        "question": case.question,
        "searchQuery": case.search_query,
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
        value = item.get("answerLatencyMs")
        if isinstance(value, bool) or not isinstance(value, (int, float)):
            continue
        latency = float(value)
        if math.isfinite(latency) and latency >= 0.0:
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


def write_json(path: Path, payload: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def append_rank_trend(output_dir: Path, matrix_result: dict[str, Any]) -> None:
    output_dir.mkdir(parents=True, exist_ok=True)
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
    with (output_dir / RANK_TREND_FILE_NAME).open("a", encoding="utf-8") as handle:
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
        suite_paths = [Path(item).resolve() for item in (args.suite or default_suite_paths())]
    except ValueError as error:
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

    suite_payloads = []
    all_documents: list[Path] = []
    missing_paths: list[str] = []
    for suite_path in suite_paths:
        documents, cases, payload = load_suite(suite_path)
        suite_payloads.append((suite_path, documents, cases, payload))
        for document_path in documents:
            if document_path not in all_documents:
                all_documents.append(document_path)
            if not document_path.exists():
                missing_paths.append(str(document_path))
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
        runtime_version = client.get_json("/version")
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
    if not library_id:
        library_name = args.library_name or (
            f"Grounded Benchmark {datetime.now().strftime('%H%M%S')}"
        )
        created_library = create_library(client, args.workspace_id, library_name)
        library_id = created_library["id"]

    uploads = [] if args.skip_upload else upload_documents(client, library_id, all_documents)
    minimum_readable_count = len(all_documents)
    timeline, answer_ready_seconds, quiet_seconds = wait_for_library_state(
        client,
        library_id,
        minimum_readable_count,
        args.poll_interval_seconds,
        args.wait_timeout_seconds,
    )
    if answer_ready_seconds is None or quiet_seconds is None:
        print(
            json.dumps(
                {
                    "error": "benchmark_library_not_ready",
                    "expectedReadableDocumentCount": minimum_readable_count,
                    "lastState": timeline[-1] if timeline else None,
                },
                ensure_ascii=False,
                indent=2,
            ),
            file=sys.stderr,
        )
        return 2

    try:
        server_document_bytes = verify_server_corpus_bytes(
            client,
            library_id,
            all_documents,
        )
    except (RuntimeError, requests.RequestException) as error:
        print(
            json.dumps(
                {"error": "benchmark_corpus_verification_failed", "detail": str(error)},
                ensure_ascii=False,
                indent=2,
            ),
            file=sys.stderr,
        )
        return 2

    library_summary = fetch_library_summary(client, library_id)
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
        if args.output:
            write_json(Path(args.output).resolve(), payload)
        if args.output_dir:
            write_json(Path(args.output_dir).resolve() / "upload.result.json", payload)
        print(json.dumps(payload, ensure_ascii=False, indent=2))
        return 0

    suite_results = []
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
            str(payload.get("suiteId") or suite_path.stem),
        )
        for case in ordered_cases:
            session = create_query_session(client, library_id)
            query_session_ids.append(session["id"])
            try:
                case_results.append(
                    run_case(
                        client,
                        args.workspace_id,
                        library_id,
                        session["id"],
                        case,
                        args.query_top_k,
                    )
                )
            except OrdinaryAttestationError as error:
                print(f"ordinary benchmark aborted: {error}", file=sys.stderr)
                return 2
            except requests.RequestException as error:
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
                "suiteId": payload.get("suiteId"),
                "description": payload.get("description"),
                "path": str(suite_path),
            },
            "strictBlocking": bool(payload.get("strictBlocking", True)),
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

    if args.output:
        write_json(Path(args.output), matrix_result)
    if args.output_dir:
        output_dir = Path(args.output_dir)
        write_json(output_dir / "matrix.result.json", matrix_result)
        for suite_result in suite_results:
            suite_path = Path(suite_result["suite"]["path"])
            write_json(output_dir / f"{suite_path.stem}.result.json", suite_result)
        append_rank_trend(output_dir, matrix_result)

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
