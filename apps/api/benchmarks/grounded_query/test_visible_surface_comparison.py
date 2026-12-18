from __future__ import annotations

import contextlib
import copy
import hashlib
import io
import json
import subprocess
import sys
import tempfile
import unittest
from itertools import combinations
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import run_live_benchmark as benchmark  # noqa: E402
import visible_surface_comparison as comparison  # noqa: E402


SOURCE_REVISION = "a" * 40
BUILD = {"release": "test-release", "binarySha256": "b" * 64}
CASE_SET_SHA256 = "c" * 64
LEDGER_SHA256 = "d" * 64
SCOPE = {
    "scopeId": "00000000-0000-4000-8000-000000000010",
    "workspaceId": None,
    "workspaceStatus": "absent",
    "libraryId": "00000000-0000-4000-8000-000000000011",
    "library": "ide/test",
}
REVISION_ID = "00000000-0000-4000-8000-000000000020"
CAPTURE_SHA256 = {"ui": "1" * 64, "external_mcp": "2" * 64}
SOURCE_HREF = (
    "/v1/content/documents/00000000-0000-4000-8000-000000000041/source"
    "?revisionId=" + REVISION_ID
)


def uuid_value(number: int) -> str:
    return f"00000000-0000-4000-8000-{number:012d}"


def catalog_record() -> dict:
    return {"documentId": uuid_value(41), "revisionId": REVISION_ID,
            "fileName": "guide.md", "ambiguousFileName": False}


def catalog() -> benchmark.VerifiedCatalog:
    return benchmark.parse_catalog_documents([catalog_record()])


