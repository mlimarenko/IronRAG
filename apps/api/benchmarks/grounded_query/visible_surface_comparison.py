#!/usr/bin/env python3
"""Compare preserved visible UI and external MCP receipts against one case set."""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import sys
import urllib.parse
from decimal import Decimal
from pathlib import Path
from typing import Any, Mapping, Sequence
from uuid import UUID

import run_live_benchmark as benchmark

REPOSITORY_ROOT = Path(__file__).resolve().parents[4]
if str(REPOSITORY_ROOT) not in sys.path:
    sys.path.insert(0, str(REPOSITORY_ROOT))

import native_surface_evidence as native  # noqa: E402
from apps.api.benchmarks.lifecycle_state import (  # noqa: E402
    ANSWER_DISPOSITIONS,
    RUNTIME_LIFECYCLE_STATES,
    TURN_REFERENCES,
    VERIFICATION_STATES,
    document_window_bounds,
)

RECEIPT_SCHEMA_VERSION = 1
MANIFEST_KIND = "visible-surface-manifest/1"
COMPARISON_KIND = "visible-surface-comparison/1"
PERFORMANCE_PLAN_KIND = "visible-performance-plan/1"
PERFORMANCE_KIND = "visible-paired-performance/1"
UI_SSE_CLOCK = "ui_monotonic_submit_to_first_useful_dom_sse"
UI_READBACK_CLOCK = "ui_monotonic_submit_to_first_useful_dom_exact_readback"
EXTERNAL_TIMING_SOURCE = "external_mcp_client_primary_call_wall"
MINIMUM_PAIRS_FLOOR = 10
P90_TARGET_RATIO = Decimal("0.75")
SURFACES = ("ui", "external_mcp")
SURFACE_ROLES = {"ui": "ui_parent", "external_mcp": "external_mcp_call"}
STATUS_PRESENT = "present"
STATUS_NONE = "none"
STATUS_ABSENT = "absent"
STATUS_NOT_APPLICABLE = "not_applicable"
EVIDENCE_STATUSES = (STATUS_PRESENT, STATUS_ABSENT, STATUS_NOT_APPLICABLE)
EVENT_STATUSES = (STATUS_PRESENT, STATUS_NONE, STATUS_ABSENT, STATUS_NOT_APPLICABLE)
MAX_RECEIPT_BYTES = 8 * 1024 * 1024
MAX_MANIFEST_BYTES = 2 * 1024 * 1024
MAX_VISIBLE_TEXT_CHARS = 1_000_000
MAX_REFERENCES = 1_000
MAX_PRESERVE_SPANS = 100
MAX_WARNINGS = 100
MAX_EXECUTION_IDS = 1_000
MAX_CASES = 1_000
MAX_LINKS = 2_000
MAX_URL_CHARS = 2_048
MAX_LINK_LABEL_CHARS = 512
MAX_SHORT_STRING = 512
MAX_LONG_STRING = 4_096
CAPTURE_KINDS = {"ui": "ui_dom", "external_mcp": "mcp_content"}
LINK_ORIGINS = {"answer": "answer", "sourcePanel": "source_panel"}
LINK_STATUSES = (STATUS_PRESENT, STATUS_NONE, STATUS_ABSENT)
URL_CREDENTIAL_QUERY_KEYS = frozenset({
    "session", "sessionid", "signature", "sig", "key", "apikey", "accesstoken",
    "refreshtoken", "bearertoken", "token", "password", "secret", "cookie",
    "authorization",
})
FORBIDDEN_PAYLOAD_FIELDS = frozenset({
    "systemprompt", "systeminstruction", "systeminstructions", "messages",
    "conversationmessages", "draft", "drafttext", "draftbody", "invisibletext",
    "hiddentext", "executiondetail", "snapshot", "iterations", "documents",
    "documenttext", "documentbody", "fulltext", "fullcontent", "rawresponse",
    "rawrequest",
})


