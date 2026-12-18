#!/usr/bin/env python3

from __future__ import annotations

import hashlib
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, call
from uuid import UUID


sys.path.insert(0, str(Path(__file__).resolve().parent))

import run_live_benchmark as benchmark  # noqa: E402
from apps.api.benchmarks.benchmark_test_support import (  # noqa: E402
    FIXTURE_CONVERSATION_ID,
    FIXTURE_TIMESTAMP,
    canonical_execution_detail,
)


RANK_RELEVANCE_GOLDEN_SUITE_NAMES = (
    "golden_api_baseline_suite.json",
    "golden_graph_multihop_suite.json",
)


def neutral_benchmark_case(case_id: str) -> benchmark.BenchmarkCase:
    """Minimal self-contained case with no expectations beyond verification."""
    return benchmark.BenchmarkCase(
        case_id=case_id,
        question="Neutral question?",
        search_query="neutral",
        expected_documents_contains=[],
        search_required_all=[],
        answer_required_all=[],
        answer_required_any=[],
        answer_opening_required_any=[],
        answer_forbidden_any=[],
        min_chunk_reference_count=0,
        min_prepared_segment_reference_count=0,
        min_technical_fact_reference_count=0,
        min_entity_reference_count=0,
        min_relation_reference_count=0,
        expected_entity_reference_labels_contains=[],
        expected_relation_reference_text_contains=[],
        allowed_verification_states=["verified"],
        relevant_documents=[],
        relevant_chunks=[],
    )