def sha256_text(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def execution_for(
    surface: str, number: int, *, repair_ids: list[str] | None = None
) -> dict:
    children = (
        {"status": "present", "executionIds": [uuid_value(number + 1), *(repair_ids or [])]}
        if surface == "ui"
        else {"status": "not_applicable", "executionIds": []}
    )
    repair = (
        {"status": "present", "executionIds": list(repair_ids)}
        if repair_ids else {"status": "none", "executionIds": []}
    )
    return {
        "primaryExecutionId": uuid_value(number),
        "visibleExecutionId": (
            repair_ids[-1] if surface == "external_mcp" and repair_ids else uuid_value(number)
        ),
        "runtimeExecutionId": uuid_value(number + 2),
        "conversationId": uuid_value(number + 3),
        "parentExecutionId": None,
        "children": children,
        "repair": repair,
    }


def expected_surface(
    surface: str,
    number: int,
    *,
    lineage: bool = True,
    visible_text: str = "answer",
    repair_ids: list[str] | None = None,
    latency_ms: float | None = None,
    latency_source: str | None = None,
) -> dict:
    value = {
        "role": comparison.SURFACE_ROLES[surface],
        "execution": execution_for(surface, number, repair_ids=repair_ids),
        "verifiedCatalog": [catalog_record()],
        "capture": {
            "kind": comparison.CAPTURE_KINDS[surface],
            "artifactSha256": CAPTURE_SHA256[surface],
        },
        "visibleTextSha256": sha256_text(visible_text),
    }
    if lineage:
        value.update({
            "latencyMs": 123.0 if latency_ms is None else latency_ms,
            "ledgerSha256": LEDGER_SHA256,
            "replay": {"status": "none", "executionIds": []},
            "recovery": {"status": "none", "requests": []},
        })
        if latency_source is not None:
            value["latencySource"] = latency_source
    return value


def receipt_for(
    case,
    surface: str,
    expected: dict,
    *,
    text: str = "answer",
    capture_status: str = "present",
    visible_status: str = "present",
    preset_references: dict | None = None,
    preset_lineage: dict | None = None,
    preset_links: dict | None = None,
) -> dict:
    execution = copy.deepcopy(expected["execution"])
    if capture_status == "present":
        capture = {
            "status": "present",
            "kind": comparison.CAPTURE_KINDS[surface],
            "artifactSha256": CAPTURE_SHA256[surface],
        }
    else:
        capture = {"status": "absent", "kind": None, "artifactSha256": None}
    if visible_status == "absent":
        capture = {"status": "absent", "kind": None, "artifactSha256": None}
    if preset_references is None:
        item = {
            "kind": "chunk",
            "id": uuid_value(40),
            "documentId": uuid_value(41),
            "revisionId": REVISION_ID,
            "sourceId": "s_" + "e" * 64,
            "textSha256": "f" * 64,
            "byteStart": 0 if surface == "ui" else None,
            "byteEnd": 6 if surface == "ui" else None,
        }
        preset_references = {
            "status": "present",
            "rangesStatus": "present" if surface == "ui" else "not_applicable",
            "items": [item],
        }
    if preset_links is None:
        preset_links = {
            "answer": {"status": "none", "items": []},
            "sourcePanel": {
                "status": "present" if surface == "ui" else "none",
                "items": (
                    [{
                        "origin": "source_panel",
                        "href": SOURCE_HREF,
                        "label": "Открыть исходный документ",
                        "opened": True,
                    }]
                    if surface == "ui" else []
                ),
            },
        }
    execution_ids = list(dict.fromkeys(
        [execution["primaryExecutionId"], *execution["children"]["executionIds"],
         *execution["repair"]["executionIds"]]
    ))
    manifest_latency = expected.get("latencyMs")
    manifest_source = expected.get("latencySource")
    lineage = {
        "latency": {
            "status": "present",
            "answerLatencyMs": 123.0 if manifest_latency is None else manifest_latency,
            "source": "baseline" if manifest_source is None else manifest_source,
        },
        "ledger": {
            "status": "present",
            "entrySha256": LEDGER_SHA256,
            "executionIds": execution_ids,
        },
        "replay": {"status": "none", "executionIds": []},
        "recovery": {"status": "none", "requests": []},
    }
    if preset_lineage:
        lineage.update(preset_lineage)
    spans = ["answer"] if "answer" in text else []
    return {
        "schemaVersion": 1,
        "surface": surface,
        "role": expected["role"],
        "suiteId": "visible-test",
        "caseId": case.case_id,
        "caseDefinitionSha256": benchmark.case_definition_sha256(case),
        "questionSha256": sha256_text(case.question),
        "caseSetSha256": CASE_SET_SHA256,
        "sourceRevision": SOURCE_REVISION,
        "build": copy.deepcopy(BUILD),
        "scope": copy.deepcopy(SCOPE),
        "execution": execution,
        "visible": {
            "status": visible_status,
            "text": text if visible_status == "present" else None,
            "sha256": sha256_text(text) if visible_status == "present" else None,
            "capture": capture,
        },
        "references": preset_references,
        "links": copy.deepcopy(preset_links),
        "preserveSpans": {
            "status": "present" if spans else "none",
            "items": spans,
        },
        "verification": {"status": "present", "state": "verified"},
        "readiness": {
            "status": "present",
            "turnTransport": "completed",
            "visible": True,
            "isError": False,
            "lifecycleState": "completed",
            "answerDisposition": "factual_ready",
            "finalAnswerReady": True,
            "finalizable": True,
            "clarificationRequired": False,
            "completionRequired": False,
            "failureCode": None,
        },
        "warnings": ["source coverage is partial"],
        "lineage": lineage,
    }


def manifest_for(case, surfaces: dict[str, dict]) -> dict:
    return {
        "schemaVersion": 1,
        "kind": comparison.MANIFEST_KIND,
        "sourceRevision": SOURCE_REVISION,
        "build": copy.deepcopy(BUILD),
        "suiteId": "visible-test",
        "caseSetSha256": CASE_SET_SHA256,
        "cases": [{
            "caseId": case.case_id,
            "caseDefinitionSha256": benchmark.case_definition_sha256(case),
            "questionSha256": sha256_text(case.question),
            "scope": copy.deepcopy(SCOPE),
            "surfaces": surfaces,
        }],
    }


class VisibleSurfaceComparisonTests(unittest.TestCase):
    def load_case(self, **policy):
        with tempfile.TemporaryDirectory() as directory:
            suite = Path(directory) / "suite.json"
            suite.write_text(json.dumps({
                "suiteId": "visible-test",
                "documents": [],
                "cases": [{"id": "paired", "question": "What is required?", **policy}],
            }), encoding="utf-8")
            return benchmark.load_suite(suite)[1][0]

    def write_inputs(
        self, directory: Path, manifest: dict, receipts: list[dict], case=None
    ):
        suite = Path(directory) / "suite.json"
        case_payload = {
            "id": case.case_id if case is not None else "paired",
            "question": case.question if case is not None else "What is required?",
            "answerRequiredAll": case.answer_required_all if case is not None else ["answer"],
        }
        suite.write_text(json.dumps({
            "suiteId": "visible-test",
            "documents": [],
            "cases": [case_payload],
        }), encoding="utf-8")
        manifest_path = Path(directory) / "manifest.json"
        manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
        receipts_dir = Path(directory) / "receipts"
        receipts_dir.mkdir()
        for index, receipt in enumerate(receipts):
            (receipts_dir / f"receipt-{index}.json").write_text(
                json.dumps(receipt), encoding="utf-8"
            )
        return suite, manifest_path, receipts_dir

    def compare(self, directory: Path, manifest: dict, receipts: list[dict], case=None):
        suite, manifest_path, receipts_dir = self.write_inputs(
            directory, manifest, receipts, case
        )
        return comparison.compare_receipts(
            suite_path=suite, manifest_path=manifest_path, receipts_dir=receipts_dir
        )

    def test_paired_ui_and_external_mcp_share_one_case_definition(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {
            "ui": expected_surface("ui", 1),
            "external_mcp": expected_surface("external_mcp", 10),
        }
        manifest = manifest_for(case, surfaces)
        receipts = [
            receipt_for(case, "ui", surfaces["ui"]),
            receipt_for(case, "external_mcp", surfaces["external_mcp"]),
        ]
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest, receipts)
        self.assertTrue(result["summary"]["allCasesPass"])
        case_result = result["cases"][0]
        self.assertEqual(case_result["status"], "passed")
        self.assertTrue(case_result["comparisonPass"])
        self.assertEqual(case_result["surfaceAgreement"]["status"], "paired")
        self.assertTrue(case_result["surfaceAgreement"]["sameVisibleTextSha256"])
        self.assertEqual(case_result["caseDefinitionSha256"], manifest["cases"][0]["caseDefinitionSha256"])
        ui = case_result["surfaces"]["ui"]
        self.assertEqual(ui["visibleTextSha256"], sha256_text("answer"))
        self.assertEqual(ui["capture"]["kind"], "ui_dom")
        self.assertEqual(ui["capture"]["artifactSha256"], CAPTURE_SHA256["ui"])
        self.assertIsNone(ui["scope"]["workspaceId"])
        self.assertEqual(ui["scope"]["workspaceStatus"], "absent")
        self.assertEqual(ui["references"]["items"][0]["byteStart"], 0)
        self.assertEqual(ui["links"]["sourcePanel"]["items"][0]["href"], SOURCE_HREF)
        self.assertEqual(ui["links"]["sourcePanel"]["items"][0]["label"], "Открыть исходный документ")
        self.assertTrue(ui["links"]["sourcePanel"]["items"][0]["opened"])
        self.assertEqual(
            ui["linkOpening"],
            {
                "pass": True,
                "failedChecks": [],
                "evidenceGaps": [],
            },
        )
        self.assertEqual(ui["links"]["answer"]["status"], "none")
        self.assertEqual(ui["preserveSpans"]["missing"], [])
        self.assertTrue(ui["ready"])
        self.assertTrue(ui["answerPass"])
        self.assertFalse(result["policy"]["semanticAcceptance"])
        self.assertTrue(result["policy"]["readinessIsNotQuality"])
        self.assertEqual(result["policy"]["retrievalChecks"], "not_evaluated_on_visible_receipts")

    def test_missing_external_mcp_is_incomplete_not_pass(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {"ui": expected_surface("ui", 1)}
        manifest = manifest_for(case, surfaces)
        receipt = receipt_for(case, "ui", surfaces["ui"])
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest, [receipt])
        case_result = result["cases"][0]
        self.assertEqual(case_result["status"], "incomplete")
        self.assertFalse(case_result["comparisonPass"])
        self.assertEqual(case_result["missingSurfaces"], ["external_mcp"])
        self.assertEqual(case_result["pairing"], {"ui": "present", "external_mcp": "missing"})
        self.assertEqual(result["summary"]["incompleteCases"], 1)
        self.assertFalse(result["summary"]["allCasesPass"])

    def test_ui_child_cannot_be_external_mcp(self):
        case = self.load_case(answerRequiredAll=["answer"])
        expected = expected_surface("external_mcp", 10)
        manifest = manifest_for(case, {"external_mcp": expected})
        child = receipt_for(case, "external_mcp", expected)
        child["role"] = "ui_parent"
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest, [child])
        case_result = result["cases"][0]
        self.assertEqual(case_result["status"], "rejected")
        self.assertEqual(case_result["rejections"][0]["surface"], "external_mcp")
        self.assertFalse(case_result["comparisonPass"])

    def test_parent_execution_id_rejects_ui_child(self):
        case = self.load_case(answerRequiredAll=["answer"])
        expected = expected_surface("external_mcp", 10)
        manifest = manifest_for(case, {"external_mcp": expected})
        child = receipt_for(case, "external_mcp", expected)
        child["execution"]["parentExecutionId"] = uuid_value(99)
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest, [child])
        self.assertEqual(result["cases"][0]["status"], "rejected")

    def test_foreign_execution_id_and_revision_are_rejected(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {
            "ui": expected_surface("ui", 1),
            "external_mcp": expected_surface("external_mcp", 10),
        }
        manifest = manifest_for(case, surfaces)
        stale = receipt_for(case, "ui", surfaces["ui"])
        stale["execution"]["primaryExecutionId"] = uuid_value(99)
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(
                Path(directory), manifest,
                [stale, receipt_for(case, "external_mcp", surfaces["external_mcp"])],
            )
        case_result = result["cases"][0]
        self.assertEqual(case_result["status"], "rejected")
        self.assertFalse(case_result["comparisonPass"])
        self.assertEqual(case_result["pairing"]["ui"], "rejected")

        foreign = receipt_for(case, "ui", surfaces["ui"])
        foreign["references"]["items"][0]["revisionId"] = uuid_value(98)
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(
                Path(directory), manifest,
                [foreign, receipt_for(case, "external_mcp", surfaces["external_mcp"])],
            )
        self.assertEqual(result["cases"][0]["status"], "rejected")

    def test_same_chunk_cannot_belong_to_two_trusted_documents(self):
        case = self.load_case(answerRequiredAll=["answer"])
        expected = expected_surface("ui", 1)
        other = {"documentId": uuid_value(98), "revisionId": uuid_value(99)}
        expected["verifiedCatalog"].append(
            {**other, "fileName": "second.md", "ambiguousFileName": False}
        )
        for status in ("present", "absent"):
            if status == "absent":
                expected.update(visibleTextSha256=None, capture=None)
            manifest = manifest_for(case, {"ui": expected})
            receipt = receipt_for(case, "ui", expected, visible_status=status)
            items = receipt["references"]["items"]
            items.append({**items[0], **other})
            with self.subTest(status=status), tempfile.TemporaryDirectory() as directory:
                result = self.compare(Path(directory), manifest, [receipt])
                self.assertEqual(result["cases"][0]["pairing"]["ui"], "rejected")
                self.assertIn("same chunk", result["cases"][0]["rejections"][0]["reason"])

    def test_catalog_matches_first_reference_order_including_revision_only_items(self):
        first = catalog_record()
        second = {
            "documentId": uuid_value(98), "revisionId": uuid_value(99),
            "fileName": "second.md", "ambiguousFileName": False,
        }
        chunk = {
            "kind": "chunk", "id": uuid_value(40), "documentId": first["documentId"],
            "revisionId": first["revisionId"],
        }
        entity = {"kind": "entity", "id": uuid_value(42), "revisionId": second["revisionId"]}
        trusted = benchmark.parse_catalog_documents([first, second])
        refs = {"status": "present", "rangesStatus": "absent", "items": [chunk, entity, chunk]}
        validated = comparison.validate_references(refs, trusted, "references")
        self.assertIsNone(validated["items"][1]["documentId"])
        for items in ([chunk], [entity, chunk]):
            with self.subTest(items=items), self.assertRaisesRegex(ValueError, "canonical projection"):
                comparison.validate_references({**refs, "items": items}, trusted, "references")

    def test_references_validate_each_item(self):
        case = self.load_case(answerRequiredAll=["answer"])
        references = receipt_for(case, "ui", expected_surface("ui", 1))["references"]
        first = references["items"][0]
        second = {**first, "id": uuid_value(42)}
        validated = comparison.validate_references(
            {**references, "items": [first, second]}, catalog(), "receipt.references"
        )
        self.assertEqual([item["id"] for item in validated["items"]], [first["id"], second["id"]])

        for changes, reason in (
            ({"kind": "unknown"}, "invalid receipt.references.kind"),
            ({"revisionId": uuid_value(98)}, "foreign or stale revision"),
            ({"byteEnd": None}, "byte range requires both bounds"),
            ({"byteStart": -1}, "invalid receipt.references.byteStart"),
            ({"byteEnd": 0}, "invalid receipt.references byte range"),
            ({"textSha256": "invalid"}, "invalid receipt.references.textSha256"),
        ):
            candidate = {**references, "items": [first, {**second, **changes}]}
            with self.subTest(changes=changes), self.assertRaisesRegex(ValueError, reason):
                comparison.validate_references(candidate, catalog(), "receipt.references")

    def test_window_identity_uses_document_and_scalar_range_not_chunk_id_or_bytes(self):
        case = self.load_case(minChunkReferenceCount=1)
        receipt = receipt_for(case, "external_mcp", expected_surface("external_mcp", 1))
        window = {
            "kind": "document_window", "documentId": uuid_value(41), "revisionId": REVISION_ID,
            "sliceStartOffset": 0, "sliceEndOffset": 6,
        }
        refs = {**receipt["references"], "items": [window]}
        validated = comparison.validate_references(refs, catalog(), "references")
        self.assertNotIn("id", validated["items"][0])
        self.assertIsNone(validated["items"][0]["byteStart"])
        receipt["references"] = validated
        receipt["verifiedCatalog"] = catalog()
        evaluation, failures, _, _ = comparison.evaluate_visible_evidence(case, receipt)
        self.assertEqual(evaluation["documentWindowReferenceCount"], 1)
        self.assertIn("chunk_references", failures)
        for change in ({"id": uuid_value(42)}, {"documentId": None}, {"sliceEndOffset": 0}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                comparison.validate_reference_item({**window, **change}, catalog(), "references")

    def test_chunk_minimum_rejects_foreign_document_identity(self) -> None:
        case = self.load_case(minChunkReferenceCount=1, relevantDocuments=[uuid_value(41)])
        receipt = receipt_for(case, "external_mcp", expected_surface("external_mcp", 1))
        foreign = {**receipt["references"]["items"][0], "documentId": uuid_value(99)}
        with self.assertRaisesRegex(ValueError, "document revision pair"):
            comparison.validate_references(
                {**receipt["references"], "items": [foreign]}, catalog(), "references"
            )

    def test_surface_catalog_scoring_and_pair_validation(self):
        case = self.load_case(minChunkReferenceCount=2, relevantDocuments=["guide.md"])
        for surface in comparison.SURFACES:
            expected = expected_surface(surface, 1)
            manifest = manifest_for(case, {surface: expected})
            normalized = comparison.validate_manifest(manifest, {"suiteId": "visible-test"}, {case.case_id: case})
            manifest_case = normalized["cases"][0]
            trusted = manifest_case["surfaces"][surface]
            raw = receipt_for(case, surface, expected)
            raw["references"]["items"].append(copy.deepcopy(raw["references"]["items"][0]))

            def validate():
                return comparison.validate_receipt(
                    raw, manifest=normalized, manifest_case=manifest_case, surface=surface,
                    expected_surface=trusted, path_name="receipt.json", receipt_sha256="a" * 64,
                )

            with self.subTest(surface=surface):
                result = comparison.evaluate_visible_evidence(case, validate())[0]
                self.assertEqual(result["chunkReferenceCount"], 1)
                self.assertFalse(result["graphUsagePass"])
                raw["references"]["items"][1]["id"] = uuid_value(42)
                self.assertEqual(comparison.evaluate_visible_evidence(case, validate())[0]["chunkReferenceCount"], 2)
                trusted["verifiedCatalog"] = benchmark.VerifiedCatalog(
                    list(trusted["verifiedCatalog"].by_id.values()),
                    ambiguous_name_keys=[benchmark.stable_key("guide.md")],
                )
                self.assertEqual(comparison.evaluate_visible_evidence(case, validate())[0]["chunkReferenceCount"], 2)
                for kind in ("chunk", "document_window", "entity"):
                    item = {"kind": kind, "documentId": uuid_value(99), "revisionId": REVISION_ID}
                    item.update({"sliceStartOffset": 0, "sliceEndOffset": 1} if kind == "document_window" else {"id": uuid_value(40)})
                    with self.assertRaisesRegex(ValueError, "document revision pair"):
                        comparison.validate_reference_item(item, trusted["verifiedCatalog"], "references")

    def test_reference_range_status_covers_all_items(self):
        case = self.load_case(answerRequiredAll=["answer"])
        references = receipt_for(case, "ui", expected_surface("ui", 1))["references"]
        bounded = references["items"][0]
        unbounded = {**bounded, "id": uuid_value(42), "byteStart": None, "byteEnd": None}
        for ranges_status, items, reason in (
            ("present", [bounded, unbounded], "declared present ranges but some items lack them"),
            ("absent", [bounded], "declared missing ranges but some items carry them"),
            ("not_applicable", [bounded], "declared missing ranges but some items carry them"),
            ("present", [], "without items cannot declare present ranges"),
        ):
            candidate = {
                "status": "present" if items else "none",
                "rangesStatus": ranges_status,
                "items": items,
            }
            with self.subTest(ranges_status=ranges_status, item_count=len(items)), self.assertRaisesRegex(
                ValueError, reason
            ):
                comparison.validate_references(candidate, catalog(), "receipt.references")

    def test_question_and_case_definition_mismatch_are_rejected(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {"ui": expected_surface("ui", 1)}
        manifest = manifest_for(case, surfaces)
        for field, value in (
            ("questionSha256", "0" * 64),
            ("caseDefinitionSha256", "1" * 64),
        ):
            with self.subTest(field=field):
                broken = receipt_for(case, "ui", surfaces["ui"])
                broken[field] = value
                with tempfile.TemporaryDirectory() as directory:
                    result = self.compare(Path(directory), manifest, [broken])
                self.assertEqual(result["cases"][0]["status"], "rejected")

    def test_stale_manifest_is_rejected_against_trusted_suite(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {"ui": expected_surface("ui", 1)}
        manifest = manifest_for(case, surfaces)
        manifest["cases"][0]["questionSha256"] = "0" * 64
        receipt = receipt_for(case, "ui", surfaces["ui"])
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "questionSha256"):
                self.compare(Path(directory), manifest, [receipt])

    def test_missing_capture_is_incomplete_and_not_reconstructed(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {
            "ui": expected_surface("ui", 1),
            "external_mcp": expected_surface("external_mcp", 10),
        }
        manifest = manifest_for(case, surfaces)
        ui = receipt_for(case, "ui", surfaces["ui"], capture_status="absent")
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(
                Path(directory), manifest,
                [ui, receipt_for(case, "external_mcp", surfaces["external_mcp"])],
            )
        case_result = result["cases"][0]
        self.assertEqual(case_result["status"], "incomplete")
        self.assertIn("ui:capture", case_result["evidenceGaps"])
        self.assertIsNone(case_result["surfaces"]["ui"]["capture"]["artifactSha256"])
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "receipt.json"
            source.write_text(json.dumps({"surface": "ui", "executionDetail": {"answer": "answer"}}))
            with self.assertRaisesRegex(ValueError, "forbidden payload"):
                comparison.load_json_file(source, comparison.MAX_RECEIPT_BYTES, "receipt")

    def test_invisible_or_error_readiness_is_an_evidence_gap(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {
            "ui": expected_surface("ui", 1),
            "external_mcp": expected_surface("external_mcp", 10),
        }
        manifest = manifest_for(case, surfaces)
        ui = receipt_for(case, "ui", surfaces["ui"])
        ui["readiness"]["visible"] = False
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(
                Path(directory), manifest,
                [ui, receipt_for(case, "external_mcp", surfaces["external_mcp"])],
            )
        self.assertEqual(result["cases"][0]["status"], "incomplete")
        self.assertIn("ui:readiness.visible", result["cases"][0]["evidenceGaps"])

        mcp = receipt_for(case, "external_mcp", surfaces["external_mcp"])
        mcp["readiness"]["isError"] = True
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(
                Path(directory), manifest,
                [receipt_for(case, "ui", surfaces["ui"]), mcp],
            )
        self.assertEqual(result["cases"][0]["status"], "incomplete")
        self.assertIn("external_mcp:readiness.error", result["cases"][0]["evidenceGaps"])

    def test_ready_does_not_override_failed_answer_rubric(self):
        case = self.load_case(answerRequiredAll=["required"])
        surfaces = {
            "ui": expected_surface("ui", 1, visible_text="wrong"),
            "external_mcp": expected_surface("external_mcp", 10, visible_text="wrong"),
        }
        manifest = manifest_for(case, surfaces)
        receipts = [
            receipt_for(case, "ui", surfaces["ui"], text="wrong"),
            receipt_for(case, "external_mcp", surfaces["external_mcp"], text="wrong"),
        ]
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest, receipts, case)
        case_result = result["cases"][0]
        self.assertEqual(case_result["status"], "failed")
        self.assertFalse(case_result["comparisonPass"])
        self.assertTrue(case_result["surfaces"]["ui"]["ready"])
        self.assertFalse(case_result["surfaces"]["ui"]["answerPass"])
        self.assertIn("answer_required", case_result["surfaces"]["ui"]["failedChecks"])

    def test_declared_preserve_span_controls_local_answer_pass(self):
        case = self.load_case(answerRequiredAll=["answer"])
        span = "exact phrase"
        variants = (
            ("missing", "answer", f"answer {span}", "failed", False),
            ("restored", f"answer {span}", f"answer {span}", "passed", True),
        )
        for name, ui_text, mcp_text, status, answer_pass in variants:
            with self.subTest(variant=name):
                texts = {"ui": ui_text, "external_mcp": mcp_text}
                surfaces = {
                    surface: expected_surface(
                        surface, number, visible_text=texts[surface]
                    )
                    for surface, number in (("ui", 1), ("external_mcp", 10))
                }
                manifest = manifest_for(case, surfaces)
                receipts = []
                for surface in ("ui", "external_mcp"):
                    receipt = receipt_for(
                        case, surface, surfaces[surface], text=texts[surface]
                    )
                    receipt["preserveSpans"] = {
                        "status": "present", "items": [span]
                    }
                    receipts.append(receipt)
                with tempfile.TemporaryDirectory() as directory:
                    result = self.compare(Path(directory), manifest, receipts, case)
                case_result = result["cases"][0]
                agreement = case_result["surfaceAgreement"]
                ui = case_result["surfaces"]["ui"]
                mcp = case_result["surfaces"]["external_mcp"]
                self.assertEqual(case_result["status"], status)
                self.assertEqual(case_result["comparisonPass"], answer_pass)
                self.assertEqual(ui["visibleTextSha256"], sha256_text(ui_text))
                self.assertEqual(mcp["visibleTextSha256"], sha256_text(mcp_text))
                self.assertEqual(ui["preserveSpans"]["items"], [span])
                self.assertEqual(mcp["preserveSpans"]["items"], [span])
                self.assertEqual(ui["answerPass"], answer_pass)
                self.assertTrue(mcp["answerPass"])
                self.assertEqual(
                    ui["preserveSpans"]["missing"], [] if answer_pass else [span]
                )
                self.assertEqual(ui["preserveSpans"]["pass"], answer_pass)
                self.assertTrue(mcp["preserveSpans"]["pass"])
                self.assertEqual(agreement["sameAnswerPass"], answer_pass)
                self.assertEqual(
                    agreement["failedChecks"],
                    {
                        "ui": [] if answer_pass else ["preserve_spans"],
                        "external_mcp": [],
                    },
                )

    def test_missing_preserve_spans_are_reported_once_per_surface(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {
            "ui": expected_surface("ui", 1),
            "external_mcp": expected_surface("external_mcp", 10),
        }
        manifest = manifest_for(case, surfaces)
        for span_status, incomplete_surfaces in (
            ("absent", ("external_mcp", "ui")),
            ("not_applicable", ("external_mcp",)),
            ("none", ()),
        ):
            with self.subTest(span_status=span_status), tempfile.TemporaryDirectory() as directory:
                receipts = [
                    receipt_for(case, surface, expected)
                    for surface, expected in surfaces.items()
                ]
                for receipt in receipts:
                    receipt["preserveSpans"] = {"status": span_status, "items": []}
                case_result = self.compare(Path(directory), manifest, receipts, case)["cases"][0]
                for surface, result in case_result["surfaces"].items():
                    expected_gaps = ["preserveSpans"] if surface in incomplete_surfaces else []
                    self.assertEqual(result["evidenceGaps"], expected_gaps, surface)
                self.assertEqual(
                    case_result["evidenceGaps"],
                    [f"{surface}:preserveSpans" for surface in incomplete_surfaces],
                )
                self.assertEqual(
                    case_result["status"], "incomplete" if incomplete_surfaces else "passed"
                )
                self.assertEqual(case_result["comparisonPass"], not incomplete_surfaces)

    def test_present_preserve_span_does_not_override_failed_answer_rubric(self):
        case = self.load_case(answerRequiredAll=["required"])
        surfaces = {
            "ui": expected_surface("ui", 1),
            "external_mcp": expected_surface("external_mcp", 10),
        }
        manifest = manifest_for(case, surfaces)
        receipts = []
        for surface in ("ui", "external_mcp"):
            receipt = receipt_for(case, surface, surfaces[surface])
            receipt["preserveSpans"] = {"status": "present", "items": ["answer"]}
            receipts.append(receipt)
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest, receipts, case)
        case_result = result["cases"][0]
        self.assertEqual(case_result["status"], "failed")
        for surface in ("ui", "external_mcp"):
            surface_result = case_result["surfaces"][surface]
            self.assertFalse(surface_result["answerPass"])
            self.assertTrue(surface_result["preserveSpans"]["pass"])
            self.assertIn("answer_required", surface_result["failedChecks"])

    def test_observed_none_is_complete_but_absent_lineage_is_a_gap(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {
            "ui": expected_surface("ui", 1, lineage=False),
            "external_mcp": expected_surface("external_mcp", 10, lineage=False),
        }
        manifest = manifest_for(case, surfaces)
        receipts = [
            receipt_for(case, "ui", surfaces["ui"]),
            receipt_for(case, "external_mcp", surfaces["external_mcp"]),
        ]
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest, receipts)
        self.assertEqual(result["cases"][0]["status"], "passed")

        absent = receipt_for(
            case, "external_mcp", surfaces["external_mcp"],
            preset_lineage={"replay": {"status": "absent", "executionIds": []}},
        )
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(
                Path(directory), manifest,
                [receipt_for(case, "ui", surfaces["ui"]), absent],
            )
        case_result = result["cases"][0]
        self.assertEqual(case_result["status"], "incomplete")
        self.assertIn("external_mcp:lineage.replay", case_result["evidenceGaps"])

    def test_substituted_text_with_recomputed_sha_is_rejected(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {"ui": expected_surface("ui", 1)}
        manifest = manifest_for(case, surfaces)
        tampered = receipt_for(case, "ui", surfaces["ui"], text="tampered")
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest, [tampered])
        case_result = result["cases"][0]
        self.assertEqual(case_result["status"], "rejected")
        self.assertIn("visible text", case_result["rejections"][0]["reason"])

    def test_manifest_surface_capture_requires_text_and_matching_kind(self):
        surface = expected_surface("ui", 1)
        validated = comparison.validate_manifest_surface(surface, "ui", "manifest.ui")
        self.assertEqual(validated["capture"], surface["capture"])
        absent = {**surface, "visibleTextSha256": None, "capture": None}
        self.assertIsNone(
            comparison.validate_manifest_surface(absent, "ui", "manifest.ui")["capture"]
        )
        for changes, reason in (
            ({"visibleTextSha256": None}, "capture requires an expected visible text"),
            ({"visibleTextSha256": "invalid"}, "invalid manifest.ui.visibleTextSha256"),
            (
                {"capture": {**surface["capture"], "kind": "mcp_content"}},
                "invalid manifest.ui.capture.kind",
            ),
            (
                {"capture": {**surface["capture"], "artifactSha256": "invalid"}},
                "invalid manifest.ui.capture.artifactSha256",
            ),
            ({"capture": {"kind": "ui_dom"}}, "invalid manifest.ui.capture fields"),
        ):
            with self.subTest(changes=changes), self.assertRaisesRegex(ValueError, reason):
                comparison.validate_manifest_surface(
                    {**surface, **changes}, "ui", "manifest.ui"
                )

    def test_capture_artifact_mismatch_is_rejected(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {"ui": expected_surface("ui", 1)}
        manifest = manifest_for(case, surfaces)
        mismatched = receipt_for(case, "ui", surfaces["ui"])
        mismatched["visible"]["capture"]["artifactSha256"] = "3" * 64
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest, [mismatched])
        self.assertEqual(result["cases"][0]["status"], "rejected")

    def test_credential_bearing_link_is_rejected(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {"ui": expected_surface("ui", 1)}
        manifest = manifest_for(case, surfaces)
        for href in (
            "https://user:pass@example.test/source",
            "/v1/content/documents/x/source?token=secret",
            "javascript:alert(1)",
            "//example.test/source",
        ):
            with self.subTest(href=href):
                receipt = receipt_for(case, "ui", surfaces["ui"])
                receipt["links"]["sourcePanel"]["items"][0]["href"] = href
                with tempfile.TemporaryDirectory() as directory:
                    result = self.compare(Path(directory), manifest, [receipt])
                self.assertEqual(result["cases"][0]["status"], "rejected")

    def test_not_opened_source_link_fails_without_changing_answer_pass(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {
            "ui": expected_surface("ui", 1),
            "external_mcp": expected_surface("external_mcp", 10),
        }
        manifest = manifest_for(case, surfaces)
        ui = receipt_for(case, "ui", surfaces["ui"])
        ui["links"]["sourcePanel"]["items"][0]["opened"] = False
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(
                Path(directory), manifest,
                [ui, receipt_for(case, "external_mcp", surfaces["external_mcp"])],
            )
        case_result = result["cases"][0]
        self.assertEqual(case_result["status"], "failed")
        self.assertFalse(case_result["comparisonPass"])
        self.assertFalse(result["summary"]["allCasesPass"])
        surface_result = case_result["surfaces"]["ui"]
        self.assertTrue(surface_result["answerPass"])
        self.assertEqual(surface_result["failedChecks"], ["links.sourcePanel.items[0].opened"])
        self.assertEqual(surface_result["evidenceGaps"], [])
        self.assertEqual(
            surface_result["linkOpening"],
            {
                "pass": False,
                "failedChecks": ["links.sourcePanel.items[0].opened"],
                "evidenceGaps": [],
            },
        )

    def test_link_in_external_mcp_answer_controls_case_status(self):
        case = self.load_case(answerRequiredAll=["answer"])
        text = f"answer [Source]({SOURCE_HREF})"
        surfaces = {
            "ui": expected_surface("ui", 1),
            "external_mcp": expected_surface("external_mcp", 10, visible_text=text),
        }
        manifest = manifest_for(case, surfaces)
        ui = receipt_for(case, "ui", surfaces["ui"])
        ui["links"]["sourcePanel"] = {"status": "none", "items": []}
        for opened, status in ((True, "passed"), (False, "failed")):
            with self.subTest(opened=opened), tempfile.TemporaryDirectory() as directory:
                mcp = receipt_for(case, "external_mcp", surfaces["external_mcp"], text=text)
                mcp["links"]["answer"] = {
                    "status": "present",
                    "items": [{
                        "origin": "answer", "href": SOURCE_HREF, "label": "Source", "opened": opened,
                    }],
                }
                report = self.compare(Path(directory), manifest, [ui, mcp])
                result = report["cases"][0]
                self.assertEqual(result["status"], status)
                self.assertIsNone(result["surfaces"]["ui"]["linkOpening"]["pass"])
                answer = result["surfaces"]["external_mcp"]
                self.assertEqual(answer["status"], status)
                self.assertTrue(answer["answerPass"])
                self.assertIs(answer["linkOpening"]["pass"], opened)
                self.assertEqual(
                    answer["failedChecks"], [] if opened else ["links.answer.items[0].opened"]
                )

    def test_unobserved_source_link_opening_is_an_evidence_gap(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {
            "ui": expected_surface("ui", 1),
            "external_mcp": expected_surface("external_mcp", 10),
        }
        manifest = manifest_for(case, surfaces)
        for label, mutate in (
            ("null", lambda item: item.__setitem__("opened", None)),
            ("missing", lambda item: item.pop("opened")),
        ):
            with self.subTest(observation=label):
                ui = receipt_for(case, "ui", surfaces["ui"])
                mutate(ui["links"]["sourcePanel"]["items"][0])
                with tempfile.TemporaryDirectory() as directory:
                    result = self.compare(
                        Path(directory), manifest,
                        [ui, receipt_for(case, "external_mcp", surfaces["external_mcp"])],
                    )
                case_result = result["cases"][0]
                surface_result = case_result["surfaces"]["ui"]
                self.assertEqual(case_result["status"], "incomplete")
                self.assertEqual(surface_result["status"], "incomplete")
                self.assertIn(
                    "ui:links.sourcePanel.items[0].opened", case_result["evidenceGaps"]
                )
                self.assertTrue(surface_result["answerPass"])
                self.assertEqual(surface_result["failedChecks"], [])
                self.assertIsNone(surface_result["linkOpening"]["pass"])
                self.assertEqual(
                    surface_result["linkOpening"]["evidenceGaps"],
                    ["links.sourcePanel.items[0].opened"],
                )

    def test_mixed_link_and_answer_findings_keep_both_observations(self):
        case = self.load_case(answerRequiredAll=["required"])
        surfaces = {
            "ui": expected_surface("ui", 1),
            "external_mcp": expected_surface("external_mcp", 10),
        }
        manifest = manifest_for(case, surfaces)
        ui = receipt_for(case, "ui", surfaces["ui"])
        items = ui["links"]["sourcePanel"]["items"]
        items[0]["opened"] = False
        items.append({**copy.deepcopy(items[0]), "opened": None})
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(
                Path(directory), manifest,
                [ui, receipt_for(case, "external_mcp", surfaces["external_mcp"])],
                case,
            )
        case_result = result["cases"][0]
        surface_result = case_result["surfaces"]["ui"]
        self.assertFalse(surface_result["answerPass"])
        self.assertIn("answer_required", surface_result["failedChecks"])
        self.assertIn("links.sourcePanel.items[0].opened", surface_result["failedChecks"])
        self.assertNotIn("links.sourcePanel.items[1].opened", surface_result["failedChecks"])
        self.assertIn("ui:links.sourcePanel.items[1].opened", case_result["evidenceGaps"])
        self.assertFalse(surface_result["linkOpening"]["pass"])
        self.assertEqual(
            surface_result["linkOpening"]["failedChecks"],
            ["links.sourcePanel.items[0].opened"],
        )
        self.assertEqual(case_result["status"], "incomplete")
        self.assertEqual(surface_result["status"], "incomplete")

    def test_observed_empty_link_group_is_not_a_failed_link(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {
            "ui": expected_surface("ui", 1),
            "external_mcp": expected_surface("external_mcp", 10),
        }
        manifest = manifest_for(case, surfaces)
        empty_links = {
            "answer": {"status": "none", "items": []},
            "sourcePanel": {"status": "none", "items": []},
        }
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(
                Path(directory), manifest,
                [
                    receipt_for(case, "ui", surfaces["ui"], preset_links=empty_links),
                    receipt_for(case, "external_mcp", surfaces["external_mcp"]),
                ],
            )
        case_result = result["cases"][0]
        self.assertEqual(case_result["status"], "passed")
        ui = case_result["surfaces"]["ui"]
        self.assertIsNone(ui["linkOpening"]["pass"])
        self.assertEqual(ui["linkOpening"]["failedChecks"], [])
        self.assertEqual(ui["linkOpening"]["evidenceGaps"], [])
        self.assertEqual(ui["failedChecks"], [])
        self.assertEqual(ui["evidenceGaps"], [])

        absent_links = {
            "answer": {"status": "none", "items": []},
            "sourcePanel": {"status": "absent", "items": []},
        }
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(
                Path(directory), manifest,
                [
                    receipt_for(case, "ui", surfaces["ui"], preset_links=absent_links),
                    receipt_for(case, "external_mcp", surfaces["external_mcp"]),
                ],
            )
        case_result = result["cases"][0]
        self.assertEqual(case_result["status"], "incomplete")
        self.assertIn("ui:links.sourcePanel", case_result["evidenceGaps"])
        self.assertIsNone(case_result["surfaces"]["ui"]["linkOpening"]["pass"])

    def test_receipt_identity_and_warnings_are_checked(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {"ui": expected_surface("ui", 1)}
        manifest = manifest_for(case, surfaces)
        for mutate, reason in (
            (lambda receipt: receipt["build"].update({"release": "other"}), "build identity"),
            (lambda receipt: receipt.update({"sourceRevision": "0" * 40}), "sourceRevision"),
            (
                lambda receipt: receipt.update(
                    {"warnings": ["warning"] * (comparison.MAX_WARNINGS + 1)}
                ),
                "warnings bound",
            ),
            (lambda receipt: receipt.update({"warnings": [1]}), "warning type"),
        ):
            receipt = receipt_for(case, "ui", surfaces["ui"])
            mutate(receipt)
            with tempfile.TemporaryDirectory() as directory:
                result = self.compare(Path(directory), manifest, [receipt])
            self.assertEqual(result["cases"][0]["status"], "rejected", reason)

    def test_manifest_case_identity_and_surface_guards(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {
            "ui": expected_surface("ui", 1),
            "external_mcp": expected_surface("external_mcp", 10),
        }
        base = manifest_for(case, surfaces)

        def reuse_primary(manifest):
            execution = manifest["cases"][0]["surfaces"]["external_mcp"]["execution"]
            execution["primaryExecutionId"] = uuid_value(1)
            execution["visibleExecutionId"] = uuid_value(1)

        for mutate, reason in (
            (lambda manifest: manifest["cases"].append(copy.deepcopy(manifest["cases"][0])),
             "duplicate manifest case"),
            (lambda manifest: manifest["cases"][0].update({"caseId": "other"}),
             "does not exist in the trusted suite"),
            (lambda manifest: manifest["cases"][0]["surfaces"].update(
                {"graph": copy.deepcopy(manifest["cases"][0]["surfaces"]["ui"])}),
             "unsupported surface"),
            (reuse_primary, "reuses an execution identifier"),
        ):
            with self.subTest(reason=reason):
                manifest = copy.deepcopy(base)
                mutate(manifest)
                with tempfile.TemporaryDirectory() as directory, self.assertRaisesRegex(
                    ValueError, reason
                ):
                    self.compare(Path(directory), manifest, [])

    def test_manifest_must_cover_every_suite_case(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite = root / "suite.json"
            suite.write_text(json.dumps({
                "suiteId": "visible-test",
                "documents": [],
                "cases": [
                    {"id": "first", "question": "What is required?", "answerRequiredAll": ["answer"]},
                    {"id": "second", "question": "What else?", "answerRequiredAll": ["answer"]},
                ],
            }), encoding="utf-8")
            case = benchmark.load_suite(suite)[1][0]
            manifest = manifest_for(case, {"ui": expected_surface("ui", 1)})
            manifest_path = root / "manifest.json"
            manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
            receipts = root / "receipts"
            receipts.mkdir()
            (receipts / "receipt.json").write_text(
                json.dumps(receipt_for(case, "ui", manifest["cases"][0]["surfaces"]["ui"])),
                encoding="utf-8",
            )
            with self.assertRaisesRegex(ValueError, "exactly match"):
                comparison.compare_receipts(
                    suite_path=suite,
                    manifest_path=manifest_path,
                    receipts_dir=receipts,
                )

    def test_paired_ui_parent_with_repair_child_and_external_repair(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {
            "ui": expected_surface("ui", 1, repair_ids=[uuid_value(5)]),
            "external_mcp": expected_surface("external_mcp", 10, repair_ids=[uuid_value(30)]),
        }
        receipts = [receipt_for(case, surface, expected) for surface, expected in surfaces.items()]
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest_for(case, surfaces), receipts)
        self.assertTrue(result["summary"]["allCasesPass"])
        self.assertEqual(
            result["cases"][0]["surfaces"]["ui"]["lineage"]["ledger"]["executionIds"],
            [uuid_value(1), uuid_value(2), uuid_value(5)],
        )
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite, manifest, receipt_dir = self.write_inputs(
                root, manifest_for(case, surfaces), receipts
            )
            output = root / "comparison.json"
            process = subprocess.run(
                [sys.executable, str(Path(comparison.__file__)), "--suite", str(suite),
                 "--manifest", str(manifest), "--receipts", str(receipt_dir),
                 "--output", str(output)],
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(process.returncode, 0, process.stderr)
            self.assertTrue(json.loads(output.read_text())["summary"]["allCasesPass"])

    def test_ui_repair_identity_and_ledger_boundaries(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {
            "ui": expected_surface("ui", 1, repair_ids=[uuid_value(5)]),
            "external_mcp": expected_surface("external_mcp", 10, repair_ids=[uuid_value(30)]),
        }
        for field, value, message in (
            ("visibleExecutionId", uuid_value(5), "primary execution"),
            ("repair", {"status": "present", "executionIds": [uuid_value(6)]}, "ordered subset"),
            ("repair", {"status": "present", "executionIds": [uuid_value(5), uuid_value(2)]}, "ordered subset"),
            ("children", {"status": "present", "executionIds": [uuid_value(1), uuid_value(5)]}, "parent cannot"),
        ):
            with self.subTest(field=field, value=value):
                invalid = copy.deepcopy(surfaces)
                invalid["ui"]["execution"][field] = value
                manifest = manifest_for(case, invalid)
                with tempfile.TemporaryDirectory() as directory, self.assertRaisesRegex(ValueError, message):
                    self.compare(Path(directory), manifest, [])

        for field in ("primaryExecutionId", "repair"):
            with self.subTest(external_field=field):
                invalid = copy.deepcopy(surfaces)
                external = invalid["external_mcp"]["execution"]
                if field == "repair":
                    external["repair"]["executionIds"] = [uuid_value(5)]
                    external["visibleExecutionId"] = uuid_value(5)
                else:
                    external[field] = uuid_value(2)
                manifest = manifest_for(case, invalid)
                with tempfile.TemporaryDirectory() as directory, self.assertRaisesRegex(ValueError, "across surfaces"):
                    self.compare(Path(directory), manifest, [])

        receipts = [receipt_for(case, surface, expected) for surface, expected in surfaces.items()]
        for ids in ([uuid_value(1), uuid_value(2), uuid_value(5), uuid_value(5)],
                    [uuid_value(1), uuid_value(2)]):
            with self.subTest(ledger_ids=ids):
                receipts[0]["lineage"]["ledger"]["executionIds"] = ids
                with tempfile.TemporaryDirectory() as directory:
                    result = self.compare(Path(directory), manifest_for(case, surfaces), receipts)
                self.assertEqual(result["cases"][0]["status"], "rejected")

    def test_execution_rejects_children_status_from_other_surface(self):
        for surface, other_surface, message in (
            ("ui", "external_mcp", "UI children cannot be not_applicable"),
            ("external_mcp", "ui", "external MCP children must be not_applicable"),
        ):
            execution = execution_for(surface, 1)
            execution["children"] = execution_for(other_surface, 1)["children"]
            with self.subTest(surface=surface), self.assertRaisesRegex(ValueError, message):
                comparison.validate_execution(execution, surface, "execution")

    def test_external_mcp_rejects_mismatched_execution_ids(self):
        surface = "external_mcp"
        primary_only = execution_for(surface, 10)
        self.assertEqual(
            comparison.validate_execution(primary_only, surface, "execution"), primary_only
        )
        for execution, message in (
            ({**primary_only, "visibleExecutionId": uuid_value(31)}, "must be the primary execution"),
            (
                execution_for(surface, 10, repair_ids=[uuid_value(10), uuid_value(31)]),
                "requires unique execution identifiers",
            ),
        ):
            with self.subTest(message=message), self.assertRaisesRegex(ValueError, message):
                comparison.validate_execution(execution, surface, "execution")

    def test_visible_execution_id_follows_repair_chain(self):
        case = self.load_case(answerRequiredAll=["answer"])
        repair_ids = [uuid_value(30), uuid_value(31)]
        surfaces = {
            "external_mcp": expected_surface(
                "external_mcp", 10, repair_ids=repair_ids
            )
        }
        manifest = manifest_for(case, surfaces)
        receipt = receipt_for(case, "external_mcp", surfaces["external_mcp"])
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest, [receipt])
        self.assertEqual(result["cases"][0]["rejections"], [])
        self.assertEqual(result["cases"][0]["status"], "incomplete")

        receipt["execution"]["visibleExecutionId"] = uuid_value(10)
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest, [receipt])
        self.assertEqual(result["cases"][0]["status"], "rejected")
        self.assertIn("last repair", result["cases"][0]["rejections"][0]["reason"])

    def test_absent_visible_requires_explicit_manifest_absence(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {"ui": expected_surface("ui", 1)}
        surfaces["ui"]["visibleTextSha256"] = None
        surfaces["ui"]["capture"] = None
        manifest = manifest_for(case, surfaces)
        receipt = receipt_for(case, "ui", surfaces["ui"], visible_status="absent")
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest, [receipt])
        case_result = result["cases"][0]
        self.assertEqual(case_result["status"], "incomplete")
        self.assertIn("ui:visible", case_result["evidenceGaps"])
        self.assertIn("ui:capture", case_result["evidenceGaps"])

    def test_transport_credentials_and_duplicate_json_fields_are_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name, payload in (
                ("headers.json", '{"headers": {"Authorization": "x"}}'),
                ("cookie.json", '{"cookie": "x"}'),
                ("duplicate.json", '{"caseId": "a", "caseId": "b"}'),
            ):
                path = root / name
                path.write_text(payload, encoding="utf-8")
                with self.subTest(name=name), self.assertRaises(ValueError):
                    comparison.load_json_file(path, comparison.MAX_RECEIPT_BYTES, "receipt")

    def test_receipt_hygiene_checks_keys_inside_lists(self):
        for key, reason in (
            (1, "requires string keys"),
            ("Hea-ders", "contains transport credentials"),
            ("Execution_Detail", "contains a forbidden payload field"),
        ):
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, f"^receipt {reason}$"):
                comparison.validate_hygiene({"entries": [{key: None}]}, "receipt")

    def test_receipt_hygiene_checks_depth_even_for_scalar_leaves(self):
        nested: object = None
        for depth in range(comparison.native.MAX_JSON_DEPTH):
            nested = {"entry": nested} if depth % 2 == 0 else [nested]

        comparison.validate_hygiene(nested, "receipt")
        with self.assertRaisesRegex(ValueError, "^receipt nesting exceeds bound$"):
            comparison.validate_hygiene({"entry": nested}, "receipt")

    def test_receipts_for_unknown_cases_are_refused(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {"ui": expected_surface("ui", 1)}
        manifest = manifest_for(case, surfaces)
        receipt = receipt_for(case, "ui", surfaces["ui"])
        receipt["caseId"] = "other"
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "absent from the trusted manifest"):
                self.compare(Path(directory), manifest, [receipt])

    def test_manifest_latency_source_requires_latency(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {"ui": expected_surface("ui", 1, latency_source=UI_CLOCK)}
        receipt = receipt_for(case, "ui", surfaces["ui"])
        surfaces["ui"].pop("latencyMs")
        manifest = manifest_for(case, surfaces)
        with tempfile.TemporaryDirectory() as directory, self.assertRaisesRegex(
            ValueError, "latencySource requires latencyMs"
        ):
            self.compare(Path(directory), manifest, [receipt], case)

    def test_receipt_latency_and_ledger_must_match_manifest(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {"ui": expected_surface("ui", 1, latency_ms=0.0, latency_source=UI_CLOCK)}
        manifest = manifest_for(case, surfaces)
        receipt = receipt_for(case, "ui", surfaces["ui"])
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(Path(directory), manifest, [receipt], case)
        self.assertEqual(result["cases"][0]["rejections"], [])
        self.assertIn("ui", result["cases"][0]["surfaces"])

        for field, update, reason in (
            ("latency", {"answerLatencyMs": 1.0}, "latency"),
            ("latency", {"source": UI_READBACK_CLOCK}, "latency source"),
            ("ledger", {"entrySha256": "e" * 64}, "ledger"),
            ("latency", None, "latency"),
            ("ledger", None, "ledger"),
        ):
            with self.subTest(field=field, update=update), tempfile.TemporaryDirectory() as directory:
                candidate = copy.deepcopy(receipt)
                lineage = candidate["lineage"]
                if update is None:
                    lineage[field] = {"status": "absent"}
                else:
                    lineage[field].update(update)
                result = self.compare(Path(directory), manifest, [candidate], case)
                case_result = result["cases"][0]
                self.assertEqual(case_result["status"], "rejected")
                self.assertFalse(case_result["comparisonPass"])
                self.assertEqual(
                    case_result["rejections"][0]["reason"],
                    f"receipt {reason} does not match the manifest",
                )

    def test_non_opt_in_report_has_no_performance_section(self):
        case = self.load_case(answerRequiredAll=["answer"])
        surfaces = {"ui": expected_surface("ui", 1)}
        manifest = manifest_for(case, surfaces)
        with tempfile.TemporaryDirectory() as directory:
            result = self.compare(
                Path(directory), manifest, [receipt_for(case, "ui", surfaces["ui"])]
            )
        self.assertNotIn("performance", result)


UI_CLOCK = "ui_monotonic_submit_to_first_useful_dom_sse"
UI_READBACK_CLOCK = "ui_monotonic_submit_to_first_useful_dom_exact_readback"
EXTERNAL_CLOCK = "external_mcp_client_primary_call_wall"
PROFILE_SHA256 = "9" * 64
BASELINE_REVISION = "1" * 40
CANDIDATE_REVISION = "2" * 40
BASELINE_BUILD = {"release": "baseline-release", "binarySha256": "3" * 64}
CANDIDATE_BUILD = {"release": "candidate-release", "binarySha256": "4" * 64}


def performance_suite(directory: Path, pairs: int) -> tuple[Path, list]:
    suite = Path(directory) / "performance-suite.json"
    suite.write_text(json.dumps({
        "suiteId": "visible-test",
        "documents": [],
        "cases": [
            {
                "id": f"performance-{index:02d}",
                "question": f"Question {index}?",
                "answerRequiredAll": ["answer"],
            }
            for index in range(pairs)
        ],
    }), encoding="utf-8")
    return suite, benchmark.load_suite(suite)[1]


def performance_arm(
    cases,
    *,
    revision: str,
    build: dict,
    latencies: dict[str, float],
    number_base: int,
    ui_source: str = UI_CLOCK,
    external_source: str = EXTERNAL_CLOCK,
    ui_recovery: str | None = None,
    external_repair: bool = False,
    ui_repair: bool = False,
) -> tuple[dict, list[dict]]:
    readback = ui_recovery or (
        "readback" if ui_source == comparison.UI_READBACK_CLOCK else "none"
    )
    manifest_cases = []
    receipts = []
    for index, case in enumerate(cases):
        number = number_base + index * 10
        surfaces = {
            "ui": expected_surface(
                "ui",
                number,
                latency_ms=latencies["ui"],
                latency_source=ui_source,
                repair_ids=[uuid_value(number + 9)] if ui_repair else None,
            ),
            "external_mcp": expected_surface(
                "external_mcp",
                number + 4,
                latency_ms=latencies["external_mcp"],
                latency_source=external_source,
                repair_ids=[uuid_value(number + 8)] if external_repair else None,
            ),
        }
        if readback == "readback":
            surfaces["ui"]["recovery"] = {
                "status": "present",
                "requests": [
                    "GET /v1/query/executions/"
                    f"{surfaces['ui']['execution']['primaryExecutionId']}"
                ],
            }
        manifest_cases.append({
            "caseId": case.case_id,
            "caseDefinitionSha256": benchmark.case_definition_sha256(case),
            "questionSha256": sha256_text(case.question),
            "scope": copy.deepcopy(SCOPE),
            "surfaces": surfaces,
        })
        for surface, expected in surfaces.items():
            receipt = receipt_for(case, surface, expected)
            receipt["sourceRevision"] = revision
            receipt["build"] = copy.deepcopy(build)
            if "recovery" in expected:
                receipt["lineage"]["recovery"] = copy.deepcopy(expected["recovery"])
            receipts.append(receipt)
    manifest = {
        "schemaVersion": 1,
        "kind": comparison.MANIFEST_KIND,
        "sourceRevision": revision,
        "build": copy.deepcopy(build),
        "suiteId": "visible-test",
        "caseSetSha256": CASE_SET_SHA256,
        "cases": manifest_cases,
    }
    return manifest, receipts


def set_identity(
    manifest: dict,
    receipts: list[dict],
    index: int,
    surface: str,
    field: str,
    identity: str,
) -> None:
    case_id = manifest["cases"][index]["caseId"]
    slot = manifest["cases"][index]["surfaces"][surface]["execution"]
    slot[field] = identity
    if field == "primaryExecutionId":
        slot["visibleExecutionId"] = identity
    for receipt in receipts:
        if (receipt["caseId"], receipt["surface"]) != (case_id, surface):
            continue
        receipt["execution"][field] = identity
        if field == "primaryExecutionId":
            receipt["execution"]["visibleExecutionId"] = identity
            receipt["lineage"]["ledger"]["executionIds"] = list(dict.fromkeys([
                identity,
                *receipt["execution"]["children"]["executionIds"],
                *receipt["execution"]["repair"]["executionIds"],
            ]))


def set_event(
    manifest: dict,
    receipts: list[dict],
    index: int,
    surface: str,
    field: str,
    event: dict,
) -> None:
    manifest["cases"][index]["surfaces"][surface][field] = copy.deepcopy(event)
    for receipt in receipts:
        if receipt["caseId"] == manifest["cases"][index]["caseId"] and \
                receipt["surface"] == surface:
            receipt["lineage"][field] = copy.deepcopy(event)


class VisiblePerformanceComparisonTests(unittest.TestCase):
    def inputs(
        self,
        directory: Path,
        *,
        pairs: int = 10,
        baseline_latencies: dict[str, float] | None = None,
        candidate_latencies: dict[str, float] | None = None,
        minimum_pairs: int = 10,
        ui_clock: str = UI_CLOCK,
        arm_ui_source: str | None = None,
        ui_recovery: str | None = None,
        external_repair: bool = False,
        ui_repair: bool = False,
        mutate=None,
    ) -> dict:
        baseline_latencies = baseline_latencies or {"ui": 100.0, "external_mcp": 100.0}
        candidate_latencies = candidate_latencies or {"ui": 100.0, "external_mcp": 100.0}
        suite, cases = performance_suite(directory, pairs)
        built = {}
        for name, revision, build, latencies, number_base in (
            ("baseline", BASELINE_REVISION, BASELINE_BUILD, baseline_latencies, 1000),
            ("candidate", CANDIDATE_REVISION, CANDIDATE_BUILD, candidate_latencies, 5000),
        ):
            built[name] = performance_arm(
                cases,
                revision=revision,
                build=build,
                latencies=latencies,
                number_base=number_base,
                ui_source=arm_ui_source or ui_clock,
                ui_recovery=ui_recovery,
                external_repair=external_repair,
                ui_repair=ui_repair,
            )
        if mutate is not None:
            mutate(
                built["baseline"][0], built["baseline"][1],
                built["candidate"][0], built["candidate"][1],
            )
        paths = {"suite": suite}
        digests = {}
        for name, (manifest, receipts) in built.items():
            manifest_path = Path(directory) / f"{name}-manifest.json"
            manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
            receipts_dir = Path(directory) / f"{name}-receipts"
            receipts_dir.mkdir()
            for index, receipt in enumerate(receipts):
                (receipts_dir / f"receipt-{index:02d}.json").write_text(
                    json.dumps(receipt), encoding="utf-8"
                )
            paths[f"{name}_manifest"] = manifest_path
            paths[f"{name}_receipts"] = receipts_dir
            digests[name] = hashlib.sha256(manifest_path.read_bytes()).hexdigest()
        plan_path = Path(directory) / "performance-plan.json"
        plan_path.write_text(json.dumps({
            "schemaVersion": 1,
            "kind": comparison.PERFORMANCE_PLAN_KIND,
            "suiteId": "visible-test",
            "caseSetSha256": CASE_SET_SHA256,
            "baseline": {
                "manifestSha256": digests["baseline"],
                "requestProfileSha256": PROFILE_SHA256,
            },
            "candidate": {
                "manifestSha256": digests["candidate"],
                "requestProfileSha256": PROFILE_SHA256,
            },
            "minimumPairs": {"ui": minimum_pairs, "external_mcp": minimum_pairs},
            "uiClock": ui_clock,
        }), encoding="utf-8")
        paths["plan"] = plan_path
        return paths

    def run_cli(self, directory: Path, paths: dict) -> tuple[int, dict]:
        output = Path(directory) / "comparison.json"
        code = comparison.main([
            "--suite", str(paths["suite"]),
            "--manifest", str(paths["candidate_manifest"]),
            "--receipts", str(paths["candidate_receipts"]),
            "--output", str(output),
            "--performance-plan", str(paths["plan"]),
            "--baseline-manifest", str(paths["baseline_manifest"]),
            "--baseline-receipts", str(paths["baseline_receipts"]),
        ])
        return code, json.loads(output.read_text(encoding="utf-8"))

    def test_refused_link_check_is_not_a_timing_pair(self):
        def refuse_link(baseline_manifest, baseline_receipts, candidate_manifest, candidate_receipts):
            for receipt in candidate_receipts:
                if (receipt["caseId"], receipt["surface"]) == ("performance-00", "ui"):
                    receipt["links"]["sourcePanel"]["items"][0]["opened"] = False

        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            paths = self.inputs(
                directory,
                mutate=refuse_link,
                candidate_latencies={"ui": 70.0, "external_mcp": 70.0},
            )
            code, report = self.run_cli(directory, paths)
        performance = report["performance"]
        pair = self.excluded_pair(report, "performance-00:ui")
        self.assertIn(
            "candidate:failed_check:links.sourcePanel.items[0].opened",
            pair["exclusionReasons"],
        )
        self.assertEqual(performance["surfaces"]["ui"]["usablePairs"], 9)
        self.assertEqual(code, 1)

    def test_missing_required_verification_excludes_timing_pair(self):
        for arm in ("baseline", "candidate"):
            for surface in comparison.SURFACES:
                def skip_verification(_base_manifest, base, _candidate_manifest, candidate):
                    receipts = base if arm == "baseline" else candidate
                    receipt = next(
                        row for row in receipts
                        if (row["caseId"], row["surface"]) == ("performance-00", surface)
                    )
                    receipt["verification"] = {"status": "not_applicable"}

                with (
                    self.subTest(arm=arm, surface=surface),
                    tempfile.TemporaryDirectory() as raw,
                ):
                    directory = Path(raw)
                    paths = self.inputs(
                        directory,
                        mutate=skip_verification,
                        candidate_latencies={"ui": 70.0, "external_mcp": 70.0},
                    )
                    code, report = self.run_cli(directory, paths)
                    performance = report["performance"]
                    self.assertEqual(code, 1)
                    self.assertFalse(performance["gatesPass"])
                    timing = performance["surfaces"][surface]
                    self.assertEqual(timing["usablePairs"], 9)
                    self.assertEqual(timing["gate"], "incomplete")
                    self.assertIsNone(timing["candidateP90"])
                    pair = self.excluded_pair(report, f"performance-00:{surface}")
                    self.assertIn(f"{arm}:evidence_gap:verification", pair["exclusionReasons"])
                    other = "external_mcp" if surface == "ui" else "ui"
                    self.assertEqual(performance["surfaces"][other]["gate"], "passed")

    def test_undeclared_surface_receipt_is_refused(self):
        def keep_external_receipt(baseline_manifest, baseline_receipts, candidate_manifest, candidate_receipts):
            for manifest in (baseline_manifest, candidate_manifest):
                for case in manifest["cases"]:
                    if case["caseId"] == "performance-00":
                        case["surfaces"].pop("external_mcp")

        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            paths = self.inputs(directory, mutate=keep_external_receipt)
            with self.assertRaisesRegex(ValueError, "surface absent from its manifest"):
                self.run_cli(directory, paths)

    def test_ui_clock_evidence_must_match_the_tag(self):
        primary = uuid_value(5000)

        def readback_on_sse(baseline_manifest, baseline_receipts, candidate_manifest, candidate_receipts):
            set_event(candidate_manifest, candidate_receipts, 0, "ui", "recovery", {
                "status": "present",
                "requests": [f"GET /v1/query/executions/{primary}"],
            })

        def drop_manifest_recovery(baseline_manifest, baseline_receipts, candidate_manifest, candidate_receipts):
            candidate_manifest["cases"][0]["surfaces"]["ui"].pop("recovery")

        for name, inputs, reason in (
            (
                "sse-readback-observed",
                {"mutate": readback_on_sse},
                "candidate:ui_clock_sse_recovery_not_none",
            ),
            (
                "manifest-recovery-absent",
                {"mutate": drop_manifest_recovery},
                "candidate:manifest_recovery_not_declared",
            ),
        ):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as raw:
                directory = Path(raw)
                paths = self.inputs(
                    directory,
                    candidate_latencies={"ui": 70.0, "external_mcp": 70.0},
                    **inputs,
                )
                code, report = self.run_cli(directory, paths)
                performance = report["performance"]
                pair = self.excluded_pair(report, "performance-00:ui")
                self.assertIn(reason, pair["exclusionReasons"])
                self.assertEqual(performance["surfaces"]["ui"]["usablePairs"], 9)
                self.assertEqual(code, 1)

    def test_exact_readback_clock_requires_one_canonical_target(self):
        primary = uuid_value(5000)
        variants = (
            ("missing", {"status": "absent", "requests": []},
             "candidate:ui_clock_readback_recovery_absent"),
            ("two-targets", {
                "status": "present",
                "requests": [
                    f"GET /v1/query/executions/{primary}",
                    f"GET /v1/query/executions/{uuid_value(5001)}",
                ],
            }, "candidate:ui_clock_readback_target_mismatch"),
            ("unrecognized", {"status": "present", "requests": [f"GET /v1/query/executions/{primary}/?x"]},
              "candidate:ui_clock_readback_target_mismatch"),
        )
        for name, recovery, reason in variants:
            def mutate(
                baseline_manifest, baseline_receipts,
                candidate_manifest, candidate_receipts, recovery=recovery,
            ):
                set_event(candidate_manifest, candidate_receipts, 0, "ui", "recovery", recovery)

            with self.subTest(name=name), tempfile.TemporaryDirectory() as raw:
                directory = Path(raw)
                paths = self.inputs(
                    directory,
                    ui_clock=UI_READBACK_CLOCK,
                    candidate_latencies={"ui": 70.0, "external_mcp": 70.0},
                    mutate=mutate,
                )
                code, report = self.run_cli(directory, paths)
                self.assertIn(
                    reason, self.excluded_pair(report, "performance-00:ui")["exclusionReasons"]
                )
                self.assertEqual(code, 1)

        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            paths = self.inputs(
                directory,
                ui_clock=UI_READBACK_CLOCK,
                candidate_latencies={"ui": 70.0, "external_mcp": 70.0},
            )
            code, report = self.run_cli(directory, paths)
        performance = report["performance"]
        self.assertEqual(code, 0)
        self.assertEqual(performance["timingSources"]["ui"], UI_READBACK_CLOCK)
        self.assertEqual(performance["surfaces"]["ui"]["usablePairs"], 10)
        self.assertEqual(performance["surfaces"]["ui"]["gate"], "passed")

    def test_sub_resolution_latency_cannot_pass(self):
        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            paths = self.inputs(
                directory,
                candidate_latencies={"ui": 0.0004, "external_mcp": 0.0004},
            )
            code, report = self.run_cli(directory, paths)
        performance = report["performance"]
        self.assertEqual(code, 1)
        for surface in comparison.SURFACES:
            summary = performance["surfaces"][surface]
            self.assertIsNone(summary["candidateP90"])
            self.assertEqual(summary["gate"], "incomplete")
            self.assertTrue(summary["belowResolution"])
        self.assertEqual(performance["verdict"], "incomplete")

    def test_paired_report_retains_arm_and_slot_receipt_digests(self):
        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            paths = self.inputs(
                directory,
                candidate_latencies={"ui": 70.0, "external_mcp": 70.0},
            )
            code, report = self.run_cli(directory, paths)
        performance = report["performance"]
        self.assertEqual(code, 0)
        self.assertEqual(
            performance["arms"]["candidate"]["receiptSetSha256"],
            report["receiptSetSha256"],
        )
        for label in ("baseline", "candidate"):
            self.assertEqual(len(performance["arms"][label]["receiptSetSha256"]), 64)
        pair = next(
            item for item in performance["pairs"] if item["pairId"] == "performance-00:ui"
        )
        self.assertEqual(len(pair["baseline"]["receiptSha256"]), 64)
        self.assertEqual(len(pair["candidate"]["receiptSha256"]), 64)
        self.assertNotEqual(
            pair["baseline"]["receiptSha256"], pair["candidate"]["receiptSha256"]
        )

    def test_exact_quarter_reduction_is_the_boundary(self):
        for candidate_ms, expected_code in ((75.0, 0), (75.1, 1)):
            with self.subTest(candidate_ms=candidate_ms), tempfile.TemporaryDirectory() as raw:
                directory = Path(raw)
                paths = self.inputs(
                    directory,
                    candidate_latencies={"ui": candidate_ms, "external_mcp": candidate_ms},
                )
                code, report = self.run_cli(directory, paths)
                performance = report["performance"]
                self.assertEqual(code, expected_code)
                for surface in comparison.SURFACES:
                    summary = performance["surfaces"][surface]
                    self.assertEqual(summary["baselineP90"], 100.0)
                    self.assertEqual(summary["candidateP90"], candidate_ms)
                    self.assertEqual(summary["usablePairs"], 10)
                    self.assertEqual(
                        summary["gate"], "passed" if expected_code == 0 else "failed"
                    )
                self.assertEqual(
                    performance["verdict"], "passed" if expected_code == 0 else "regression"
                )
                self.assertEqual(performance["gatesPass"], expected_code == 0)

    def test_one_slower_surface_blocks_the_cohort(self):
        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            paths = self.inputs(
                directory,
                candidate_latencies={"ui": 70.0, "external_mcp": 130.0},
            )
            code, report = self.run_cli(directory, paths)
        performance = report["performance"]
        self.assertEqual(code, 1)
        self.assertEqual(performance["surfaces"]["ui"]["gate"], "passed")
        self.assertEqual(performance["surfaces"]["external_mcp"]["gate"], "failed")
        self.assertEqual(performance["verdict"], "regression")
        self.assertFalse(performance["gatesPass"])
        self.assertNotIn("pooled", performance)

    def test_missing_planned_sample_is_incomplete_without_p90(self):
        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            paths = self.inputs(directory)
            receipt_paths = sorted(Path(paths["candidate_receipts"]).glob("*.json"))
            for path in receipt_paths:
                payload = json.loads(path.read_text(encoding="utf-8"))
                if (payload["caseId"], payload["surface"]) == ("performance-00", "external_mcp"):
                    path.unlink()
                    break
            else:
                self.fail("planned external MCP receipt was not found")
            code, report = self.run_cli(directory, paths)
        performance = report["performance"]
        summary = performance["surfaces"]["external_mcp"]
        self.assertEqual(code, 1)
        self.assertEqual(summary["expectedPairs"], 10)
        self.assertEqual(summary["usablePairs"], 9)
        self.assertIsNone(summary["baselineP90"])
        self.assertIsNone(summary["candidateP90"])
        self.assertEqual(summary["gate"], "incomplete")
        pair = next(
            item for item in performance["pairs"]
            if item["pairId"] == "performance-00:external_mcp"
        )
        self.assertEqual(pair["status"], "excluded")
        self.assertIn("candidate:receipt_missing", pair["exclusionReasons"])
        self.assertEqual(performance["verdict"], "incomplete")

    def test_surface_below_predeclared_floor_is_incomplete(self):
        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            paths = self.inputs(directory, minimum_pairs=12)
            code, report = self.run_cli(directory, paths)
        summary = report["performance"]["surfaces"]["ui"]
        self.assertEqual(code, 1)
        self.assertEqual(summary["usablePairs"], 10)
        self.assertEqual(summary["expectedPairs"], 10)
        self.assertEqual(summary["minimumPairs"], 12)
        self.assertIsNone(summary["baselineP90"])
        self.assertEqual(summary["gate"], "incomplete")

    def excluded_pair(self, report: dict, pair_id: str) -> dict:
        pair = next(
            item for item in report["performance"]["pairs"] if item["pairId"] == pair_id
        )
        self.assertEqual(pair["status"], "excluded")
        return pair

    def test_cohort_identity_refusals(self):
        def same_build(baseline_manifest, baseline_receipts, candidate_manifest, candidate_receipts):
            candidate_manifest["build"] = copy.deepcopy(baseline_manifest["build"])
            for receipt in candidate_receipts:
                receipt["build"] = copy.deepcopy(baseline_manifest["build"])

        def same_revision(baseline_manifest, baseline_receipts, candidate_manifest, candidate_receipts):
            candidate_manifest["sourceRevision"] = baseline_manifest["sourceRevision"]
            for receipt in candidate_receipts:
                receipt["sourceRevision"] = baseline_manifest["sourceRevision"]

        def reused_query(baseline_manifest, baseline_receipts, candidate_manifest, candidate_receipts):
            identity = baseline_manifest["cases"][0]["surfaces"]["ui"]["execution"][
                "primaryExecutionId"
            ]
            set_identity(
                candidate_manifest, candidate_receipts, 0, "ui",
                "primaryExecutionId", identity,
            )

        def reused_runtime(baseline_manifest, baseline_receipts, candidate_manifest, candidate_receipts):
            identity = baseline_manifest["cases"][0]["surfaces"]["external_mcp"]["execution"][
                "runtimeExecutionId"
            ]
            set_identity(
                candidate_manifest, candidate_receipts, 1, "external_mcp",
                "runtimeExecutionId", identity,
            )

        for name, mutate, message in (
            ("build", same_build, "distinct binary digests"),
            ("revision", same_revision, "distinct source revisions"),
            ("query", reused_query, "query execution identity"),
            ("runtime", reused_runtime, "runtime execution identity"),
        ):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as raw:
                directory = Path(raw)
                paths = self.inputs(directory, mutate=mutate)
                with self.assertRaisesRegex(ValueError, message):
                    self.run_cli(directory, paths)

    def test_ui_clock_must_be_declared_and_match_both_arms(self):
        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            paths = self.inputs(directory, ui_clock="ui_elapsed_wall_clock")
            with self.assertRaisesRegex(ValueError, "uiClock"):
                self.run_cli(directory, paths)

        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            paths = self.inputs(
                directory, ui_clock=UI_CLOCK, arm_ui_source=UI_READBACK_CLOCK
            )
            code, report = self.run_cli(directory, paths)
        performance = report["performance"]
        self.assertEqual(code, 1)
        self.assertEqual(performance["surfaces"]["ui"]["usablePairs"], 0)
        self.assertEqual(performance["surfaces"]["ui"]["gate"], "incomplete")
        self.assertIn(
            "baseline:manifest_timing_source_not_allowed",
            self.excluded_pair(report, "performance-00:ui")["exclusionReasons"],
        )

    def test_external_repair_timing_is_not_the_primary_sample(self):
        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            paths = self.inputs(directory, external_repair=True)
            code, report = self.run_cli(directory, paths)
        self.assertEqual(code, 1)
        self.assertEqual(report["performance"]["surfaces"]["external_mcp"]["usablePairs"], 0)
        pair = self.excluded_pair(report, "performance-00:external_mcp")
        self.assertIn(
            "candidate:external_primary_does_not_own_visible_answer",
            pair["exclusionReasons"],
        )
        self.assertTrue(pair["candidate"]["execution"]["repairExecutionIds"])
        self.assertNotEqual(
            pair["candidate"]["execution"]["visibleExecutionId"],
            pair["candidate"]["execution"]["primaryExecutionId"],
        )
        ui_pair = next(
            item for item in report["performance"]["pairs"]
            if item["pairId"] == "performance-00:ui"
        )
        self.assertEqual(ui_pair["status"], "usable")

    def test_ui_parent_repair_child_keeps_the_pair_and_repair_ids(self):
        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            paths = self.inputs(
                directory,
                ui_repair=True,
                candidate_latencies={"ui": 70.0, "external_mcp": 70.0},
            )
            code, report = self.run_cli(directory, paths)
        self.assertEqual(code, 0)
        self.assertEqual(report["performance"]["surfaces"]["ui"]["usablePairs"], 10)
        pair = next(
            item for item in report["performance"]["pairs"]
            if item["pairId"] == "performance-00:ui"
        )
        self.assertEqual(pair["status"], "usable")
        self.assertTrue(pair["baseline"]["execution"]["repairExecutionIds"])
        self.assertEqual(
            pair["baseline"]["execution"]["visibleExecutionId"],
            pair["baseline"]["execution"]["primaryExecutionId"],
        )

    def test_observed_or_unknown_replay_excludes_the_pair(self):
        replays = (
            ("unknown", {"status": "absent", "executionIds": []}),
            ("present", {"status": "present", "executionIds": [uuid_value(900)]}),
        )
        for name, replay in replays:
            def mutate(
                baseline_manifest, baseline_receipts,
                candidate_manifest, candidate_receipts, replay=replay,
            ):
                set_event(
                    candidate_manifest, candidate_receipts, 0,
                    "external_mcp", "replay", replay,
                )

            with self.subTest(replay=name), tempfile.TemporaryDirectory() as raw:
                directory = Path(raw)
                paths = self.inputs(directory, mutate=mutate)
                code, report = self.run_cli(directory, paths)
            performance = report["performance"]
            self.assertEqual(code, 1)
            self.assertIn(
                "candidate:manifest_replay_not_none",
                self.excluded_pair(report, "performance-00:external_mcp")["exclusionReasons"],
            )
            self.assertEqual(performance["verdict"], "incomplete")

    def test_ui_only_slots_are_paired_from_declarations_not_intersection(self):
        split = {"performance-00", "performance-01", "performance-02"}

        def drop_external(baseline_manifest, baseline_receipts, candidate_manifest, candidate_receipts):
            for manifest, receipts in (
                (baseline_manifest, baseline_receipts),
                (candidate_manifest, candidate_receipts),
            ):
                for case in manifest["cases"]:
                    if case["caseId"] in split:
                        case["surfaces"].pop("external_mcp")
                receipts[:] = [
                    receipt for receipt in receipts
                    if not (
                        receipt["caseId"] in split
                        and receipt["surface"] == "external_mcp"
                    )
                ]

        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            paths = self.inputs(
                directory,
                mutate=drop_external,
                candidate_latencies={"ui": 70.0, "external_mcp": 70.0},
            )
            code, report = self.run_cli(directory, paths)
        performance = report["performance"]
        self.assertEqual(performance["surfaces"]["ui"]["expectedPairs"], 10)
        self.assertEqual(performance["surfaces"]["ui"]["usablePairs"], 10)
        self.assertEqual(performance["surfaces"]["ui"]["gate"], "passed")
        self.assertEqual(performance["surfaces"]["external_mcp"]["expectedPairs"], 7)
        self.assertEqual(performance["surfaces"]["external_mcp"]["usablePairs"], 7)
        self.assertEqual(performance["surfaces"]["external_mcp"]["gate"], "incomplete")
        self.assertEqual(code, 1)

    def test_unready_or_error_answer_is_not_a_pair(self):
        def mutate(baseline_manifest, baseline_receipts, candidate_manifest, candidate_receipts):
            for receipt in candidate_receipts:
                if (receipt["caseId"], receipt["surface"]) == ("performance-00", surface):
                    receipt["readiness"][field] = value

        for surface, field, value, reason in (
            ("ui", "isError", True, "candidate:evidence_gap:readiness.error"),
            ("external_mcp", "clarificationRequired", True, "candidate:readiness_not_ready"),
            ("external_mcp", "answerDisposition", "non_terminal", "candidate:readiness_not_ready"),
            ("ui", "completionRequired", True, "candidate:readiness_not_ready"),
        ):
            with self.subTest(field=field), tempfile.TemporaryDirectory() as raw:
                directory = Path(raw)
                paths = self.inputs(
                    directory,
                    mutate=mutate,
                    candidate_latencies={"ui": 70.0, "external_mcp": 70.0},
                )
                code, report = self.run_cli(directory, paths)
            performance = report["performance"]
            self.assertEqual(code, 1)
            pair_id = f"performance-00:{surface}"
            pair = next(
                item for item in performance["pairs"] if item["pairId"] == pair_id
            )
            self.assertEqual(pair["status"], "excluded")
            self.assertIn(reason, pair["exclusionReasons"])
            self.assertEqual(performance["verdict"], "incomplete")

    def test_performance_arguments_are_all_or_none(self):
        with tempfile.TemporaryDirectory() as raw, contextlib.redirect_stderr(io.StringIO()):
            directory = Path(raw)
            paths = self.inputs(directory, pairs=1)
            options = {
                "--performance-plan": paths["plan"],
                "--baseline-manifest": paths["baseline_manifest"],
                "--baseline-receipts": paths["baseline_receipts"],
            }
            candidate = [
                "--suite", str(paths["suite"]),
                "--manifest", str(paths["candidate_manifest"]),
                "--receipts", str(paths["candidate_receipts"]),
            ]
            for count in range(1, len(options)):
                for subset in combinations(options, count):
                    output = directory / ("-".join(subset) + ".json")
                    supplied = [argument for key in subset for argument in (key, str(options[key]))]
                    with self.subTest(options=subset):
                        with self.assertRaises(SystemExit) as failure:
                            comparison.main(candidate + ["--output", str(output)] + supplied)
                        self.assertEqual(failure.exception.code, 2)
                        self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