def sha256_text(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def valid_revision(value: Any) -> bool:
    return (
        isinstance(value, str)
        and len(value) == 40
        and all(character in "0123456789abcdef" for character in value)
    )


def object_fields(value: Any, allowed: set[str], required: set[str], label: str) -> dict:
    if (
        not isinstance(value, dict)
        or not required <= value.keys()
        or value.keys() - allowed
    ):
        raise ValueError(f"invalid {label} fields")
    return value


def require_string(value: Any, label: str, *, maximum: int = MAX_SHORT_STRING) -> str:
    if (
        not isinstance(value, str)
        or not value.strip()
        or len(value) > maximum
    ):
        raise ValueError(f"invalid {label}")
    return value


def optional_string(value: Any, label: str, *, maximum: int = MAX_SHORT_STRING) -> str | None:
    if value is None:
        return None
    return require_string(value, label, maximum=maximum)


def require_bool(value: Any, label: str) -> bool:
    if type(value) is not bool:
        raise ValueError(f"invalid {label}")
    return value


def optional_bool(value: Any, label: str) -> bool | None:
    if value is None:
        return None
    return require_bool(value, label)


def require_nonnegative_int(value: Any, label: str) -> int:
    if type(value) is not int or value < 0:
        raise ValueError(f"invalid {label}")
    return value


def require_nonnegative_number(value: Any, label: str) -> float:
    if (
        type(value) is bool
        or not isinstance(value, (int, float))
        or not math.isfinite(value)
        or value < 0
    ):
        raise ValueError(f"invalid {label}")
    return float(value)


def require_uuid(value: Any, label: str) -> str:
    if not isinstance(value, str) or str(UUID(value)) != value:
        raise ValueError(f"invalid {label}")
    return value


def optional_uuid(value: Any, label: str) -> str | None:
    if value is None:
        return None
    return require_uuid(value, label)


def uuid_list(value: Any, label: str, *, maximum: int = MAX_EXECUTION_IDS) -> list[str]:
    if not isinstance(value, list) or len(value) > maximum:
        raise ValueError(f"invalid {label}")
    identifiers = [require_uuid(item, label) for item in value]
    if len(set(identifiers)) != len(identifiers):
        raise ValueError(f"duplicate {label}")
    return identifiers


def validate_hygiene(value: Any, label: str, depth: int = 0) -> None:
    if depth > native.MAX_JSON_DEPTH:
        raise ValueError(f"{label} nesting exceeds bound")
    if isinstance(value, list):
        for child in value:
            validate_hygiene(child, label, depth + 1)
        return
    if not isinstance(value, dict):
        return
    for key, child in value.items():
        if not isinstance(key, str):
            raise ValueError(f"{label} requires string keys")
        normalized = native.normalized_field_name(key)
        if normalized in native.TRANSPORT_CREDENTIAL_FIELDS:
            raise ValueError(f"{label} contains transport credentials")
        if normalized in FORBIDDEN_PAYLOAD_FIELDS:
            raise ValueError(f"{label} contains a forbidden payload field")
        validate_hygiene(child, label, depth + 1)


def load_json_file(path: Path, maximum: int, label: str) -> tuple[dict, str]:
    raw = path.read_bytes()
    if len(raw) > maximum:
        raise ValueError(f"{label} exceeds byte bound")
    value = json.loads(raw, object_pairs_hook=native.unique_json_object)
    if not isinstance(value, dict):
        raise ValueError(f"{label} must be a JSON object")
    validate_hygiene(value, label)
    return value, hashlib.sha256(raw).hexdigest()


def validate_build(value: Any, label: str) -> dict:
    value = object_fields(value, {"release", "binarySha256"}, {"release", "binarySha256"}, label)
    binary_sha256 = value["binarySha256"]
    if not benchmark.valid_sha256(binary_sha256):
        raise ValueError(f"invalid {label}.binarySha256")
    return {
        "release": require_string(value["release"], f"{label}.release"),
        "binarySha256": binary_sha256,
    }


def validate_scope(value: Any, label: str) -> dict:
    value = object_fields(
        value,
        {"scopeId", "workspaceId", "workspaceStatus", "libraryId", "library"},
        {"scopeId", "workspaceId", "workspaceStatus", "libraryId", "library"},
        label,
    )
    workspace_status = value["workspaceStatus"]
    if workspace_status not in ("present", "absent"):
        raise ValueError(f"invalid {label}.workspaceStatus")
    workspace_id = optional_uuid(value["workspaceId"], f"{label}.workspaceId")
    if (workspace_id is None) != (workspace_status == "absent"):
        raise ValueError(f"inconsistent {label}.workspaceId")
    return {
        "scopeId": optional_uuid(value["scopeId"], f"{label}.scopeId"),
        "workspaceId": workspace_id,
        "workspaceStatus": workspace_status,
        "libraryId": require_uuid(value["libraryId"], f"{label}.libraryId"),
        "library": require_string(value["library"], f"{label}.library"),
    }


def validate_event(value: Any, label: str, key: str, statuses: Sequence[str]) -> dict:
    value = object_fields(value, {"status", key}, {"status", key}, label)
    status = value["status"]
    if status not in statuses:
        raise ValueError(f"invalid {label}.status")
    identifiers = uuid_list(value[key], f"{label}.{key}")
    if status == STATUS_PRESENT and not identifiers:
        raise ValueError(f"{label} requires identifiers")
    if status != STATUS_PRESENT and identifiers:
        raise ValueError(f"{label} identifiers require present status")
    return {"status": status, key: identifiers}


def validate_external_mcp_execution_ids(
    primary: str, visible_execution: str, children: dict, repair: dict, label: str
) -> None:
    if children["status"] != STATUS_NOT_APPLICABLE:
        raise ValueError("external MCP children must be not_applicable")
    repair_ids = repair["executionIds"]
    if repair["status"] == STATUS_PRESENT:
        required_visible, required_origin = repair_ids[-1], "the last repair"
    else:
        required_visible, required_origin = primary, "the primary execution"
    if visible_execution != required_visible:
        raise ValueError(f"{label}.visibleExecutionId must be {required_origin}")
    if primary in repair_ids:
        raise ValueError(f"{label} requires unique execution identifiers")


def validate_execution(value: Any, surface: str, label: str) -> dict:
    value = object_fields(
        value,
        {
            "primaryExecutionId", "visibleExecutionId", "runtimeExecutionId",
            "conversationId", "parentExecutionId", "children", "repair",
        },
        {
            "primaryExecutionId", "visibleExecutionId", "runtimeExecutionId",
            "conversationId", "parentExecutionId", "children", "repair",
        },
        label,
    )
    if value["parentExecutionId"] is not None:
        raise ValueError(f"{label}.parentExecutionId must be null")
    primary = require_uuid(value["primaryExecutionId"], f"{label}.primaryExecutionId")
    visible_execution = require_uuid(
        value["visibleExecutionId"], f"{label}.visibleExecutionId"
    )
    runtime = require_uuid(value["runtimeExecutionId"], f"{label}.runtimeExecutionId")
    conversation = require_uuid(value["conversationId"], f"{label}.conversationId")
    children = validate_event(value["children"], f"{label}.children", "executionIds", EVENT_STATUSES)
    repair = validate_event(value["repair"], f"{label}.repair", "executionIds", EVENT_STATUSES)
    if surface == "external_mcp":
        validate_external_mcp_execution_ids(primary, visible_execution, children, repair, label)
    else:
        if children["status"] == STATUS_NOT_APPLICABLE:
            raise ValueError("UI children cannot be not_applicable")
        if visible_execution != primary:
            raise ValueError(f"{label}.visibleExecutionId must be the primary execution")
        if primary in children["executionIds"]:
            raise ValueError(f"{label} parent cannot be a child")
        child_order = iter(children["executionIds"])
        if not all(any(child == repair_id for child in child_order)
                   for repair_id in repair["executionIds"]):
            raise ValueError(f"{label} repair identifiers must be an ordered subset of children")
    return {
        "primaryExecutionId": primary,
        "visibleExecutionId": visible_execution,
        "runtimeExecutionId": runtime,
        "conversationId": conversation,
        "parentExecutionId": None,
        "children": children,
        "repair": repair,
    }


def execution_id_set(execution: dict) -> set[str]:
    return {
        execution["primaryExecutionId"],
        *execution["children"]["executionIds"],
        *execution["repair"]["executionIds"],
    }


def validate_capture(value: Any, surface: str, label: str) -> dict:
    value = object_fields(
        value, {"status", "kind", "artifactSha256"},
        {"status", "kind", "artifactSha256"}, label,
    )
    status = value["status"]
    if status not in (STATUS_PRESENT, STATUS_ABSENT):
        raise ValueError(f"invalid {label}.status")
    kind = value["kind"]
    artifact_sha256 = value["artifactSha256"]
    if status == STATUS_PRESENT:
        if kind != CAPTURE_KINDS[surface]:
            raise ValueError(f"invalid {label}.kind")
        if not benchmark.valid_sha256(artifact_sha256):
            raise ValueError(f"invalid {label}.artifactSha256")
    elif kind is not None or artifact_sha256 is not None:
        raise ValueError(f"{label} absent capture cannot carry an artifact")
    return {
        "status": status,
        "kind": kind if status == STATUS_PRESENT else None,
        "artifactSha256": artifact_sha256 if status == STATUS_PRESENT else None,
    }


def validate_visible(value: Any, surface: str, label: str) -> dict:
    value = object_fields(
        value, {"status", "text", "sha256", "capture"},
        {"status", "capture"}, label,
    )
    status = value["status"]
    if status not in (STATUS_PRESENT, STATUS_ABSENT):
        raise ValueError(f"invalid {label}.status")
    text = value.get("text")
    text_sha256 = value.get("sha256")
    if status == STATUS_PRESENT:
        if not isinstance(text, str) or not text.strip() or len(text) > MAX_VISIBLE_TEXT_CHARS:
            raise ValueError(f"invalid {label}.text")
        if not benchmark.valid_sha256(text_sha256) or text_sha256 != sha256_text(text):
            raise ValueError(f"invalid {label}.sha256")
    elif text is not None or text_sha256 is not None:
        raise ValueError(f"{label} absent text cannot carry content")
    capture = validate_capture(value["capture"], surface, f"{label}.capture")
    if status == STATUS_ABSENT and capture["status"] == STATUS_PRESENT:
        raise ValueError(f"{label} absent visible text cannot have a capture")
    return {
        "status": status,
        "text": text if status == STATUS_PRESENT else None,
        "sha256": text_sha256 if status == STATUS_PRESENT else None,
        "capture": capture,
    }


def validate_href(value: Any, label: str) -> str:
    href = require_string(value, label, maximum=MAX_URL_CHARS)
    parts = urllib.parse.urlsplit(href)
    if parts.scheme not in ("", "http", "https"):
        raise ValueError(f"unsupported {label} scheme")
    if parts.scheme in ("http", "https") and not parts.netloc:
        raise ValueError(f"invalid {label} authority")
    if parts.scheme == "" and (parts.netloc or not href.startswith("/")):
        raise ValueError(f"{label} must be absolute or root-relative")
    if parts.username is not None or parts.password is not None or "@" in parts.netloc:
        raise ValueError(f"{label} contains userinfo credentials")
    for key, _ in urllib.parse.parse_qsl(parts.query, keep_blank_values=True):
        normalized = native.normalized_field_name(key)
        if (
            normalized in URL_CREDENTIAL_QUERY_KEYS
            or normalized in native.TRANSPORT_CREDENTIAL_FIELDS
        ):
            raise ValueError(f"{label} contains credential query parameters")
    return href


def validate_link_group(value: Any, origin: str, label: str) -> dict:
    value = object_fields(value, {"status", "items"}, {"status", "items"}, label)
    status = value["status"]
    if status not in LINK_STATUSES:
        raise ValueError(f"invalid {label}.status")
    raw_items = value["items"]
    if not isinstance(raw_items, list) or len(raw_items) > MAX_LINKS:
        raise ValueError(f"invalid {label}.items")
    if status == STATUS_PRESENT and not raw_items:
        raise ValueError(f"{label} present status requires items")
    if status != STATUS_PRESENT and raw_items:
        raise ValueError(f"{label} items require present status")
    items = []
    for raw_item in raw_items:
        item = object_fields(
            raw_item, {"origin", "href", "label", "opened"},
            {"origin", "href", "label"}, f"{label}.item",
        )
        if item["origin"] != origin:
            raise ValueError(f"{label}.origin mismatch")
        items.append({
            "origin": origin,
            "href": validate_href(item["href"], f"{label}.href"),
            "label": require_string(
                item["label"], f"{label}.label", maximum=MAX_LINK_LABEL_CHARS
            ),
            "opened": optional_bool(item.get("opened"), f"{label}.opened"),
        })
    return {"status": status, "items": items}


def validate_links(value: Any, label: str) -> dict:
    value = object_fields(
        value, {"answer", "sourcePanel"}, {"answer", "sourcePanel"}, label
    )
    return {
        "answer": validate_link_group(
            value["answer"], LINK_ORIGINS["answer"], f"{label}.answer"
        ),
        "sourcePanel": validate_link_group(
            value["sourcePanel"], LINK_ORIGINS["sourcePanel"], f"{label}.sourcePanel"
        ),
    }


def _reference_identity(item: dict[str, Any], window: bool, label: str) -> dict[str, Any]:
    if window:
        start, end = document_window_bounds(item, label)
        return {
            "documentId": require_uuid(item["documentId"], f"{label}.documentId"),
            "sliceStartOffset": start,
            "sliceEndOffset": end,
        }
    return {
        "id": require_uuid(item["id"], f"{label}.id"),
        "documentId": optional_uuid(item.get("documentId"), f"{label}.documentId"),
    }


def _validate_reference_byte_range(item: dict[str, Any], label: str) -> tuple[Any, Any]:
    byte_start = item.get("byteStart")
    byte_end = item.get("byteEnd")
    if (byte_start is None) != (byte_end is None):
        raise ValueError(f"{label} byte range requires both bounds")
    if byte_start is not None:
        require_nonnegative_int(byte_start, f"{label}.byteStart")
        require_nonnegative_int(byte_end, f"{label}.byteEnd")
        if byte_start >= byte_end:
            raise ValueError(f"invalid {label} byte range")
    return byte_start, byte_end


def validate_reference_item(raw_item: Any, catalog: benchmark.VerifiedCatalog, label: str) -> dict:
    window = isinstance(raw_item, dict) and raw_item.get("kind") == "document_window"
    locator = {"documentId", "sliceStartOffset", "sliceEndOffset"} if window else {"id"}
    item = object_fields(
        raw_item,
        {
            "kind", *locator, "documentId", "revisionId", "sourceId", "textSha256",
            "byteStart", "byteEnd", "label", "entityType", "predicate",
            "normalizedAssertion",
        },
        {"kind", *locator, "revisionId"},
        f"{label}.item",
    )
    kind = item["kind"]
    if not isinstance(kind, str) or kind not in TURN_REFERENCES:
        raise ValueError(f"invalid {label}.kind")
    revision_id = require_uuid(item["revisionId"], f"{label}.revisionId")
    document = catalog.by_revision.get(revision_id)
    if document is None:
        raise ValueError(f"{label} contains a foreign or stale revision")
    identity = _reference_identity(item, window, label)
    document_id = identity["documentId"]
    if kind == "chunk" and document_id is None:
        raise ValueError(f"{label} chunk requires documentId")
    if document_id is not None and document.document_id != document_id:
        raise ValueError(f"{label} contains a foreign or stale document revision pair")
    byte_start, byte_end = _validate_reference_byte_range(item, label)
    text_sha256 = item.get("textSha256")
    if text_sha256 is not None and not benchmark.valid_sha256(text_sha256):
        raise ValueError(f"invalid {label}.textSha256")
    return {
        "kind": kind,
        **identity,
        "revisionId": revision_id,
        "sourceId": optional_string(item.get("sourceId"), f"{label}.sourceId"),
        "textSha256": text_sha256,
        "byteStart": byte_start,
        "byteEnd": byte_end,
        "label": optional_string(item.get("label"), f"{label}.label", maximum=MAX_LONG_STRING),
        "entityType": optional_string(item.get("entityType"), f"{label}.entityType"),
        "predicate": optional_string(item.get("predicate"), f"{label}.predicate", maximum=MAX_LONG_STRING),
        "normalizedAssertion": optional_string(
            item.get("normalizedAssertion"),
            f"{label}.normalizedAssertion",
            maximum=MAX_LONG_STRING,
        ),
    }


def _validate_reference_ranges_status(
    items: list[dict[str, Any]], ranges_status: Any, label: str
) -> None:
    ranges = [item for item in items if item["byteStart"] is not None]
    if ranges_status == STATUS_PRESENT and len(ranges) != len(items):
        raise ValueError(f"{label} declared present ranges but some items lack them")
    if ranges_status in (STATUS_ABSENT, STATUS_NOT_APPLICABLE) and ranges:
        raise ValueError(f"{label} declared missing ranges but some items carry them")
    if not items and ranges_status == STATUS_PRESENT:
        raise ValueError(f"{label} without items cannot declare present ranges")


def validate_references(value: Any, catalog: benchmark.VerifiedCatalog, label: str) -> dict:
    value = object_fields(
        value, {"status", "rangesStatus", "items"}, {"status", "rangesStatus", "items"}, label
    )
    status = value["status"]
    if status not in EVENT_STATUSES:
        raise ValueError(f"invalid {label}.status")
    ranges_status = value["rangesStatus"]
    if ranges_status not in EVIDENCE_STATUSES:
        raise ValueError(f"invalid {label}.rangesStatus")
    raw_items = value["items"]
    if not isinstance(raw_items, list) or len(raw_items) > MAX_REFERENCES:
        raise ValueError(f"invalid {label}.items")
    if (status == STATUS_PRESENT) != bool(raw_items):
        message = (
            f"{label} present status requires items"
            if status == STATUS_PRESENT
            else f"{label} items require present status"
        )
        raise ValueError(message)

    items = []
    owners = {}
    for raw_item in raw_items:
        item = validate_reference_item(raw_item, catalog, label)
        if item["kind"] == "chunk":
            benchmark.register_chunk_owner(
                owners, item["id"], item["documentId"], item["revisionId"]
            )
        items.append(item)

    _validate_reference_ranges_status(items, ranges_status, label)
    # Every reference has a unique catalog revision, even when it omits documentId.
    revisions = dict.fromkeys(item["revisionId"] for item in items)
    if list(revisions) != list(catalog.by_revision):
        raise ValueError(f"{label} catalog differs from the canonical projection")
    return {"status": status, "rangesStatus": ranges_status, "items": items}


def validate_preserve_spans(value: Any, label: str) -> dict:
    value = object_fields(value, {"status", "items"}, {"status", "items"}, label)
    status = value["status"]
    if status not in EVENT_STATUSES:
        raise ValueError(f"invalid {label}.status")
    raw_items = value["items"]
    if not isinstance(raw_items, list) or len(raw_items) > MAX_PRESERVE_SPANS:
        raise ValueError(f"invalid {label}.items")
    items = [
        require_string(item, f"{label}.item", maximum=MAX_LONG_STRING)
        for item in raw_items
    ]
    if len(set(items)) != len(items):
        raise ValueError(f"duplicate {label}.item")
    if status == STATUS_PRESENT and not items:
        raise ValueError(f"{label} present status requires items")
    if status != STATUS_PRESENT and items:
        raise ValueError(f"{label} items require present status")
    return {"status": status, "items": items}


def validate_verification(value: Any, label: str) -> dict:
    value = object_fields(value, {"status", "state"}, {"status"}, label)
    status = value["status"]
    if status not in EVIDENCE_STATUSES:
        raise ValueError(f"invalid {label}.status")
    state = value.get("state")
    if status == STATUS_PRESENT:
        if state not in VERIFICATION_STATES:
            raise ValueError(f"invalid {label}.state")
    elif state is not None:
        raise ValueError(f"{label} absent state cannot carry a value")
    return {"status": status, "state": state if status == STATUS_PRESENT else None}


def validate_readiness(value: Any, label: str) -> dict:
    keys = {
        "status", "turnTransport", "visible", "isError", "lifecycleState",
        "answerDisposition", "finalAnswerReady", "finalizable",
        "clarificationRequired", "completionRequired", "failureCode",
    }
    value = object_fields(value, keys, {"status"}, label)
    status = value["status"]
    if status not in (STATUS_PRESENT, STATUS_ABSENT):
        raise ValueError(f"invalid {label}.status")
    normalized = {
        "status": status,
        "turnTransport": optional_string(value.get("turnTransport"), f"{label}.turnTransport"),
        "visible": optional_bool(value.get("visible"), f"{label}.visible"),
        "isError": optional_bool(value.get("isError"), f"{label}.isError"),
        "lifecycleState": value.get("lifecycleState"),
        "answerDisposition": value.get("answerDisposition"),
        "finalAnswerReady": optional_bool(value.get("finalAnswerReady"), f"{label}.finalAnswerReady"),
        "finalizable": optional_bool(value.get("finalizable"), f"{label}.finalizable"),
        "clarificationRequired": optional_bool(
            value.get("clarificationRequired"), f"{label}.clarificationRequired"
        ),
        "completionRequired": optional_bool(
            value.get("completionRequired"), f"{label}.completionRequired"
        ),
        "failureCode": optional_string(value.get("failureCode"), f"{label}.failureCode"),
    }
    if normalized["lifecycleState"] is not None:
        if normalized["lifecycleState"] not in RUNTIME_LIFECYCLE_STATES:
            raise ValueError(f"invalid {label}.lifecycleState")
    if normalized["answerDisposition"] is not None:
        if normalized["answerDisposition"] not in ANSWER_DISPOSITIONS:
            raise ValueError(f"invalid {label}.answerDisposition")
    if status == STATUS_ABSENT and any(
        normalized[key] is not None
        for key in keys - {"status"}
    ):
        raise ValueError(f"{label} absent status cannot carry fields")
    if status == STATUS_PRESENT and not any(
        normalized[key] is not None for key in keys - {"status"}
    ):
        raise ValueError(f"{label} present status requires at least one field")
    readiness_fields = (
        normalized["lifecycleState"], normalized["answerDisposition"], normalized["finalAnswerReady"],
        normalized["finalizable"], normalized["clarificationRequired"],
        normalized["completionRequired"],
    )
    normalized["ready"] = (
        normalized["lifecycleState"] == "completed"
        and normalized["answerDisposition"] == "factual_ready"
        and normalized["finalAnswerReady"] is True
        and normalized["finalizable"] is True
        and normalized["clarificationRequired"] is False
        and normalized["completionRequired"] is False
        and normalized["failureCode"] is None
    ) if all(field is not None for field in readiness_fields) else None
    return normalized


def validate_latency(value: Any, label: str) -> dict:
    value = object_fields(
        value, {"status", "answerLatencyMs", "source"}, {"status"}, label
    )
    status = value["status"]
    if status not in EVIDENCE_STATUSES:
        raise ValueError(f"invalid {label}.status")
    latency = value.get("answerLatencyMs")
    source = value.get("source")
    if status == STATUS_PRESENT:
        latency = require_nonnegative_number(latency, f"{label}.answerLatencyMs")
        source = require_string(source, f"{label}.source")
    elif latency is not None or source is not None:
        raise ValueError(f"{label} absent status cannot carry a measurement")
    return {
        "status": status,
        "answerLatencyMs": latency if status == STATUS_PRESENT else None,
        "source": source if status == STATUS_PRESENT else None,
    }


def validate_ledger(value: Any, execution_ids: set[str], label: str) -> dict:
    value = object_fields(
        value, {"status", "entrySha256", "executionIds"}, {"status"}, label
    )
    status = value["status"]
    if status not in EVIDENCE_STATUSES:
        raise ValueError(f"invalid {label}.status")
    entry_sha256 = value.get("entrySha256")
    identifiers = uuid_list(value.get("executionIds", []), f"{label}.executionIds")
    if status == STATUS_PRESENT:
        if not benchmark.valid_sha256(entry_sha256):
            raise ValueError(f"invalid {label}.entrySha256")
        if not identifiers or set(identifiers) != execution_ids:
            raise ValueError(f"{label} does not cover the observed executions")
    elif entry_sha256 is not None or identifiers:
        raise ValueError(f"{label} absent status cannot carry ledger evidence")
    return {
        "status": status,
        "entrySha256": entry_sha256 if status == STATUS_PRESENT else None,
        "executionIds": identifiers if status == STATUS_PRESENT else [],
    }


def validate_replay(value: Any, label: str) -> dict:
    return validate_event(value, label, "executionIds", EVENT_STATUSES)


def validate_recovery(value: Any, label: str) -> dict:
    value = object_fields(value, {"status", "requests"}, {"status"}, label)
    status = value["status"]
    if status not in EVENT_STATUSES:
        raise ValueError(f"invalid {label}.status")
    raw_requests = value.get("requests", [])
    if not isinstance(raw_requests, list) or len(raw_requests) > MAX_EXECUTION_IDS:
        raise ValueError(f"invalid {label}.requests")
    requests = [
        require_string(item, f"{label}.request", maximum=MAX_LONG_STRING)
        for item in raw_requests
    ]
    if len(set(requests)) != len(requests):
        raise ValueError(f"duplicate {label}.request")
    if status == STATUS_PRESENT and not requests:
        raise ValueError(f"{label} present status requires requests")
    if status != STATUS_PRESENT and requests:
        raise ValueError(f"{label} requests require present status")
    return {"status": status, "requests": requests}


def validate_lineage(value: Any, execution_ids: set[str], label: str) -> dict:
    value = object_fields(
        value, {"latency", "ledger", "replay", "recovery"},
        {"latency", "ledger", "replay", "recovery"}, label,
    )
    return {
        "latency": validate_latency(value["latency"], f"{label}.latency"),
        "ledger": validate_ledger(value["ledger"], execution_ids, f"{label}.ledger"),
        "replay": validate_replay(value["replay"], f"{label}.replay"),
        "recovery": validate_recovery(value["recovery"], f"{label}.recovery"),
    }


def validate_manifest_capture(
    visible_text_sha256: Any, capture: Any, surface: str, label: str
) -> dict | None:
    if visible_text_sha256 is None:
        if capture is not None:
            raise ValueError(f"{label}.capture requires an expected visible text")
        return None
    if not benchmark.valid_sha256(visible_text_sha256):
        raise ValueError(f"invalid {label}.visibleTextSha256")
    fields = object_fields(
        capture, {"kind", "artifactSha256"}, {"kind", "artifactSha256"}, f"{label}.capture"
    )
    if fields["kind"] != CAPTURE_KINDS[surface]:
        raise ValueError(f"invalid {label}.capture.kind")
    if not benchmark.valid_sha256(fields["artifactSha256"]):
        raise ValueError(f"invalid {label}.capture.artifactSha256")
    return {"kind": fields["kind"], "artifactSha256": fields["artifactSha256"]}


def validate_manifest_surface(
    value: Any, surface: str, label: str
) -> dict:
    value = object_fields(
        value,
        {
            "role", "execution", "verifiedCatalog", "capture", "visibleTextSha256",
            "ledgerSha256", "latencyMs", "latencySource", "replay", "recovery",
        },
        {"role", "execution", "verifiedCatalog", "capture", "visibleTextSha256"},
        label,
    )
    role = value["role"]
    if role != SURFACE_ROLES[surface]:
        raise ValueError(f"invalid {label}.role")
    execution = validate_execution(value["execution"], surface, f"{label}.execution")
    records = value["verifiedCatalog"]
    if not isinstance(records, list) or len(records) > MAX_REFERENCES:
        raise ValueError(f"invalid {label}.verifiedCatalog")
    catalog = benchmark.parse_catalog_documents(records)
    visible_text_sha256 = value["visibleTextSha256"]
    capture = validate_manifest_capture(
        visible_text_sha256, value["capture"], surface, label
    )
    ledger_sha256 = value.get("ledgerSha256")
    if ledger_sha256 is not None and not benchmark.valid_sha256(ledger_sha256):
        raise ValueError(f"invalid {label}.ledgerSha256")
    latency_ms = value.get("latencyMs")
    if latency_ms is not None:
        latency_ms = require_nonnegative_number(latency_ms, f"{label}.latencyMs")
    latency_source = optional_string(value.get("latencySource"), f"{label}.latencySource")
    if latency_source is not None and latency_ms is None:
        raise ValueError(f"{label}.latencySource requires latencyMs")
    replay = validate_replay(value["replay"], f"{label}.replay") if "replay" in value else None
    recovery = (
        validate_recovery(value["recovery"], f"{label}.recovery")
        if "recovery" in value else None
    )
    return {
        "role": role,
        "execution": execution,
        "verifiedCatalog": catalog,
        "capture": capture,
        "visibleTextSha256": visible_text_sha256,
        "ledgerSha256": ledger_sha256,
        "latencyMs": latency_ms,
        "latencySource": latency_source,
        "replay": replay,
        "recovery": recovery,
    }


def validate_manifest_case_identity(
    raw_case: dict, case: benchmark.BenchmarkCase
) -> tuple[str, str]:
    definition_sha256 = raw_case["caseDefinitionSha256"]
    if (
        not benchmark.valid_sha256(definition_sha256)
        or definition_sha256 != benchmark.case_definition_sha256(case)
    ):
        raise ValueError("manifest caseDefinitionSha256 does not match the trusted suite")
    question_sha256 = raw_case["questionSha256"]
    if (
        not benchmark.valid_sha256(question_sha256)
        or question_sha256 != sha256_text(case.question)
    ):
        raise ValueError("manifest questionSha256 does not match the trusted suite")
    return definition_sha256, question_sha256


def validate_manifest_case_surfaces(raw_surfaces: Any) -> dict:
    if not isinstance(raw_surfaces, dict) or not raw_surfaces:
        raise ValueError("manifest case requires surfaces")
    if set(raw_surfaces) - set(SURFACES):
        raise ValueError("manifest contains an unsupported surface")
    surfaces = {
        surface: validate_manifest_surface(
            raw_surfaces[surface], surface, f"manifest.{surface}"
        )
        for surface in raw_surfaces
    }
    identifiers = set()
    for surface in surfaces.values():
        surface_ids = execution_id_set(surface["execution"])
        if identifiers & surface_ids:
            raise ValueError("manifest reuses an execution identifier across surfaces")
        identifiers.update(surface_ids)
    return surfaces


def validate_manifest_case(
    raw_case: Any,
    cases_by_id: Mapping[str, benchmark.BenchmarkCase],
    seen_cases: set[str],
) -> dict:
    raw_case = object_fields(
        raw_case,
        {"caseId", "caseDefinitionSha256", "questionSha256", "scope", "surfaces"},
        {"caseId", "caseDefinitionSha256", "questionSha256", "scope", "surfaces"},
        "manifest.case",
    )
    case_id = require_string(raw_case["caseId"], "manifest.caseId")
    if case_id in seen_cases:
        raise ValueError("duplicate manifest case")
    seen_cases.add(case_id)
    case = cases_by_id.get(case_id)
    if case is None:
        raise ValueError("manifest case does not exist in the trusted suite")
    if case.preceding_turns:
        raise ValueError("visible receipts do not support preceding turns")
    definition_sha256, question_sha256 = validate_manifest_case_identity(raw_case, case)
    return {
        "caseId": case_id,
        "caseDefinitionSha256": definition_sha256,
        "questionSha256": question_sha256,
        "scope": validate_scope(raw_case["scope"], "manifest.scope"),
        "surfaces": validate_manifest_case_surfaces(raw_case["surfaces"]),
    }


def validate_manifest(
    manifest: dict, suite_payload: dict, cases_by_id: Mapping[str, benchmark.BenchmarkCase]
) -> dict:
    manifest = object_fields(
        manifest,
        {"schemaVersion", "kind", "sourceRevision", "build", "suiteId", "caseSetSha256", "cases"},
        {"schemaVersion", "kind", "sourceRevision", "build", "suiteId", "cases"},
        "visible manifest",
    )
    if manifest["schemaVersion"] != RECEIPT_SCHEMA_VERSION:
        raise ValueError("unsupported manifest schema")
    if manifest["kind"] != MANIFEST_KIND:
        raise ValueError("invalid manifest kind")
    if not valid_revision(manifest["sourceRevision"]):
        raise ValueError("invalid manifest sourceRevision")
    build = validate_build(manifest["build"], "manifest.build")
    suite_id = require_string(manifest["suiteId"], "manifest.suiteId")
    suite_payload_id = suite_payload.get("suiteId")
    if not isinstance(suite_payload_id, str) or suite_payload_id != suite_id:
        raise ValueError("manifest suiteId does not match the trusted suite")
    case_set_sha256 = manifest.get("caseSetSha256")
    if case_set_sha256 is not None and not benchmark.valid_sha256(case_set_sha256):
        raise ValueError("invalid manifest.caseSetSha256")
    raw_cases = manifest["cases"]
    if not isinstance(raw_cases, list) or not 0 < len(raw_cases) <= MAX_CASES:
        raise ValueError("invalid manifest cases")

    seen_cases: set[str] = set()
    normalized_cases = [
        validate_manifest_case(raw_case, cases_by_id, seen_cases)
        for raw_case in raw_cases
    ]
    manifest_case_ids = {case["caseId"] for case in normalized_cases}
    if manifest_case_ids != set(cases_by_id):
        raise ValueError("manifest cases must exactly match the trusted suite cases")
    return {
        "schemaVersion": RECEIPT_SCHEMA_VERSION,
        "kind": MANIFEST_KIND,
        "sourceRevision": manifest["sourceRevision"],
        "build": build,
        "suiteId": suite_id,
        "caseSetSha256": case_set_sha256,
        "cases": normalized_cases,
    }


def validate_receipt_identity(
    receipt: dict, manifest: dict, manifest_case: dict, surface: str, expected_surface: dict
) -> None:
    if receipt["schemaVersion"] != RECEIPT_SCHEMA_VERSION:
        raise ValueError("unsupported receipt schema")
    if receipt["surface"] != surface or receipt["role"] != expected_surface["role"]:
        raise ValueError("receipt surface or role mismatch")
    if receipt["suiteId"] != manifest["suiteId"] or receipt["caseId"] != manifest_case["caseId"]:
        raise ValueError("receipt suite or case identity mismatch")
    if receipt["caseDefinitionSha256"] != manifest_case["caseDefinitionSha256"]:
        raise ValueError("receipt caseDefinitionSha256 mismatch")
    if receipt["questionSha256"] != manifest_case["questionSha256"]:
        raise ValueError("receipt questionSha256 mismatch")
    if receipt["sourceRevision"] != manifest["sourceRevision"]:
        raise ValueError("receipt sourceRevision mismatch")


def validate_receipt_lineage_identity(
    receipt: dict, manifest: dict, manifest_case: dict, surface: str, expected_surface: dict
) -> tuple[dict, dict, str | None, dict]:
    build = validate_build(receipt["build"], "receipt.build")
    if build != manifest["build"]:
        raise ValueError("receipt build identity mismatch")
    scope = validate_scope(receipt["scope"], "receipt.scope")
    if scope != manifest_case["scope"]:
        raise ValueError("receipt scope mismatch")
    receipt_case_set = receipt.get("caseSetSha256")
    if receipt_case_set is not None and not benchmark.valid_sha256(receipt_case_set):
        raise ValueError("invalid receipt.caseSetSha256")
    if (
        manifest["caseSetSha256"] is not None
        and receipt_case_set is not None
        and receipt_case_set != manifest["caseSetSha256"]
    ):
        raise ValueError("receipt caseSetSha256 mismatch")
    execution = validate_execution(receipt["execution"], surface, "receipt.execution")
    if execution != expected_surface["execution"]:
        raise ValueError("receipt execution lineage mismatch")
    return build, scope, receipt_case_set, execution


def validate_receipt_visible(value: Any, expected_surface: dict, surface: str) -> dict:
    visible = validate_visible(value, surface, "receipt.visible")
    expected_text_sha256 = expected_surface["visibleTextSha256"]
    if expected_text_sha256 is None:
        if visible["status"] == STATUS_PRESENT:
            raise ValueError("receipt visible text is absent from the trusted manifest")
        return visible
    if visible["status"] != STATUS_PRESENT:
        return visible
    if visible["sha256"] != expected_text_sha256:
        raise ValueError("receipt visible text does not match the trusted manifest")
    if visible["capture"]["status"] != STATUS_PRESENT:
        return visible
    expected_capture = expected_surface["capture"]
    if (
        visible["capture"]["kind"] != expected_capture["kind"]
        or visible["capture"]["artifactSha256"] != expected_capture["artifactSha256"]
    ):
        raise ValueError("receipt capture does not match the trusted manifest")
    return visible


def validate_receipt_warnings(value: Any) -> list[str]:
    if not isinstance(value, list) or len(value) > MAX_WARNINGS:
        raise ValueError("invalid receipt.warnings")
    return [require_string(item, "receipt.warning", maximum=2_000) for item in value]


def validate_receipt_manifest_lineage(lineage: dict, expected_surface: dict) -> None:
    latency = lineage["latency"]
    if expected_surface["latencyMs"] is not None and (
        latency["status"] != STATUS_PRESENT
        or latency["answerLatencyMs"] != expected_surface["latencyMs"]
    ):
        raise ValueError("receipt latency does not match the manifest")
    if expected_surface["latencySource"] is not None and (
        latency["status"] != STATUS_PRESENT
        or latency["source"] != expected_surface["latencySource"]
    ):
        raise ValueError("receipt latency source does not match the manifest")
    ledger = lineage["ledger"]
    if expected_surface["ledgerSha256"] is not None and (
        ledger["status"] != STATUS_PRESENT
        or ledger["entrySha256"] != expected_surface["ledgerSha256"]
    ):
        raise ValueError("receipt ledger does not match the manifest")
    for name in ("replay", "recovery"):
        expected_event = expected_surface[name]
        if expected_event is not None and lineage[name] != expected_event:
            raise ValueError(f"receipt {name} does not match the manifest")


def validate_receipt(
    receipt: dict,
    *,
    manifest: dict,
    manifest_case: dict,
    surface: str,
    expected_surface: dict,
    path_name: str,
    receipt_sha256: str,
) -> dict:
    receipt = object_fields(
        receipt,
        {
            "schemaVersion", "surface", "role", "suiteId", "caseId",
            "caseDefinitionSha256", "questionSha256", "caseSetSha256",
            "sourceRevision", "build", "scope", "execution", "visible",
            "references", "preserveSpans", "verification", "readiness",
            "warnings", "lineage", "links",
        },
        {
            "schemaVersion", "surface", "role", "suiteId", "caseId",
            "caseDefinitionSha256", "questionSha256", "sourceRevision", "build",
            "scope", "execution", "visible", "references", "preserveSpans",
            "verification", "readiness", "warnings", "lineage", "links",
        },
        "visible receipt",
    )
    validate_receipt_identity(receipt, manifest, manifest_case, surface, expected_surface)
    build, scope, receipt_case_set, execution = validate_receipt_lineage_identity(
        receipt, manifest, manifest_case, surface, expected_surface
    )
    visible = validate_receipt_visible(receipt["visible"], expected_surface, surface)
    references = validate_references(
        receipt["references"],
        expected_surface["verifiedCatalog"],
        "receipt.references",
    )
    links = validate_links(receipt["links"], "receipt.links")
    preserve_spans = validate_preserve_spans(receipt["preserveSpans"], "receipt.preserveSpans")
    verification = validate_verification(receipt["verification"], "receipt.verification")
    readiness = validate_readiness(receipt["readiness"], "receipt.readiness")
    warnings = validate_receipt_warnings(receipt["warnings"])
    lineage = validate_lineage(receipt["lineage"], execution_id_set(execution), "receipt.lineage")
    validate_receipt_manifest_lineage(lineage, expected_surface)

    return {
        "surface": surface,
        "role": expected_surface["role"],
        "path": path_name,
        "receiptSha256": receipt_sha256,
        "caseSetSha256": receipt_case_set,
        "sourceRevision": receipt["sourceRevision"],
        "build": build,
        "scope": scope,
        "execution": execution,
        "visible": visible,
        "references": references,
        "verifiedCatalog": expected_surface["verifiedCatalog"],
        "links": links,
        "preserveSpans": preserve_spans,
        "verification": verification,
        "readiness": readiness,
        "warnings": warnings,
        "lineage": lineage,
    }


def link_opening_evidence(links: dict) -> dict:
    """Observed opening of captured link items, addressed by receipt path.

    ``opened`` is the collector's observation for one captured link: ``true`` is
    positive, ``false`` is a failed check and a missing or null value is
    unobserved evidence. A group observed as ``none`` is empty, an ``absent``
    group is an evidence gap, and the observation never proves which revision
    opened.
    """
    failed_checks: list[str] = []
    evidence_gaps: list[str] = []
    captured = 0
    for origin in ("answer", "sourcePanel"):
        group = links[origin]
        if group["status"] == STATUS_ABSENT:
            evidence_gaps.append(f"links.{origin}")
            continue
        for index, item in enumerate(group["items"]):
            path = f"links.{origin}.items[{index}].opened"
            captured += 1
            if item["opened"] is False:
                failed_checks.append(path)
            elif item["opened"] is None:
                evidence_gaps.append(path)
    if failed_checks:
        opening_pass = False
    elif evidence_gaps or not captured:
        opening_pass = None
    else:
        opening_pass = True
    return {
        "pass": opening_pass,
        "failedChecks": failed_checks,
        "evidenceGaps": evidence_gaps,
    }


def readiness_evidence_gaps(readiness: dict) -> list[str]:
    if readiness["status"] != STATUS_PRESENT:
        return ["readiness"]
    gaps = []
    if readiness.get("visible") is False:
        gaps.append("readiness.visible")
    if readiness.get("isError") is True:
        gaps.append("readiness.error")
    return gaps


def surface_evidence_gaps(receipt: dict, link_opening: dict) -> list[str]:
    gaps = []
    if receipt["visible"]["status"] != STATUS_PRESENT:
        gaps.append("visible")
    if receipt["visible"]["capture"]["status"] != STATUS_PRESENT:
        gaps.append("capture")
    gaps.extend(link_opening["evidenceGaps"])
    if receipt["references"]["status"] == STATUS_ABSENT:
        gaps.append("references")
    elif (
        receipt["references"]["status"] == STATUS_PRESENT
        and receipt["references"]["rangesStatus"] == STATUS_ABSENT
    ):
        gaps.append("references.ranges")
    span_status = receipt["preserveSpans"]["status"]
    if span_status == STATUS_ABSENT or (
        receipt["surface"] == "external_mcp" and span_status == STATUS_NOT_APPLICABLE
    ):
        gaps.append("preserveSpans")
    gaps.extend(readiness_evidence_gaps(receipt["readiness"]))
    if receipt["verification"]["status"] == STATUS_ABSENT:
        gaps.append("verification")
    for name in ("latency", "ledger", "replay", "recovery"):
        if receipt["lineage"][name]["status"] == STATUS_ABSENT:
            gaps.append(f"lineage.{name}")
    if receipt["execution"]["children"]["status"] == STATUS_ABSENT:
        gaps.append("execution.children")
    if receipt["execution"]["repair"]["status"] == STATUS_ABSENT:
        gaps.append("execution.repair")
    return gaps


def visible_entity_references(items: list[dict]) -> list[dict]:
    return [
        {"label": item["label"], "entityType": item["entityType"]}
        for item in items if item["kind"] == "entity"
    ]


def visible_relation_references(items: list[dict]) -> list[dict]:
    return [
        {"predicate": item["predicate"], "normalizedAssertion": item["normalizedAssertion"]}
        for item in items if item["kind"] == "relation"
    ]


def absent_visible_evaluation() -> dict:
    return {
        "answerPass": False,
        "answerCompleteness": {"status": "unavailable"},
        "failedChecks": ["visible_absent"],
        "graphUsagePass": False,
        "structuredEvidencePass": False,
        "verificationPass": False,
    }


def evaluate_visible_evidence(
    case: benchmark.BenchmarkCase, receipt: dict
) -> tuple[dict, list[str], list[str], str | None]:
    items = receipt["references"]["items"]
    verification_state = (
        receipt["verification"]["state"]
        if receipt["verification"]["status"] == STATUS_PRESENT else None
    )
    not_evaluated: list[str] = []
    if verification_state is None:
        not_evaluated.append("verification_state")
    clarification_required = (
        receipt["readiness"]["clarificationRequired"]
        if receipt["readiness"]["status"] == STATUS_PRESENT else None
    )
    evaluation = benchmark.evaluate_answer_evidence(
        case,
        answer_text=receipt["visible"]["text"],
        chunk_reference_count=benchmark.count_relevant_chunk_references(
            [
                {"chunkId": item["id"], "documentId": item["documentId"], "revisionId": item["revisionId"]}
                for item in items if item["kind"] == "chunk"
            ],
            case.relevant_documents,
            verified_catalog=receipt["verifiedCatalog"],
        ),
        prepared_segment_reference_count=sum(
            item["kind"] == "prepared_segment" for item in items
        ),
        document_window_reference_count=sum(item["kind"] == "document_window" for item in items),
        technical_fact_reference_count=sum(
            item["kind"] == "technical_fact" for item in items
        ),
        entity_references=visible_entity_references(items),
        relation_references=visible_relation_references(items),
        verification_state=verification_state,
        verification_warnings=[],
        clarification_required=clarification_required,
    )
    return evaluation, list(evaluation["failedChecks"]), not_evaluated, verification_state


def missing_preserve_spans(receipt: dict) -> list[str]:
    if receipt["preserveSpans"]["status"] != STATUS_PRESENT:
        return []
    text = receipt["visible"]["text"]
    return [span for span in receipt["preserveSpans"]["items"] if span not in text]


def surface_status(gaps: list[str], failed_checks: list[str], answer_pass: bool) -> str:
    if gaps:
        return "incomplete"
    if failed_checks or not answer_pass:
        return "failed"
    return "passed"


def evaluate_surface(case: benchmark.BenchmarkCase, receipt: dict) -> dict:
    link_opening = link_opening_evidence(receipt["links"])
    gaps = surface_evidence_gaps(receipt, link_opening)
    not_evaluated: list[str] = []
    missing_spans: list[str] = []
    if receipt["visible"]["status"] == STATUS_PRESENT:
        evaluation, failed_checks, not_evaluated, verification_state = (
            evaluate_visible_evidence(case, receipt)
        )
        if verification_state is None and not evaluation["verificationPass"]:
            if "verification" not in gaps:
                gaps.append("verification")
            failed_checks.remove("verification_state")
        missing_spans = missing_preserve_spans(receipt)
        if missing_spans:
            failed_checks.append("preserve_spans")
    else:
        evaluation = absent_visible_evaluation()
        failed_checks = ["visible_absent"]

    failed_checks.extend(link_opening["failedChecks"])

    answer_pass = bool(evaluation["answerPass"]) and not missing_spans
    status = surface_status(gaps, failed_checks, answer_pass)
    return {
        "surface": receipt["surface"],
        "role": receipt["role"],
        "path": receipt["path"],
        "receiptSha256": receipt["receiptSha256"],
        "caseSetSha256": receipt["caseSetSha256"],
        "sourceRevision": receipt["sourceRevision"],
        "build": receipt["build"],
        "scope": receipt["scope"],
        "execution": receipt["execution"],
        "visibleText": receipt["visible"]["text"],
        "visibleTextSha256": receipt["visible"]["sha256"],
        "capture": receipt["visible"]["capture"],
        "references": receipt["references"],
        "links": receipt["links"],
        "linkOpening": link_opening,
        "preserveSpans": {
            **receipt["preserveSpans"],
            "missing": missing_spans,
            "pass": None if receipt["preserveSpans"]["status"] != STATUS_PRESENT
            else not missing_spans,
        },
        "verification": receipt["verification"],
        "readiness": receipt["readiness"],
        "ready": receipt["readiness"]["ready"],
        "warnings": receipt["warnings"],
        "lineage": receipt["lineage"],
        "answerPass": answer_pass,
        "failedChecks": failed_checks,
        "notEvaluatedChecks": not_evaluated,
        "answerCompleteness": evaluation["answerCompleteness"],
        "graphUsagePass": evaluation["graphUsagePass"],
        "structuredEvidencePass": evaluation["structuredEvidencePass"],
        "verificationPass": evaluation["verificationPass"],
        "evidenceGaps": gaps,
        "status": status,
    }


def present_receipts(
    case_id: str,
    indexed_receipts: Mapping[tuple[str, str], tuple[Path, str, dict]],
) -> dict:
    present = {}
    for surface in SURFACES:
        value = indexed_receipts.get((case_id, surface))
        if value is not None:
            present[surface] = value
    return present


def unexpected_surface_rejections(present: dict, expected_surfaces: dict) -> list[dict]:
    unexpected = sorted(set(present) - set(expected_surfaces))
    if not unexpected:
        return []
    return [{
        "surface": unexpected[0],
        "reason": "receipt surface is absent from the trusted manifest",
    }]


def validate_case_surfaces(
    case: benchmark.BenchmarkCase,
    manifest: dict,
    manifest_case: dict,
    expected_surfaces: dict,
    present: dict,
    rejections: list[dict],
) -> dict[str, dict]:
    surfaces: dict[str, dict] = {}
    for surface in SURFACES:
        if surface not in expected_surfaces:
            continue
        receipt_value = present.get(surface)
        if receipt_value is None:
            continue
        path, receipt_sha256, receipt_payload = receipt_value
        try:
            receipt = validate_receipt(
                receipt_payload,
                manifest=manifest,
                manifest_case=manifest_case,
                surface=surface,
                expected_surface=expected_surfaces[surface],
                path_name=path.name,
                receipt_sha256=receipt_sha256,
            )
        except ValueError as error:
            rejections.append({"surface": surface, "reason": str(error)})
            continue
        surfaces[surface] = evaluate_surface(case, receipt)
    return surfaces


def surface_pairing(surfaces: dict, rejections: list[dict]) -> tuple[dict, list[str]]:
    pairing = {}
    missing_surfaces = []
    rejected = {item["surface"] for item in rejections}
    for surface in SURFACES:
        if surface in surfaces:
            pairing[surface] = "present"
        elif surface in rejected:
            pairing[surface] = "rejected"
        else:
            pairing[surface] = "missing"
            missing_surfaces.append(surface)
    return pairing, missing_surfaces


def case_status(
    rejections: list[dict],
    missing_surfaces: list[str],
    evidence_gaps: list[str],
    surfaces: dict[str, dict],
) -> str:
    if rejections:
        return "rejected"
    if missing_surfaces or evidence_gaps:
        return "incomplete"
    if any(
        result["failedChecks"] or not result["answerPass"]
        for result in surfaces.values()
    ):
        return "failed"
    return "passed"


def paired_surface_agreement(surfaces: dict[str, dict]) -> dict:
    if len(surfaces) != 2:
        return {"status": "unpaired"}
    ui = surfaces["ui"]
    mcp = surfaces["external_mcp"]
    return {
        "status": "paired",
        "sameVisibleTextSha256": (
            ui["visibleTextSha256"] is not None
            and ui["visibleTextSha256"] == mcp["visibleTextSha256"]
        ),
        "sameAnswerPass": ui["answerPass"] == mcp["answerPass"],
        "sameFailedChecks": ui["failedChecks"] == mcp["failedChecks"],
        "answerPass": {"ui": ui["answerPass"], "external_mcp": mcp["answerPass"]},
        "failedChecks": {
            "ui": ui["failedChecks"],
            "external_mcp": mcp["failedChecks"],
        },
    }


def compare_case(
    case: benchmark.BenchmarkCase,
    manifest: dict,
    manifest_case: dict,
    indexed_receipts: Mapping[tuple[str, str], tuple[Path, str, dict]],
) -> dict:
    case_id = case.case_id
    expected_surfaces = manifest_case["surfaces"]
    present = present_receipts(case_id, indexed_receipts)
    rejections = unexpected_surface_rejections(present, expected_surfaces)
    surfaces = validate_case_surfaces(
        case, manifest, manifest_case, expected_surfaces, present, rejections
    )

    pairing, missing_surfaces = surface_pairing(surfaces, rejections)

    evidence_gaps = sorted({
        f"{surface}:{gap}"
        for surface, result in surfaces.items()
        for gap in result["evidenceGaps"]
    })
    status = case_status(rejections, missing_surfaces, evidence_gaps, surfaces)

    return {
        "caseId": case_id,
        "caseDefinitionSha256": manifest_case["caseDefinitionSha256"],
        "questionSha256": manifest_case["questionSha256"],
        "scope": manifest_case["scope"],
        "pairing": pairing,
        "missingSurfaces": missing_surfaces,
        "evidenceGaps": evidence_gaps,
        "rejections": rejections,
        "status": status,
        "comparisonPass": status == "passed",
        "surfaceAgreement": paired_surface_agreement(surfaces),
        "surfaces": surfaces,
    }


def build_comparison(
    cases: Sequence[benchmark.BenchmarkCase],
    suite_payload: dict,
    manifest_path: Path,
    receipts_dir: Path,
) -> dict:
    """Validate one arm and compare its receipts against the trusted suite."""
    manifest_payload, manifest_sha256 = load_json_file(
        manifest_path, MAX_MANIFEST_BYTES, "visible manifest"
    )
    cases_by_id = {case.case_id: case for case in cases}
    manifest = validate_manifest(manifest_payload, suite_payload, cases_by_id)

    if not receipts_dir.is_dir():
        raise ValueError("receipts directory does not exist")
    indexed: dict[tuple[str, str], tuple[Path, str, dict]] = {}
    receipt_hashes = []
    for path in sorted(receipts_dir.glob("*.json")):
        if not path.is_file():
            continue
        payload, receipt_sha256 = load_json_file(path, MAX_RECEIPT_BYTES, "visible receipt")
        case_id = payload.get("caseId")
        surface = payload.get("surface")
        if not isinstance(case_id, str) or not isinstance(surface, str):
            raise ValueError(f"receipt {path.name} lacks caseId or surface")
        if surface not in SURFACES:
            raise ValueError(f"receipt {path.name} has an unsupported surface")
        key = (case_id, surface)
        if key in indexed:
            raise ValueError(f"duplicate receipt for {case_id}/{surface}")
        indexed[key] = (path, receipt_sha256, payload)
        receipt_hashes.append({
            "caseId": case_id,
            "surface": surface,
            "sha256": receipt_sha256,
            "path": path.name,
        })

    manifest_case_ids = {manifest_case["caseId"] for manifest_case in manifest["cases"]}
    unknown_cases = sorted({case_id for case_id, _ in indexed} - manifest_case_ids)
    if unknown_cases:
        raise ValueError("receipts contain cases absent from the trusted manifest")
    case_results = [
        compare_case(
            cases_by_id[manifest_case["caseId"]], manifest, manifest_case, indexed
        )
        for manifest_case in manifest["cases"]
    ]
    summary = {
        "totalCases": len(case_results),
        "pairedCases": sum(
            result["surfaceAgreement"]["status"] == "paired"
            for result in case_results
        ),
        "completePairedCases": sum(
            result["surfaceAgreement"]["status"] == "paired"
            and not result["evidenceGaps"]
            for result in case_results
        ),
        "passedCases": sum(result["status"] == "passed" for result in case_results),
        "failedCases": sum(result["status"] == "failed" for result in case_results),
        "incompleteCases": sum(result["status"] == "incomplete" for result in case_results),
        "rejectedCases": sum(result["status"] == "rejected" for result in case_results),
        "missingSurfaceCounts": {
            surface: sum(
                result["pairing"][surface] == "missing" for result in case_results
            )
            for surface in SURFACES
        },
    }
    summary["allCasesPass"] = (
        summary["totalCases"] > 0
        and summary["passedCases"] == summary["totalCases"]
    )
    return {
        "report": {
            "schemaVersion": RECEIPT_SCHEMA_VERSION,
            "kind": COMPARISON_KIND,
            "sourceRevision": manifest["sourceRevision"],
            "build": manifest["build"],
            "suiteId": manifest["suiteId"],
            "caseSetSha256": manifest["caseSetSha256"],
            "manifestSha256": manifest_sha256,
            "receiptSetSha256": benchmark.stable_json_sha256(sorted(
                receipt_hashes, key=lambda item: (item["caseId"], item["surface"])
            )),
            "policy": {
                "caseDefinitionOwner": (
                    "apps/api/benchmarks/grounded_query/run_live_benchmark.py:"
                    "case_definition_sha256"
                ),
                "evaluator": (
                    "apps/api/benchmarks/grounded_query/run_live_benchmark.py:"
                    "evaluate_answer_evidence"
                ),
                "retrievalChecks": "not_evaluated_on_visible_receipts",
                "linkEvidence": "observed_links_only_not_citation_pass",
                "linkOpening": "collector_observation_not_revision_proof",
                "singleTurnOnly": True,
                "semanticAcceptance": False,
                "independentAcceptance": False,
                "readinessIsNotQuality": True,
                "missingDomReconstruction": "forbidden",
            },
            "cases": case_results,
            "summary": summary,
        },
        "manifest": manifest,
    }


def compare_receipts(
    *, suite_path: Path, manifest_path: Path, receipts_dir: Path
) -> dict:
    _, cases, suite_payload = benchmark.load_suite(suite_path)
    return build_comparison(cases, suite_payload, manifest_path, receipts_dir)["report"]


def validate_plan_identity(payload: dict, suite_payload: dict) -> None:
    version = payload["schemaVersion"]
    if type(version) is not int or version != RECEIPT_SCHEMA_VERSION:
        raise ValueError("unsupported performance plan schema")
    if payload["kind"] != PERFORMANCE_PLAN_KIND:
        raise ValueError("invalid performance plan kind")
    suite_id = require_string(payload["suiteId"], "performance plan.suiteId")
    if suite_payload.get("suiteId") != suite_id:
        raise ValueError("performance plan suiteId does not match the trusted suite")
    if not benchmark.valid_sha256(payload["caseSetSha256"]):
        raise ValueError("invalid performance plan.caseSetSha256")


def validate_plan_arm(label: str, arm: Any) -> dict:
    name = f"performance plan.{label}"
    arm_keys = {"manifestSha256", "requestProfileSha256"}
    arm = object_fields(arm, arm_keys, arm_keys, name)
    for key in sorted(arm_keys):
        if not benchmark.valid_sha256(arm[key]):
            raise ValueError(f"invalid {name}.{key}")
    return arm


def validate_plan_arm_relationship(baseline: dict, candidate: dict) -> None:
    if baseline["manifestSha256"] == candidate["manifestSha256"]:
        raise ValueError("performance plan arms require distinct manifests")
    if baseline["requestProfileSha256"] != candidate["requestProfileSha256"]:
        raise ValueError("performance plan arms require one request profile")


def validate_plan_minimum_pairs(value: Any) -> None:
    names = set(SURFACES)
    minimum = object_fields(value, names, names, "performance plan.minimumPairs")
    for surface, pair_count in minimum.items():
        if type(pair_count) is not int or not MINIMUM_PAIRS_FLOOR <= pair_count <= MAX_CASES:
            raise ValueError(f"invalid performance plan.minimumPairs.{surface}")


def validate_performance_plan(payload: dict, suite_payload: dict) -> dict:
    keys = {
        "schemaVersion", "kind", "suiteId", "caseSetSha256", "baseline",
        "candidate", "minimumPairs", "uiClock",
    }
    payload = object_fields(payload, keys, keys, "performance plan")
    validate_plan_identity(payload, suite_payload)
    baseline = validate_plan_arm("baseline", payload["baseline"])
    candidate = validate_plan_arm("candidate", payload["candidate"])
    validate_plan_arm_relationship(baseline, candidate)
    validate_plan_minimum_pairs(payload["minimumPairs"])
    if payload["uiClock"] not in (UI_SSE_CLOCK, UI_READBACK_CLOCK):
        raise ValueError("invalid performance plan.uiClock")
    return payload


def manifest_slots(manifest: dict) -> dict[tuple[str, str], dict]:
    return {
        (case["caseId"], surface): case["surfaces"][surface]
        for case in manifest["cases"]
        for surface in SURFACES if surface in case["surfaces"]
    }


def validate_cohort_identity(plan: dict, arms: dict) -> None:
    for label, arm in arms.items():
        manifest = arm["manifest"]
        if arm["report"]["manifestSha256"] != plan[label]["manifestSha256"]:
            raise ValueError(f"{label} manifest digest does not match the performance plan")
        if manifest["caseSetSha256"] is None:
            raise ValueError(f"paired performance requires {label} manifest caseSetSha256")
        if manifest["caseSetSha256"] != plan["caseSetSha256"]:
            raise ValueError(
                f"performance plan caseSetSha256 does not match the {label} manifest"
            )


def validate_cohort_distinctness(
    baseline_manifest: dict, candidate_manifest: dict
) -> None:
    if baseline_manifest["sourceRevision"] == candidate_manifest["sourceRevision"]:
        raise ValueError("performance cohort requires distinct source revisions")
    if (
        baseline_manifest["build"]["binarySha256"]
        == candidate_manifest["build"]["binarySha256"]
    ):
        raise ValueError("performance cohort requires distinct binary digests")
    baseline_scopes = {
        case["caseId"]: case["scope"] for case in baseline_manifest["cases"]
    }
    for case in candidate_manifest["cases"]:
        if case["scope"] != baseline_scopes[case["caseId"]]:
            raise ValueError("performance cohort requires identical case scope")


def cohort_slot_identities(slot: dict) -> list[tuple[str, str]]:
    execution = slot["execution"]
    identities = [
        ("query", identity) for identity in sorted(execution_id_set(execution))
    ]
    identities.append(("runtime", execution["runtimeExecutionId"]))
    return identities


def validate_arm_rejection_surfaces(label: str, arm: dict, declared: dict) -> None:
    for case in arm["report"]["cases"]:
        for rejection in case["rejections"]:
            if (case["caseId"], rejection["surface"]) not in declared:
                raise ValueError(
                    f"{label} receipt uses a surface absent from its manifest"
                )


def validate_cohort_owners(label: str, declared: dict, owners: dict) -> None:
    for (case_id, surface), slot in sorted(declared.items()):
        owner = f"{label}:{case_id}/{surface}"
        for family, identity in cohort_slot_identities(slot):
            if (family, identity) in owners:
                raise ValueError(
                    f"performance cohort reuses a {family} execution identity "
                    f"across slots or arms ({owners[(family, identity)]} and {owner})"
                )
            owners[(family, identity)] = owner


def validate_cohort_slots(arms: dict, slots: dict) -> None:
    owners: dict[tuple[str, str], str] = {}
    for label, arm in arms.items():
        declared = slots[label]
        validate_arm_rejection_surfaces(label, arm, declared)
        validate_cohort_owners(label, declared, owners)


def validate_cohort(
    plan: dict, baseline: dict, candidate: dict
) -> tuple[dict, dict]:
    """One pass over arms: cohort identity, declared slots, unique identities."""
    arms = {"baseline": baseline, "candidate": candidate}
    validate_cohort_identity(plan, arms)
    baseline_manifest = arms["baseline"]["manifest"]
    candidate_manifest = arms["candidate"]["manifest"]
    validate_cohort_distinctness(baseline_manifest, candidate_manifest)
    slots = {label: manifest_slots(arm["manifest"]) for label, arm in arms.items()}
    if set(slots["baseline"]) != set(slots["candidate"]):
        raise ValueError("performance cohort requires identical declared slots")
    validate_cohort_slots(arms, slots)
    return slots["baseline"], slots["candidate"]


def missing_arm_evidence(rejection: str | None) -> dict:
    return {
        "elapsedMs": None,
        "surfaceStatus": None,
        "receiptSha256": None,
        "execution": None,
        "evidenceGaps": [],
        "dispositions": [f"rejected:{rejection}" if rejection is not None else "receipt_missing"],
    }


def manifest_timing_dispositions(
    expected_slot: dict, required_source: str
) -> list[str]:
    dispositions = []
    source = expected_slot["latencySource"]
    if source is None:
        dispositions.append("manifest_timing_not_declared")
    elif source != required_source:
        dispositions.append("manifest_timing_source_not_allowed")
    if expected_slot["replay"] != {"status": STATUS_NONE, "executionIds": []}:
        dispositions.append("manifest_replay_not_none")
    return dispositions


def observed_evidence_dispositions(result: dict) -> list[str]:
    dispositions = [f"evidence_gap:{gap}" for gap in result["evidenceGaps"]]
    if result["status"] != "passed":
        dispositions.append(f"surface_not_passed:{result['status']}")
    dispositions.extend(f"failed_check:{check}" for check in result["failedChecks"])
    return dispositions


def timing_dispositions(result: dict) -> tuple[float | None, list[str]]:
    dispositions = []
    elapsed = result["lineage"]["latency"]["answerLatencyMs"]
    if elapsed is None:
        dispositions.append("latency_not_observed")
    elif elapsed <= 0:
        dispositions.append("latency_not_positive")
        elapsed = None
    if result["ready"] is not True:
        dispositions.append("readiness_not_ready")
    return elapsed, dispositions


def ui_recovery_dispositions(
    expected_slot: dict, required_source: str, execution: dict, result: dict
) -> list[str]:
    dispositions = []
    expected_recovery = expected_slot["recovery"]
    if expected_recovery is None or expected_recovery["status"] == STATUS_ABSENT:
        dispositions.append("manifest_recovery_not_declared")
    recovery = result["lineage"]["recovery"]
    if required_source == UI_SSE_CLOCK:
        if recovery["status"] != STATUS_NONE:
            dispositions.append("ui_clock_sse_recovery_not_none")
    elif recovery["status"] != STATUS_PRESENT:
        dispositions.append("ui_clock_readback_recovery_absent")
    elif recovery["requests"] != [f"GET /v1/query/executions/{execution['primaryExecutionId']}"]:
        dispositions.append("ui_clock_readback_target_mismatch")
    return dispositions


def pair_arm_evidence(
    case_result: dict, surface: str, expected_slot: dict, required_source: str
) -> dict:
    """One arm's declared timing and observed dispositions for one slot."""
    result = case_result["surfaces"].get(surface)
    rejection = next(
        (item["reason"] for item in case_result["rejections"] if item["surface"] == surface),
        None,
    )
    if result is None:
        return missing_arm_evidence(rejection)

    execution = result["execution"]
    elapsed, timing = timing_dispositions(result)
    dispositions = manifest_timing_dispositions(expected_slot, required_source)
    dispositions.extend(observed_evidence_dispositions(result))
    dispositions.extend(timing)
    if surface == "ui":
        dispositions.extend(
            ui_recovery_dispositions(expected_slot, required_source, execution, result)
        )
    elif execution["visibleExecutionId"] != execution["primaryExecutionId"]:
        dispositions.append("external_primary_does_not_own_visible_answer")
    return {
        "elapsedMs": elapsed,
        "surfaceStatus": result["status"],
        "receiptSha256": result["receiptSha256"],
        "execution": {
            "primaryExecutionId": execution["primaryExecutionId"],
            "visibleExecutionId": execution["visibleExecutionId"],
            "runtimeExecutionId": execution["runtimeExecutionId"],
            "repairExecutionIds": list(execution["repair"]["executionIds"]),
        },
        "evidenceGaps": list(result["evidenceGaps"]),
        "dispositions": dispositions,
    }


def performance_pairs(
    candidate_slots: dict, arm_cases: dict, slots: dict, sources: dict
) -> list[dict]:
    pairs = []
    for case_id, surface in candidate_slots:
        arms = {
            label: pair_arm_evidence(
                cases[case_id], surface, slots[label][(case_id, surface)], sources[surface]
            )
            for label, cases in arm_cases.items()
        }
        reasons = [
            f"{label}:{reason}"
            for label, arm in arms.items()
            for reason in arm["dispositions"]
        ]
        pair = {
            "pairId": f"{case_id}:{surface}",
            "caseId": case_id,
            "surface": surface,
            "status": "excluded" if reasons else "usable",
            **arms,
        }
        if reasons:
            pair["exclusionReasons"] = reasons
        pairs.append(pair)
    return pairs


def performance_percentiles(usable: list[dict]) -> tuple[float, float]:
    baseline_p90 = benchmark.nearest_rank_percentile(
        [pair["baseline"]["elapsedMs"] for pair in usable], 90
    )
    candidate_p90 = benchmark.nearest_rank_percentile(
        [pair["candidate"]["elapsedMs"] for pair in usable], 90
    )
    return baseline_p90, candidate_p90


def performance_gate(baseline_p90: float, candidate_p90: float) -> str:
    within = (
        Decimal(str(candidate_p90)) <= Decimal(str(baseline_p90)) * P90_TARGET_RATIO
    )
    return "passed" if within else "failed"


def surface_performance_summary(
    pairs: list[dict], surface: str, minimum: int
) -> dict:
    expected = [pair for pair in pairs if pair["surface"] == surface]
    usable = [pair for pair in expected if pair["status"] == "usable"]
    summary = {
        "expectedPairs": len(expected),
        "usablePairs": len(usable),
        "excludedPairs": len(expected) - len(usable),
        "minimumPairs": minimum,
        "baselineP90": None,
        "candidateP90": None,
        "gate": "incomplete",
    }
    if len(usable) == len(expected) and len(expected) >= minimum:
        baseline_p90, candidate_p90 = performance_percentiles(usable)
        if not baseline_p90 or not candidate_p90:
            summary["belowResolution"] = True
        else:
            summary["baselineP90"] = baseline_p90
            summary["candidateP90"] = candidate_p90
            summary["gate"] = performance_gate(baseline_p90, candidate_p90)
    return summary


def performance_verdict(gates: list[str]) -> str:
    if "incomplete" in gates:
        return "incomplete"
    if "failed" in gates:
        return "regression"
    return "passed"


def build_performance_section(
    *, plan: dict, plan_sha256: str, baseline: dict, candidate: dict
) -> dict:
    baseline_slots, candidate_slots = validate_cohort(plan, baseline, candidate)
    reports = {"baseline": baseline["report"], "candidate": candidate["report"]}
    arm_cases = {
        label: {case["caseId"]: case for case in report["cases"]}
        for label, report in reports.items()
    }
    slots = {"baseline": baseline_slots, "candidate": candidate_slots}
    sources = {"ui": plan["uiClock"], "external_mcp": EXTERNAL_TIMING_SOURCE}
    pairs = performance_pairs(candidate_slots, arm_cases, slots, sources)

    surfaces_summary = {
        surface: surface_performance_summary(
            pairs, surface, plan["minimumPairs"][surface]
        )
        for surface in SURFACES
    }

    gates = [summary["gate"] for summary in surfaces_summary.values()]
    verdict = performance_verdict(gates)
    return {
        "schemaVersion": RECEIPT_SCHEMA_VERSION,
        "kind": PERFORMANCE_KIND,
        "planSha256": plan_sha256,
        "suiteId": plan["suiteId"],
        "caseSetSha256": plan["caseSetSha256"],
        "timingSources": sources,
        "requestProfileSha256": plan["baseline"]["requestProfileSha256"],
        "arms": {
            label: {
                key: report[key]
                for key in ("manifestSha256", "receiptSetSha256", "sourceRevision", "build")
            }
            for label, report in reports.items()
        },
        "pairs": pairs,
        "surfaces": surfaces_summary,
        "verdict": verdict,
        "gatesPass": set(gates) == {"passed"},
        "policy": {
            "percentile": "nearest_rank_per_surface_single_clock",
            "gate": "candidate_p90 <= 0.75 * baseline_p90",
            "replayInference": "no_cache_state_inferred_from_no_result_replay",
            "independentAcceptance": False,
        },
    }


def compare_performance(
    *,
    suite_path: Path,
    plan_path: Path,
    baseline_manifest_path: Path,
    baseline_receipts_dir: Path,
    manifest_path: Path,
    receipts_dir: Path,
) -> dict:
    """Validate both arms against one suite and gate the paired p90 section."""
    plan_payload, plan_sha256 = load_json_file(
        plan_path, MAX_MANIFEST_BYTES, "performance plan"
    )
    _, cases, suite_payload = benchmark.load_suite(suite_path)
    plan = validate_performance_plan(plan_payload, suite_payload)
    baseline = build_comparison(
        cases, suite_payload, baseline_manifest_path, baseline_receipts_dir
    )
    candidate = build_comparison(cases, suite_payload, manifest_path, receipts_dir)
    report = dict(candidate["report"])
    report["performance"] = build_performance_section(
        plan=plan, plan_sha256=plan_sha256, baseline=baseline, candidate=candidate
    )
    return report


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--receipts", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--performance-plan", type=Path)
    parser.add_argument("--baseline-manifest", type=Path)
    parser.add_argument("--baseline-receipts", type=Path)
    args = parser.parse_args(argv)
    performance_arguments = (
        args.performance_plan, args.baseline_manifest, args.baseline_receipts
    )
    paired = all(argument is not None for argument in performance_arguments)
    if not paired and any(argument is not None for argument in performance_arguments):
        parser.error(
            "--performance-plan, --baseline-manifest and --baseline-receipts must be supplied together"
        )
    if paired:
        result = compare_performance(
            suite_path=args.suite,
            plan_path=args.performance_plan,
            baseline_manifest_path=args.baseline_manifest,
            baseline_receipts_dir=args.baseline_receipts,
            manifest_path=args.manifest,
            receipts_dir=args.receipts,
        )
    else:
        result = compare_receipts(
            suite_path=args.suite,
            manifest_path=args.manifest,
            receipts_dir=args.receipts,
        )
    args.output.write_text(
        json.dumps(result, ensure_ascii=False, indent=2, allow_nan=False) + "\n"
    )
    if paired:
        performance = result["performance"]
        surfaces = performance["surfaces"]
        print(
            "paired visible performance: "
            + ", ".join(
                f"{surface} {surfaces[surface]['usablePairs']}"
                f"/{surfaces[surface]['expectedPairs']} pairs"
                f" {surfaces[surface]['gate']}"
                for surface in SURFACES
            )
            + f"; verdict={performance['verdict']}; output={args.output}"
        )
        return 0 if performance["gatesPass"] else 1
    summary = result["summary"]
    print(
        "visible surface comparison: "
        f"{summary['passedCases']}/{summary['totalCases']} passed, "
        f"{summary['incompleteCases']} incomplete, "
        f"{summary['failedCases']} failed, "
        f"{summary['rejectedCases']} rejected; output={args.output}"
    )
    return 0 if summary["allCasesPass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