class RankMetricTests(unittest.TestCase):
    def test_hardening_top_document_substrings(self) -> None:
        _, cases, _ = benchmark.load_suite(Path(__file__).parent / "golden_hardening_suite.json")
        cases_by_id = {case.case_id: case for case in cases}
        for case_id, names in (
            ("zevrin_corpus_occurrence_count", ("zevrin_handoff_ru.md", "zevrin_transcript_ru.md")),
            ("zevrin_transcript_event_time", ("zevrin_transcript_ru.md",)),
        ):
            case = cases_by_id[case_id]
            for name in names:
                with self.subTest(case=case_id, name=name):
                    search = {"documentHits": [{
                        "document": {"documentId": str(UUID(int=101)), "fileName": name, "externalKey": name},
                        "score": 1.0, "chunkHits": [], "vectorChunkHits": [],
                    }]}
                    result = benchmark.evaluate_execution_detail(
                        case, canonical_execution_detail(question=case.question), search_payload=search,
                    )
                    self.assertNotIn("top_document", result["failedChecks"])
        case = cases_by_id["zevrin_transcript_event_time"]
        search["documentHits"][0]["document"]["fileName"] = "zevrin_handoff_ru.md"
        result = benchmark.evaluate_execution_detail(
            case, canonical_execution_detail(question=case.question), search_payload=search,
        )
        self.assertIn("top_document", result["failedChecks"])

    def test_normalized_name_collision_between_ids_does_not_match(self) -> None:
        case = neutral_benchmark_case("collision")
        case.relevant_documents = ["alpha beta.pdf"]
        case.expected_documents_contains = ["alpha beta.pdf"]
        hits = [{
            "document": {"documentId": str(UUID(int=101 + index)), "fileName": name, "externalKey": name},
            "score": 1.0, "chunkHits": [], "vectorChunkHits": [],
        } for index, name in enumerate(("alpha beta.pdf", "alpha—beta.pdf"))]
        result = benchmark.evaluate_execution_detail(
            case, canonical_execution_detail(question=case.question), search_payload={"documentHits": hits},
        )
        self.assertIsNone(result["rankMetrics"]["documents"]["firstRelevantRank"])
        self.assertIn("top_document", result["failedChecks"])
        catalog = benchmark.VerifiedCatalog([
            benchmark.VerifiedCorpusDocument(str(UUID(int=101 + index)), str(UUID(int=201 + index)), name)
            for index, name in enumerate(("alpha beta.pdf", "alpha—beta.pdf"))
        ])
        reference = [{"chunkId": str(UUID(int=301)), "documentId": str(UUID(int=101)),
                      "revisionId": str(UUID(int=201))}]
        self.assertEqual(benchmark.count_relevant_chunk_references(
            reference, case.relevant_documents, verified_catalog=catalog,
        ), 0)
        hits[1]["document"]["fileName"] = "alpha beta.pdf"
        result = benchmark.evaluate_execution_detail(
            case, canonical_execution_detail(question=case.question), search_payload={"documentHits": hits},
        )
        self.assertIsNone(result["rankMetrics"]["documents"]["firstRelevantRank"])
        hits[1]["document"]["documentId"] = hits[0]["document"]["documentId"]
        result = benchmark.evaluate_execution_detail(
            case, canonical_execution_detail(question=case.question), search_payload={"documentHits": hits},
        )
        self.assertEqual(result["rankMetrics"]["documents"]["firstRelevantRank"], 1)

    def test_upload_format_identity_at_evaluation_entrypoint(self) -> None:
        _, cases, _ = benchmark.load_suite(Path(__file__).parent / "golden_upload_surface_suite.json")
        self.assertEqual([case.relevant_documents for case in cases], [
            ["upload_smoke_fixture.pdf"], ["upload_smoke_fixture.docx"],
            ["runtime_upload_check.pdf"], ["runtime_upload_check.docx"],
            ["runtime_upload_check.pptx"],
        ])
        pdf = cases[0]
        self.assertEqual(pdf.relevant_documents, ["upload_smoke_fixture.pdf"])
        docx_id, pdf_id = str(UUID(int=101)), str(UUID(int=102))
        def hit(identity: str, name: str) -> dict:
            return {"document": {"documentId": identity, "fileName": name, "externalKey": name},
                    "score": 1.0, "chunkHits": [], "vectorChunkHits": []}
        search = {"documentHits": [hit(docx_id, "upload_smoke_fixture.docx"),
                                   hit(pdf_id, "upload_smoke_fixture.pdf")]}
        detail = canonical_execution_detail(question=pdf.question)
        catalog = benchmark.VerifiedCatalog([
            benchmark.VerifiedCorpusDocument(docx_id, str(UUID(int=201)), "upload_smoke_fixture.docx"),
            benchmark.VerifiedCorpusDocument(pdf_id, str(UUID(int=202)), "upload_smoke_fixture.pdf"),
        ])
        result = benchmark.evaluate_execution_detail(pdf, detail, search_payload=search, verified_catalog=catalog)
        self.assertEqual(result["rankMetrics"]["documents"]["firstRelevantRank"], 2)
        self.assertIn("top_document", result["failedChecks"])
        pdf.relevant_documents = [pdf_id]
        result = benchmark.evaluate_execution_detail(pdf, detail, search_payload=search, verified_catalog=catalog)
        self.assertEqual(result["rankMetrics"]["documents"]["firstRelevantRank"], 2)
        search["documentHits"][0]["document"]["fileName"] = "upload_smoke_fixture.pdf"
        result = benchmark.evaluate_execution_detail(pdf, detail, search_payload=search, verified_catalog=catalog)
        self.assertIn("top_document", result["failedChecks"])
        pdf.relevant_documents = ["upload_smoke_fixture.pdf"]
        result = benchmark.evaluate_execution_detail(pdf, detail, search_payload=search, verified_catalog=catalog)
        self.assertEqual(result["rankMetrics"]["documents"]["firstRelevantRank"], 2)
        compact = benchmark.VerifiedCatalog([catalog.by_id[docx_id]], ambiguous_name_keys=["upload_smoke_fixture"])
        result = benchmark.evaluate_execution_detail(pdf, detail, search_payload=search, verified_catalog=compact)
        self.assertEqual(result["rankMetrics"]["documents"]["firstRelevantRank"], 2)
        references = [{"chunkId": str(UUID(int=301)), "documentId": pdf_id, "revisionId": str(UUID(int=202))}]
        self.assertEqual(benchmark.count_relevant_chunk_references(references, pdf.relevant_documents, verified_catalog=catalog), 1)
        self.assertEqual(benchmark.count_relevant_chunk_references(references, ["upload_smoke_fixture"], verified_catalog=catalog), 0)
        self.assertFalse(benchmark.document_matches(
            None, "upload_smoke_fixture.pdf.txt",
            benchmark.relevant_document_matchers(pdf.relevant_documents), set(), set(),
        ))
        references[0]["revisionId"] = str(UUID(int=201))
        self.assertEqual(benchmark.count_relevant_chunk_references(references, pdf.relevant_documents, verified_catalog=catalog), 0)

    def test_rank_does_not_determine_neutral_strict_pass(self) -> None:
        case = neutral_benchmark_case("neutral-rank")
        case.relevant_documents = ["missing.pdf"]
        result = benchmark.evaluate_execution_detail(
            case, canonical_execution_detail(question=case.question),
            search_payload={"documentHits": []},
        )
        self.assertIsNone(result["rankMetrics"]["documents"]["firstRelevantRank"])
        self.assertTrue(result["strictCasePass"])

    def test_unranked_chunk_requires_a_real_citation_not_a_search_score(self) -> None:
        detail = canonical_execution_detail(with_chunk=True)
        row = detail["chunkReferences"][0]
        row.update(rank=None, score=None, documentId=str(UUID(int=20)), revisionId=str(UUID(int=21)))
        text = "Счёт:\n  " + "я" * 314 + " 7"
        row["excerpt"] = "Счёт: " + "я" * 314 + "…"
        end = len(text.encode())
        link = {"sourceId": "s1", "quote": "7", "span": {"start": end - 1, "end": end}}
        source = {
            "sourceId": "s1", "text": text, "textSha256": hashlib.sha256(text.encode()).hexdigest(),
            "locator": {"kind": "chunk", "chunk_id": row["chunkId"]},
            "documentId": row["documentId"], "documentRevisionId": row["revisionId"],
        }
        outcome = {
            "status": "completed", "assessment": {
                "units": [{"support": "supported", "evidence": [link]}], "missingCaveats": [],
            },
        }
        detail["semanticVerification"] = {"outcome": outcome, "sources": [source]}
        self.assertEqual(benchmark.canonical_turn_payload(detail)["referenceCount"], 1)
        row["sourceAccess"] = {
            "kind": "stored_document",
            "href": f"/v1/content/documents/{row['documentId']}/source?revisionId={row['revisionId']}",
        }
        self.assertEqual(benchmark.canonical_turn_payload(detail)["referenceCount"], 1)
        for obj, key, wrong in (
            (row["sourceAccess"], "href", None), (row, "excerpt", "Счёт: 8"),
            (row, "rank", 1), (row, "score", 0), (row, "revisionId", str(UUID(int=22))),
            (outcome, "status", "failed"), (source, "text", "7"), (link, "quote", "8"),
            (link, "sourceId", "unrelated"), (link["span"], "end", end + 1),
        ):
            with self.subTest(key=key):
                original, obj[key] = obj[key], wrong
                with self.assertRaises(ValueError):
                    benchmark.canonical_turn_payload(detail)
                obj[key] = original

    def test_rank_relevance_registry_matches_and_hydrates_golden_suites(self) -> None:
        suite_directory = Path(__file__).resolve().parent
        registry = benchmark.load_rank_relevance(
            suite_directory / "rank_relevance.json"
        )
        expected_suites: dict[str, list[benchmark.BenchmarkCase]] = {}

        for suite_name in RANK_RELEVANCE_GOLDEN_SUITE_NAMES:
            _, cases, payload = benchmark.load_suite(suite_directory / suite_name)
            suite_id = payload.get("suiteId")
            self.assertIsInstance(suite_id, str)
            assert isinstance(suite_id, str)
            self.assertNotIn(suite_id, expected_suites)
            expected_suites[suite_id] = cases

        self.assertEqual(set(registry), set(expected_suites))

        for suite_id, loaded_cases in expected_suites.items():
            with self.subTest(suite=suite_id):
                suite_relevance = registry[suite_id]
                self.assertIsInstance(suite_relevance, dict)
                case_relevance = suite_relevance.get("cases")
                self.assertIsInstance(case_relevance, dict)
                assert isinstance(case_relevance, dict)
                self.assertEqual(
                    set(case_relevance),
                    {case.case_id for case in loaded_cases},
                )

                for case in loaded_cases:
                    with self.subTest(suite=suite_id, case=case.case_id):
                        expected_relevance = case_relevance[case.case_id]
                        self.assertIsInstance(expected_relevance, dict)
                        assert isinstance(expected_relevance, dict)
                        self.assertEqual(
                            benchmark.suite_case_rank_relevance(
                                registry,
                                suite_id,
                                case.case_id,
                            ),
                            expected_relevance,
                        )

                        expected_chunks = expected_relevance.get("relevantChunks")
                        self.assertIsInstance(expected_chunks, list)
                        self.assertTrue(expected_chunks)
                        self.assertEqual(case.relevant_chunks, expected_chunks)

                        if "relevantDocuments" in expected_relevance:
                            expected_documents = expected_relevance[
                                "relevantDocuments"
                            ]
                            self.assertIsInstance(expected_documents, list)
                            self.assertTrue(expected_documents)
                            self.assertEqual(
                                case.relevant_documents,
                                expected_documents,
                            )

    def test_golden_suites_allow_only_successful_verification_states(self) -> None:
        for path in benchmark.default_suite_paths():
            with self.subTest(suite=path.name):
                _, cases, _ = benchmark.load_suite(path)
                self.assertTrue(cases)
                for case in cases:
                    self.assertTrue(case.allowed_verification_states)
                    self.assertLessEqual(
                        set(case.allowed_verification_states),
                        {"verified", "partially_supported"},
                    )

    def test_golden_answer_required_any_has_no_weak_standalone_tokens(self) -> None:
        for path in benchmark.default_suite_paths():
            _, cases, _ = benchmark.load_suite(path)
            for case in cases:
                for token in case.answer_required_any:
                    with self.subTest(suite=path.name, case=case.case_id, token=token):
                        self.assertGreaterEqual(len(token), 3)
                        self.assertFalse(token.isdecimal())

    def test_pending_transition_forbidden_patterns_are_relation_scoped(self) -> None:
        suite_directory = Path(__file__).resolve().parent
        _, cases, _ = benchmark.load_suite(suite_directory / "golden_code_suite.json")
        case = next(case for case in cases if case.case_id == "rust_pending_transitions")
        correct_answer = (
            "Pending transitions to PaymentProcessing or Cancelled. "
            "Shipped, Delivered, and Refunded occur later and are not direct "
            "transitions from Pending."
        )

        self.assertFalse(benchmark.contains_any(correct_answer, case.answer_forbidden_any))
        self.assertFalse(
            benchmark.matches_any_regex(correct_answer, case.answer_forbidden_regex_any)
        )
        for wrong_answer in (
            "Pending transitions directly to Shipped.",
            "Pending -> Delivered.",
            "Valid transitions from Pending include PaymentProcessing and Refunded.",
            "Refunded is a valid transition from Pending.",
        ):
            with self.subTest(answer=wrong_answer):
                self.assertTrue(
                    benchmark.matches_any_regex(
                        wrong_answer,
                        case.answer_forbidden_regex_any,
                    )
                )

    def test_eks_scaling_assertion_rejects_instance_types_without_limits(self) -> None:
        suite_directory = Path(__file__).resolve().parent
        _, cases, _ = benchmark.load_suite(
            suite_directory / "golden_programming_suite.json"
        )
        case = next(case for case in cases if case.case_id == "terraform_eks_node_groups")
        incomplete_answer = (
            "The application node group uses m6i.xlarge and the system node group "
            "uses t3.large."
        )
        correct_answer = f"{incomplete_answer} The application group scales up to 10 nodes."

        self.assertTrue(benchmark.contains_all(incomplete_answer, case.answer_required_all))
        self.assertFalse(benchmark.contains_any(incomplete_answer, case.answer_required_any))
        self.assertTrue(benchmark.contains_any(correct_answer, case.answer_required_any))

    def test_enterprise_discount_requires_the_percentage_in_context(self) -> None:
        suite_directory = Path(__file__).resolve().parent
        _, cases, _ = benchmark.load_suite(
            suite_directory / "golden_multiformat_suite.json"
        )
        case = next(
            case for case in cases if case.case_id == "xlsx_enterprise_renewal_policy"
        )

        self.assertFalse(
            benchmark.matches_any_regex(
                "Enterprise renewals require Finance Lead approval at 10 percent.",
                case.answer_required_regex_any,
            )
        )
        self.assertTrue(
            benchmark.matches_any_regex(
                "Enterprise renewals receive a 12% discount with Finance Lead approval.",
                case.answer_required_regex_any,
            )
        )

    def test_cross_domain_comparison_accepts_any_answering_document_at_rank_one(self) -> None:
        suite_directory = Path(__file__).resolve().parent
        _, cases, _ = benchmark.load_suite(
            suite_directory / "golden_programming_suite.json"
        )
        case = next(case for case in cases if case.case_id == "cross_domain_auth_comparison")

        self.assertEqual(
            set(case.expected_documents_contains),
            {
                "sample_rust_http_server",
                "sample_docker_compose",
                "sample_api_specification",
            },
        )

    def test_case_order_is_deterministic_for_a_round_and_permuted_between_rounds(self) -> None:
        cases = [self._case(f"case-{index}") for index in range(12)]

        first = benchmark.permute_cases_for_round(cases, "round-a", "suite-a")
        repeated = benchmark.permute_cases_for_round(cases, "round-a", "suite-a")
        next_round = benchmark.permute_cases_for_round(cases, "round-b", "suite-a")

        self.assertEqual(
            [case.case_id for case in first],
            [case.case_id for case in repeated],
        )
        self.assertNotEqual(
            [case.case_id for case in first],
            [case.case_id for case in next_round],
        )
        self.assertEqual(
            {case.case_id for case in first},
            {case.case_id for case in cases},
        )

    @staticmethod
    def _case(case_id: str) -> benchmark.BenchmarkCase:
        return benchmark.BenchmarkCase(
            case_id=case_id,
            question=f"Neutral question {case_id}?",
            search_query="neutral",
            expected_documents_contains=[],
            search_required_all=[],
            answer_required_all=[],
            answer_required_any=[],
            answer_opening_required_any=[],
            answer_forbidden_any=[],
            min_chunk_reference_count=0,
            min_prepared_segment_reference_count=0,
            min_technical_fact_reference_count=0,
            min_entity_reference_count=0,
            min_relation_reference_count=0,
            expected_entity_reference_labels_contains=[],
            expected_relation_reference_text_contains=[],
            allowed_verification_states=["verified"],
            relevant_documents=[],
            relevant_chunks=[],
        )

    def test_compute_rank_metrics_reports_hits_and_mrr(self) -> None:
        metrics = benchmark.compute_rank_metrics(["alpha", "beta", "gamma"], {"gamma"})

        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertFalse(metrics["hit@1"])
        self.assertTrue(metrics["hit@3"])
        self.assertEqual(metrics["firstRelevantRank"], 3)
        self.assertEqual(metrics["mrr"], 0.333333)

    def test_compute_rank_metrics_omits_absent_relevance(self) -> None:
        self.assertIsNone(benchmark.compute_rank_metrics(["alpha"], set()))

    def test_compute_marker_rank_metrics_matches_chunk_content(self) -> None:
        metrics = benchmark.compute_marker_rank_metrics(
            [
                "unrelated preface",
                "The selected path is Bridge Gamma Route.",
            ],
            ["Bridge Gamma Route"],
        )

        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertFalse(metrics["hit@1"])
        self.assertTrue(metrics["hit@3"])
        self.assertEqual(metrics["firstRelevantRank"], 2)
        self.assertEqual(metrics["mrr"], 0.5)

    def test_search_summary_preserves_zero_scores_and_result_order(self) -> None:
        chunks = [
            {"chunkId": text, "contentText": text, "normalizedText": text, "score": score}
            for text, score in (("first", 0.25), ("second", 0.0))
        ]
        hit = {
            "document": {"documentId": "document-1", "externalKey": "source"},
            "score": 0.0,
            "lexicalScore": 0.5,
            "chunkHits": chunks,
            "vectorChunkHits": [{"chunkId": "second", "score": 0.0}],
        }
        payload = {"documentHits": [hit]}
        summaries, _, texts = benchmark.summarize_search_hits(payload)
        self.assertEqual(texts, ["first", "second"])
        self.assertEqual([c["score"] for c in summaries[0]["chunkHits"]], [0.25, 0.0])
        self.assertEqual(summaries[0]["vectorChunkHits"][0]["score"], 0.0)
        self.assertEqual(summaries[0]["score"], 0.0)
        for item in (hit, chunks[0], hit["vectorChunkHits"][0]):
            score = item.pop("score")
            with self.assertRaisesRegex(ValueError, "score"):
                benchmark.summarize_search_hits(payload)
            item["score"] = score

    def test_search_summary_rejects_noncanonical_wire_aliases(self) -> None:
        payload = {
            "documentHits": [
                {
                    "document": {
                        "document_id": "document-1",
                        "fileName": "source.md",
                        "externalKey": "source",
                    },
                    "chunkHits": [],
                    "vectorChunkHits": [],
                    "score": 1.0,
                }
            ]
        }
        with self.assertRaisesRegex(ValueError, "canonical documentId"):
            benchmark.summarize_search_hits(payload)

    def test_turn_execution_rejects_noncanonical_execution_id_alias(self) -> None:
        class AliasClient:
            def post_json(self, path: str, _payload: dict) -> dict:
                if path.endswith("/search"):
                    return {"documentHits": []}
                payload = canonical_execution_detail(question="Neutral question?")
                payload["execution"]["executionId"] = payload["execution"].pop("id")
                return payload

        client = AliasClient()
        case = neutral_benchmark_case("alias")
        with self.assertRaisesRegex(ValueError, "canonical execution.id"):
            benchmark.run_case(
                client=client,
                workspace_id="00000000-0000-4000-8000-000000000007",
                library_id="00000000-0000-4000-8000-000000000008",
                session_id=FIXTURE_CONVERSATION_ID,
                case=case,
                query_top_k=8,
            )

    def test_turn_execution_rejects_noncanonical_execution_state_alias(self) -> None:
        class AliasClient:
            def post_json(self, path: str, _payload: dict) -> dict:
                payload = canonical_execution_detail(question="Neutral question?")
                payload["execution"]["execution_state"] = payload["execution"].pop(
                    "lifecycleState"
                )
                return payload

        client = AliasClient()
        case = neutral_benchmark_case("alias")
        with self.assertRaisesRegex(ValueError, "canonical execution.lifecycleState"):
            benchmark.run_case(
                client=client,
                workspace_id="00000000-0000-4000-8000-000000000007",
                library_id="00000000-0000-4000-8000-000000000008",
                session_id=FIXTURE_CONVERSATION_ID,
                case=case,
                query_top_k=8,
            )

    def test_window_references_have_scalar_offsets_and_are_not_chunks(self) -> None:
        case = neutral_benchmark_case("window")
        case.min_chunk_reference_count = 1
        case.min_prepared_segment_reference_count = 1
        detail = canonical_execution_detail(question=case.question)
        window = {
            "executionId": detail["execution"]["id"],
            "documentId": "00000000-0000-4000-8000-000000000022",
            "revisionId": "00000000-0000-4000-8000-000000000023",
            "documentTitle": "Notes",
            "sliceStartOffset": 7,
            "sliceEndOffset": 10,
            "excerpt": "Я🎵a",
            "semanticSourceId": "source-1",
            "rank": 1,
        }
        detail["documentWindowReferences"] = [window]
        summary = {"totalCount": 2, "returnedCount": 1, "truncated": True}
        detail["referenceSummary"] = summary
        self.assertEqual(benchmark.canonical_turn_payload(detail)["referenceCount"], 1)
        result = benchmark.evaluate_execution_detail(case, detail, search_payload={"documentHits": []})
        self.assertEqual(result["documentWindowReferenceCount"], 1)
        self.assertEqual(result["failedChecks"], ["chunk_references", "prepared_segment_references"])
        for change in (
            {"executionId": window["documentId"]}, {"revisionId": "missing"},
            {"documentId": None}, {"rank": 0}, {"sliceStartOffset": False},
            {"sliceEndOffset": 7}, {"sliceEndOffset": 7 + len(window["excerpt"].encode())},
            {"excerpt": None}, {"documentTitle": None}, {"semanticSourceId": 1},
            {"sourceAccess": {"kind": "stored_document"}},
        ):
            with self.subTest(change=change), self.assertRaises(ValueError):
                benchmark.canonical_turn_payload({**detail, "documentWindowReferences": [{**window, **change}]})
        for change in ({"returnedCount": 0}, {"totalCount": 0}, {"truncated": False}):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "referenceSummary"):
                benchmark.canonical_turn_payload({**detail, "referenceSummary": {**summary, **change}})
        del detail["documentWindowReferences"]
        del detail["referenceSummary"]
        with self.assertRaisesRegex(ValueError, "complete AssistantExecutionDetail"):
            benchmark.canonical_turn_payload(detail)

    def test_chunk_reference_minimum_counts_only_named_relevant_documents(self) -> None:
        case = neutral_benchmark_case("relevant-chunks")
        case.min_chunk_reference_count = 2
        case.relevant_documents = ["Guide.md"]
        detail = canonical_execution_detail(question=case.question)
        execution_id = detail["execution"]["id"]
        detail["chunkReferences"] = [
            {
                "executionId": execution_id,
                "chunkId": "00000000-0000-4000-8000-000000000031",
                "revisionId": "00000000-0000-4000-8000-000000000032",
                "documentId": "00000000-0000-4000-8000-000000000033",
                "documentTitle": "guide.md",
                "rank": 1,
                "score": 1.0,
            },
            {
                "executionId": execution_id,
                "chunkId": "00000000-0000-4000-8000-000000000034",
                "revisionId": "00000000-0000-4000-8000-000000000035",
                "documentId": "00000000-0000-4000-8000-000000000036",
                "documentTitle": "other.md",
                "rank": 2,
                "score": 0.5,
            },
        ]
        detail["documentWindowReferences"] = [{
            "executionId": execution_id,
            "documentId": "00000000-0000-4000-8000-000000000033",
            "revisionId": "00000000-0000-4000-8000-000000000032",
            "documentTitle": "guide.md",
            "sliceStartOffset": 0,
            "sliceEndOffset": 6,
            "excerpt": "answer",
            "semanticSourceId": "source-1",
            "rank": 1,
        }]

        catalog = benchmark.VerifiedCatalog([
            benchmark.VerifiedCorpusDocument(row["documentId"], row["revisionId"], name)
            for row, name in zip(detail["chunkReferences"], ["guide.md", "other.md"], strict=True)
        ])
        result = benchmark.evaluate_execution_detail(
            case, detail, search_payload={"documentHits": []}, verified_catalog=catalog
        )
        self.assertEqual(result["chunkReferenceCount"], 1)
        self.assertEqual(result["documentWindowReferenceCount"], 1)
        self.assertFalse(result["graphUsagePass"])
        self.assertIn("chunk_references", result["failedChecks"])

    def test_chunk_reference_matches_relevant_document_id_from_search_identity(self) -> None:
        case = neutral_benchmark_case("document-identity")
        case.min_chunk_reference_count = 1
        case.relevant_documents = ["guide.md"]
        detail = canonical_execution_detail(question=case.question)
        relevant_document_id = "00000000-0000-4000-8000-000000000041"
        detail["chunkReferences"] = [{
            "executionId": detail["execution"]["id"],
            "chunkId": "00000000-0000-4000-8000-000000000042",
            "documentId": relevant_document_id,
            "rank": 1,
            "score": 1.0,
        }]
        search_payload = {"documentHits": [{
            "document": {
                "documentId": relevant_document_id,
                "fileName": "guide.md",
                "externalKey": "guide.md",
            },
            "chunkHits": [],
            "vectorChunkHits": [],
            "score": 1.0,
        }]}

        result = benchmark.evaluate_execution_detail(
            case, detail, search_payload=search_payload
        )

        self.assertEqual(result["chunkReferenceCount"], 1)
        self.assertNotIn("chunk_references", result["failedChecks"])
        self.assertTrue(result["graphUsagePass"])

        detail["chunkReferences"][0]["documentTitle"] = "guide.md"
        search_payload["documentHits"][0]["document"]["fileName"] = "foreign.md"
        result = benchmark.evaluate_execution_detail(case, detail, search_payload=search_payload)
        self.assertEqual(result["chunkReferenceCount"], 0)
        self.assertIn("chunk_references", result["failedChecks"])

    def test_verified_catalog_chunk_admission_requires_known_revision_and_unambiguous_name(self) -> None:
        guide_id = "00000000-0000-4000-8000-000000000051"
        guide_rev = "00000000-0000-4000-8000-000000000052"
        other_id = "00000000-0000-4000-8000-000000000053"
        other_rev = "00000000-0000-4000-8000-000000000054"
        catalog = benchmark.VerifiedCatalog((
            benchmark.VerifiedCorpusDocument(guide_id, guide_rev, "guide.md"),
            benchmark.VerifiedCorpusDocument(other_id, other_rev, "other.md"),
        ))

        def ref(document_id, revision, title="guide.md", *, chunk=55):
            row = {
                "executionId": "00000000-0000-4000-8000-000000000001",
                "chunkId": f"00000000-0000-4000-8000-{chunk:012d}",
                "documentId": document_id,
                "documentTitle": title,
                "rank": 1,
                "score": 1.0,
            }
            if revision is not None:
                row["revisionId"] = revision
            return row

        refs = [
            ref(guide_id, guide_rev, "other.md"),
            ref(other_id, other_rev, chunk=57),
            ref("00000000-0000-4000-8000-000000000056", guide_rev, chunk=58),
            ref(guide_id, other_rev, chunk=59),
            ref(guide_id, None, chunk=60),
        ]
        self.assertEqual(
            benchmark.count_relevant_chunk_references(
                refs, ["guide.md"], verified_catalog=catalog
            ),
            1,
        )
        self.assertEqual(
            benchmark.count_relevant_chunk_references(
                [ref(other_id, other_rev, "other.md")],
                [other_id],
                verified_catalog=catalog,
            ),
            1,
        )
        self.assertEqual(benchmark.count_relevant_chunk_references(refs, ["guide.md"]), 0)
        self.assertEqual(
            benchmark.count_relevant_chunk_references(refs, [], verified_catalog=catalog), 2
        )
        self.assertEqual(
            benchmark.count_relevant_chunk_references(refs + refs, [], verified_catalog=catalog), 2
        )
        for other in refs[1:]:
            duplicate = {**other, "chunkId": refs[0]["chunkId"]}
            for pair in ([refs[0], duplicate], [duplicate, refs[0]]):
                with self.subTest(pair=pair), self.assertRaisesRegex(
                    ValueError, "conflicting document revisions"
                ):
                    benchmark.count_relevant_chunk_references(pair, [], verified_catalog=catalog)

    def test_verified_catalog_rejects_ambiguous_names_and_uuid_named_foreign_file(self) -> None:
        first_id = "00000000-0000-4000-8000-000000000071"
        first_rev = "00000000-0000-4000-8000-000000000072"
        foreign_id = "00000000-0000-4000-8000-000000000073"
        foreign_rev = "00000000-0000-4000-8000-000000000074"
        md_id = "00000000-0000-4000-8000-000000000075"
        md_rev = "00000000-0000-4000-8000-000000000076"
        txt_id = "00000000-0000-4000-8000-000000000077"
        txt_rev = "00000000-0000-4000-8000-000000000078"
        catalog = benchmark.VerifiedCatalog((
            benchmark.VerifiedCorpusDocument(first_id, first_rev, "real.md"),
            benchmark.VerifiedCorpusDocument(foreign_id, foreign_rev, f"{first_id}.md"),
            benchmark.VerifiedCorpusDocument(md_id, md_rev, "guide.md"),
            benchmark.VerifiedCorpusDocument(txt_id, txt_rev, "guide.txt"),
        ))

        def count(document_id, revision, relevant, title="foreign.md"):
            return benchmark.count_relevant_chunk_references(
                [{"chunkId": "00000000-0000-4000-8000-000000000079",
                  "documentId": document_id, "revisionId": revision, "documentTitle": title}],
                relevant,
                verified_catalog=catalog,
            )

        self.assertEqual(count(foreign_id, foreign_rev, [first_id], title=first_id), 0)
        self.assertEqual(count(first_id, first_rev, [first_id]), 1)
        self.assertEqual(count(md_id, md_rev, ["guide"], title="guide.md"), 0)
        self.assertEqual(count(md_id, md_rev, [md_id]), 1)
        records = benchmark.compact_verified_catalog(catalog, [{"documentId": md_id}])
        self.assertEqual([row["documentId"] for row in records], [md_id])
        self.assertTrue(records[0]["ambiguousFileName"])
        restored = benchmark.parse_verified_catalog(records, [{"documentId": md_id}])
        self.assertEqual(
            benchmark.count_relevant_chunk_references(
                [{"chunkId": "00000000-0000-4000-8000-000000000079",
                  "documentId": md_id, "revisionId": md_rev}],
                ["guide"],
                verified_catalog=restored,
            ),
            0,
        )

    def test_relation_reference_rejects_noncanonical_normalized_assertion_alias(self) -> None:
        with self.assertRaisesRegex(ValueError, "canonical normalizedAssertion"):
            benchmark.relation_references_contain_all_text(
                [{"normalized_assertion": "A relates to B"}], ["relates"]
            )

    def test_timed_answer_runs_before_auxiliary_rank_search(self) -> None:
        events: list[str] = []

        class FakeClient:
            def post_json(self, path: str, payload: dict) -> dict:
                del payload
                events.append(f"post:{path}")
                if path.endswith("/search"):
                    return {"documentHits": []}
                return canonical_execution_detail(
                    "A grounded answer.", question="Neutral question?"
                )

            def get_json(self, path: str, **kwargs: object) -> dict:
                del kwargs
                events.append(f"get:{path}")
                if path.startswith("/query/executions/"):
                    return canonical_execution_detail(
                        "A grounded answer.", question="Neutral question?"
                    )
                return {"documentHits": []}

        case = neutral_benchmark_case("order")

        benchmark.run_case(
            client=FakeClient(),
            workspace_id="00000000-0000-4000-8000-000000000007",
            library_id="00000000-0000-4000-8000-000000000008",
            session_id=FIXTURE_CONVERSATION_ID,
            case=case,
            query_top_k=8,
        )

        self.assertEqual(
            events,
            [
                f"post:/query/sessions/{FIXTURE_CONVERSATION_ID}/turns",
                "get:/query/executions/00000000-0000-4000-8000-000000000001",
                "get:/billing/executions/query_execution/00000000-0000-4000-8000-000000000001",
                "post:/knowledge/libraries/00000000-0000-4000-8000-000000000008/search",
            ],
        )

    def test_case_metadata_preserves_case_identity_and_expectations(self) -> None:
        case = benchmark.BenchmarkCase(
            case_id="case-1",
            question="What is the configured value?",
            search_query="configured value",
            expected_documents_contains=["guide"],
            search_required_all=["configured"],
            answer_required_all=["value"],
            answer_required_any=["exact"],
            answer_opening_required_any=["configured"],
            answer_forbidden_any=["unsupported"],
            min_chunk_reference_count=1,
            min_prepared_segment_reference_count=2,
            min_technical_fact_reference_count=3,
            min_entity_reference_count=4,
            min_relation_reference_count=5,
            expected_entity_reference_labels_contains=["setting"],
            expected_relation_reference_text_contains=["configured"],
            allowed_verification_states=["verified"],
            relevant_documents=["guide"],
            relevant_chunks=["configured value"],
        )

        metadata = benchmark.case_metadata(case)

        self.assertEqual(
            metadata,
            {
                "caseId": "case-1",
                "caseDefinitionSha256": benchmark.case_definition_sha256(case),
                "question": "What is the configured value?",
                "searchQuery": "configured value",
                "relevantDocuments": ["guide"],
                "relevantChunks": ["configured value"],
                "minChunkReferenceCount": 1,
                "minPreparedSegmentReferenceCount": 2,
                "minTechnicalFactReferenceCount": 3,
                "minEntityReferenceCount": 4,
                "minRelationReferenceCount": 5,
                "expectedEntityReferenceLabelsContains": ["setting"],
                "expectedRelationReferenceTextContains": ["configured"],
                "allowedVerificationStates": ["verified"],
            },
        )

    def test_failed_case_result_is_summary_compatible_and_strict_failing(self) -> None:
        case = neutral_benchmark_case("broken")

        record = benchmark.failed_case_result(case, RuntimeError("boom"))
        summary = benchmark.build_summary([record])

        self.assertFalse(record["strictCasePass"])
        self.assertEqual(record["failedChecks"], ["case_execution_error"])
        self.assertEqual(record["caseExecutionError"], "RuntimeError: boom")
        self.assertEqual(summary["totalCases"], 1)
        self.assertEqual(summary["strictCasePassCount"], 0)
        self.assertEqual(summary["failureReasonCounts"], {"case_execution_error": 1})


class CorpusAttestationTests(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.workspace = str(UUID(int=1))
        self.library = str(UUID(int=2))
        self.paths = [Path(directory.name) / name for name in ("first.md", "second.md", "third.md")]
        self.rows = []
        self.sources = {}
        for index, path in enumerate(self.paths):
            document_id = str(UUID(int=10 + index))
            revision = str(UUID(int=20 + index))
            path.write_bytes(path.name.encode())
            self.sources[f"/content/documents/{document_id}/source?revisionId={revision}"] = path.read_bytes()
            self.rows.append({
                "workspaceId": self.workspace, "libraryId": self.library,
                "id": document_id, "readableRevisionId": revision,
                "fileName": path.name, "documentState": "active", "status": "ready",
            })
        self.page = {
            "items": self.rows, "totalCount": len(self.rows),
            "scopePending": False, "snapshotAt": FIXTURE_TIMESTAMP,
        }
        self.client = Mock(spec=benchmark.BenchmarkClient)
        self.client.get_bytes.side_effect = self.sources.__getitem__

    def verify(self, *pages):
        self.client.get_json.side_effect = pages
        return benchmark.verify_server_corpus_bytes(
            self.client, benchmark._expected_documents_by_name(self.paths),
            workspace_id=self.workspace, library_id=self.library,
        )

    def test_normalized_full_name_collision_rejected_before_io_and_projection(self) -> None:
        paths = [Path("/fixtures/Project A.md"), Path("/fixtures/Project  A.md")]
        with self.assertRaisesRegex(ValueError, "normalized filename is ambiguous"):
            benchmark._expected_documents_by_name(paths)
        with self.assertRaisesRegex(ValueError, "normalized filename is ambiguous"):
            benchmark.verify_server_corpus_bytes(
                self.client, {path.name: path for path in paths},
                workspace_id=self.workspace, library_id=self.library,
            )
        self.client.get_json.assert_not_called()
        self.client.get_bytes.assert_not_called()
        documents = [
            benchmark.VerifiedCorpusDocument(str(UUID(int=101 + index)), str(UUID(int=201 + index)), path.name)
            for index, path in enumerate(paths)
        ]
        reference = [{"chunkId": str(UUID(int=301)), "documentId": documents[0].document_id,
                      "revisionId": documents[0].revision_id}]
        catalog = benchmark.VerifiedCatalog(documents)
        self.assertEqual(benchmark.count_relevant_chunk_references(reference, [paths[0].name], verified_catalog=catalog), 0)
        with self.assertRaisesRegex(ValueError, "normalized filename is ambiguous"):
            benchmark.compact_verified_catalog(catalog, reference)

    def test_same_stem_different_extensions_round_trip(self) -> None:
        paths = [Path("/fixtures/Project A.pdf"), Path("/fixtures/Project A.docx")]
        self.assertEqual(len(benchmark._expected_documents_by_name(paths)), 2)
        documents = [
            benchmark.VerifiedCorpusDocument(str(UUID(int=101 + index)), str(UUID(int=201 + index)), path.name)
            for index, path in enumerate(paths)
        ]
        reference = [{"chunkId": str(UUID(int=301)), "documentId": documents[0].document_id,
                      "revisionId": documents[0].revision_id}]
        catalog = benchmark.VerifiedCatalog(documents)
        compact = benchmark.compact_verified_catalog(catalog, reference)
        parsed = benchmark.parse_verified_catalog(compact, reference)
        for relevant in ([paths[0].name], [documents[0].document_id]):
            self.assertEqual(benchmark.count_relevant_chunk_references(reference, relevant, verified_catalog=catalog), 1)
            self.assertEqual(benchmark.count_relevant_chunk_references(reference, relevant, verified_catalog=parsed), 1)

    def test_upload_target_must_belong_to_requested_workspace(self) -> None:
        target = {"workspaceId": self.workspace, "id": self.library}
        for existing in (True, False):
            args = benchmark.parse_args(["--workspace-id", self.workspace])
            if existing:
                args.library_id = self.library
            request = self.client.get_json if existing else self.client.post_json
            request.return_value = target
            self.assertEqual(benchmark.resolve_upload_library(self.client, args), target)
            for change in ({"workspaceId": self.library}, {"id": None}):
                request.return_value = {**target, **change}
                with self.subTest(existing=existing, change=change), self.assertRaises(ValueError):
                    benchmark.resolve_upload_library(self.client, args)
            if existing:
                request.return_value = dict(target, id=self.workspace)
                with self.assertRaises(ValueError):
                    benchmark.resolve_upload_library(self.client, args)

    def test_pages_match_exact_bytes_in_fixture_order(self) -> None:
        first = dict(self.page, items=self.rows[1:], nextCursor="YX_b-c")
        last = dict(self.page, items=self.rows[:1])
        verified = self.verify(first, last)
        base = f"/content/libraries/{self.library}/documents?limit=100"
        self.assertEqual(self.client.get_json.call_args_list, [call(base), call(base + "&cursor=YX_b-c")])
        self.assertEqual(
            list(verified.document_bytes.items()),
            [(path, path.read_bytes()) for path in self.paths],
        )
        self.assertEqual(
            tuple(verified.catalog.by_id.values()),
            tuple(
                benchmark.VerifiedCorpusDocument(
                    document_id=row["id"],
                    revision_id=row["readableRevisionId"],
                    file_name=row["fileName"],
                )
                for row in self.rows
            ),
        )
        self.assertEqual(self.client.get_bytes.call_count, len(self.paths))
        self.sources[next(iter(self.sources))] = b"changed"
        with self.assertRaisesRegex(RuntimeError, "bytes differ"):
            self.verify(self.page)

    def test_wrong_owner_publication_or_duplicate_fails_before_downloads(self) -> None:
        first = self.rows[0]
        for field, value in (
            ("workspaceId", self.library), ("libraryId", self.workspace),
            ("documentState", "deleted"), ("status", "processing"),
            ("id", "invalid"), ("id", first["id"]), ("readableRevisionId", None),
            ("readableRevisionId", first["readableRevisionId"]),
            ("fileName", first["fileName"]), ("fileName", "unexpected.md"),
        ):
            with self.subTest(field=field, value=value), self.assertRaises(ValueError):
                last = {**self.rows[-1], field: value}
                self.verify(dict(self.page, items=[*self.rows[:-1], last]))
        extra = dict(self.rows[-1], status="processing", fileName="extra.md")
        with self.assertRaises(ValueError):
            self.verify(dict(self.page, items=[*self.rows, extra], totalCount=4))
        self.client.get_bytes.assert_not_called()

    def test_pagination_must_finish_once_on_one_snapshot(self) -> None:
        first = dict(self.page, items=self.rows[:1], nextCursor="YX")
        for changes in (
            {"scopePending": True}, {"totalCount": 3.0}, {"items": None},
            {"items": []}, {"nextCursor": "YX"}, {"nextCursor": False},
            {"nextCursor": "bad cursor"}, {"snapshotAt": "2026-09-01T00:00:00Z"},
        ):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.verify(first, {**first, "items": self.rows[1:2], "nextCursor": "Yg", **changes})
        with self.assertRaises(ValueError):
            self.verify(dict(self.page, items=self.rows[:1]))
        with self.assertRaises(ValueError):
            self.verify(dict(self.page, nextCursor="YX"))
        self.client.get_bytes.assert_not_called()


if __name__ == "__main__":
    unittest.main()
