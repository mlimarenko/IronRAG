from __future__ import annotations

import contextlib
import copy
import io
import json
import sys
import unittest
from pathlib import Path
from unittest import mock

import requests

sys.path.insert(0, str(Path(__file__).resolve().parent))

import compare_benchmarks as comparison
import run_live_benchmark as benchmark
from test_latency_regression import baseline_matrix, benchmark_case, candidate_matrix
from test_rank_metrics import neutral_benchmark_case

from apps.api.benchmarks.benchmark_test_support import (
    FIXTURE_CONVERSATION_ID,
    canonical_execution_detail,
)

EXECUTION_ID = "00000000-0000-4000-8000-000000000001"


def snapshot(execution_id=EXECUTION_ID, children=None):
    children = children or []
    return {
        "executionId": execution_id,
        "libraryId": "00000000-0000-4000-8000-000000000008",
        "capturedAt": "2026-08-26T00:00:01+00:00",
        "totalIterations": 1,
        "iterations": [{
            "iteration": 1,
            "childQueryExecutionIds": children,
            "childRuntimeExecutionIds": [
                canonical_execution_detail(execution_id=child)["execution"]["runtimeExecutionId"]
                for child in children
            ],
            "responseToolCalls": [
                {"name": "grounded_answer", "isError": False} for _ in children
            ],
        }],
    }


def evidence(amount="0.1", currency="USD", calls=2, unpriced=0):
    coverage = (
        "complete"
        if unpriced == 0
        else "partial"
        if amount and float(amount) > 0
        else "unknown"
    )
    return {
        "id": "cost-id",
        "owningExecutionKind": "query_execution",
        "owningExecutionId": EXECUTION_ID,
        "totalCost": None if coverage == "unknown" else amount,
        "currencyCode": None if coverage == "unknown" else currency,
        "providerCallCount": calls,
        "unpricedProviderCallCount": unpriced,
        "costCoverage": coverage,
        "updatedAt": "2026-10-22T00:00:00Z",
    }


def case(payload=None, case_id="one"):
    return {
        "caseId": case_id,
        "executionId": EXECUTION_ID,
        "executionCost": {
            "status": "measured",
            "evidence": {
                "rootExecutionId": EXECUTION_ID,
                "components": [
                    {
                        "billing": payload or evidence(),
                        "executionDetail": canonical_execution_detail(),
                        "llmContext": snapshot(),
                    }
                ],
            },
            "error": None,
        },
    }


def rebind_cost(record, execution_id):
    observation = record["executionCost"]["evidence"]
    observation["rootExecutionId"] = execution_id
    component = observation["components"][0]
    component["billing"]["owningExecutionId"] = execution_id
    component["executionDetail"] = copy.deepcopy(
        record.get("rawEvaluationEvidence", {}).get("executionDetail")
    ) or canonical_execution_detail(execution_id=execution_id)
    component["llmContext"] = snapshot(execution_id)
    component["llmContext"]["libraryId"] = component["executionDetail"]["execution"][
        "libraryId"
    ]
    record["executionId"] = execution_id
    return record


def matrix(cases):
    return {"suites": [{"suite": {"suiteId": "suite"}, "cases": cases}]}


class CostClient:
    def __init__(self, components):
        self.components = components
        self.paths = []

    def get_json(self, path):
        self.paths.append(path)
        execution_id = (
            path.split("/")[-2]
            if path.endswith("/llm-context")
            else path.rsplit("/", 1)[-1]
        )
        component = self.components[execution_id]
        key = (
            "llmContext"
            if path.endswith("/llm-context")
            else "billing"
            if path.startswith("/billing/")
            else "executionDetail"
        )
        value = component[key]
        if isinstance(value, Exception):
            raise value
        return copy.deepcopy(value)


def component(execution_id=EXECUTION_ID, children=None, payload=None):
    record = rebind_cost(case(payload), execution_id)
    result = record["executionCost"]["evidence"]["components"][0]
    result["llmContext"] = snapshot(execution_id, children)
    return result


def tool_billing(execution_id, kind, amount="0.02", currency="USD"):
    payload = evidence(amount, currency, calls=1)
    payload.update(
        owningExecutionKind=kind,
        owningExecutionId=execution_id,
        workspaceId=canonical_execution_detail()["execution"]["workspaceId"],
        libraryId=canonical_execution_detail()["execution"]["libraryId"],
    )
    return payload


def tool_call(name, tool_id=None, kind=None):
    return {
        "name": name,
        "isError": False,
        "billingExecutions": [] if tool_id is None else [
            {"owningExecutionKind": kind, "owningExecutionId": tool_id}
        ],
    }


def tool_record(name, tool_id, kind, root=EXECUTION_ID):
    record = rebind_cost(case(), root)
    parent = record["executionCost"]["evidence"]["components"][0]
    parent["llmContext"]["iterations"][0]["responseToolCalls"] = [tool_call(name, tool_id, kind)]
    parent["toolBillings"] = [{"billing": tool_billing(tool_id, kind)}]
    return record


class ExecutionCostTests(unittest.TestCase):
    def test_only_confirmed_pre_execution_failure_can_omit_the_child(self):
        root = component()
        call = {"name": "grounded_answer", "isError": True}
        root["llmContext"]["iterations"][0]["responseToolCalls"] = [call]
        for marker in ({}, {"childStartedBeforeError": True}, {"childStartedBeforeError": 0}):
            with self.subTest(marker=marker):
                call.update(marker)
                observation = benchmark.fetch_execution_cost(
                    CostClient({EXECUTION_ID: root}), EXECUTION_ID
                )
                self.assertEqual(observation["status"], "unavailable")

        call["childStartedBeforeError"] = False
        observation = benchmark.fetch_execution_cost(CostClient({EXECUTION_ID: root}), EXECUTION_ID)
        summary = benchmark.build_cost_summary([dict(case(), executionCost=observation)])
        self.assertTrue(summary["complete"])
        self.assertEqual(summary["observedTotalsByCurrency"], {"USD": "0.1"})

    def test_paid_failed_child_and_retry_are_distinct_even_without_a_draft(self):
        child, retry = [f"00000000-0000-4000-8000-{i:012d}" for i in (11, 12)]
        root = component(children=[child])
        first = root["llmContext"]["iterations"][0]
        first["responseToolCalls"][0].update(isError=True, childStartedBeforeError=True)
        second = snapshot(children=[retry])["iterations"][0]
        second["iteration"] = 2
        root["llmContext"].update(iterations=[first, second], totalIterations=2)
        failed = component(child, payload=evidence("0.005"))
        detail = failed["executionDetail"]
        detail.update(responseTurn=None, answerDisposition="non_terminal")
        detail["execution"]["responseTurnId"] = None
        missing = requests.Response()
        missing.status_code = 404
        failed["llmContext"] = requests.HTTPError(response=missing)
        rows = {EXECUTION_ID: root, child: failed, retry: component(retry)}
        for state in ("failed", "canceled"):
            for key in ("execution", "runtimeSummary"):
                detail[key].update(lifecycleState=state, failureCode="retrieval_failed")
            observation = benchmark.fetch_execution_cost(CostClient(rows), EXECUTION_ID)
            record = dict(case(), executionCost=observation)
            summary = benchmark.build_cost_summary([record])
            self.assertEqual(summary["observedTotalsByCurrency"], {"USD": "0.205"})
            self.assertFalse(summary["complete"])
            self.assertEqual(summary["coverageCounts"]["partial"], 1)
            report = comparison.build_cost_comparison(matrix([record]), matrix([record]), "0")
            self.assertFalse(report["passed"])

        free = copy.deepcopy(record)
        for part in free["executionCost"]["evidence"]["components"]:
            part["billing"]["totalCost"] = "0"
        self.assertEqual(benchmark.build_cost_summary([free])["coverageCounts"]["unknown"], 1)

        for status in (401, 403, 503):
            missing.status_code = status
            observation = benchmark.fetch_execution_cost(CostClient(rows), EXECUTION_ID)
            self.assertEqual(observation["status"], "unavailable")
        missing.status_code = 404
        for mutate in (
            lambda part: part["executionDetail"]["execution"].update(libraryId=child),
            lambda part: part["executionDetail"]["runtimeSummary"].update(lifecycleState="running"),
            lambda part: part["executionDetail"]["runtimeSummary"].update(runtimeExecutionId=child),
            lambda part: part["executionDetail"]["requestTurn"].update(id=child),
            lambda part: part["executionDetail"]["execution"].update(responseTurnId=child),
            lambda part: part["executionDetail"]["execution"].update(startedAt="2026-08-25T00:00:00Z"),
        ):
            tampered = copy.deepcopy(record)
            parts = tampered["executionCost"]["evidence"]["components"]
            mutate(next(part for part in parts if part["billing"]["owningExecutionId"] == child))
            summary = benchmark.build_cost_summary([tampered])
            self.assertEqual(summary["coverageCounts"]["unavailable"], 1)
        first["responseToolCalls"][0] = {"name": "grounded_answer", "isError": False}
        observation = benchmark.fetch_execution_cost(CostClient(rows), EXECUTION_ID)
        self.assertEqual(observation["status"], "unavailable")

    def test_grounded_answer_needs_a_typed_child_even_when_its_draft_is_hidden(self):
        child = "00000000-0000-4000-8000-000000000014"
        call = {"name": "grounded_answer", "isError": False, "resultJson": None}
        rows = {EXECUTION_ID: component(), child: component(child)}
        parent = rows[EXECUTION_ID]["llmContext"]
        parent["iterations"][0]["responseToolCalls"] = [call]
        for result in (None, {"structuredContent": {"executionId": child}}):
            call["resultJson"] = result
            client = CostClient(rows)
            observation = benchmark.fetch_execution_cost(client, EXECUTION_ID)
            self.assertEqual(observation["status"], "unavailable")
            self.assertFalse(any(child in path for path in client.paths))

        call["resultJson"] = None
        replay = dict(parent["iterations"][0], iteration=2)
        first = snapshot(children=[child])["iterations"][0]
        first["responseToolCalls"] = [call]
        parent.update(iterations=[first, replay], totalIterations=2)
        for previous in (None, EXECUTION_ID):
            replay["responseToolCalls"] = [dict(call, replayedQueryExecutionId=previous)]
            observation = benchmark.fetch_execution_cost(CostClient(rows), EXECUTION_ID)
            self.assertEqual(observation["status"], "unavailable")

        replay["responseToolCalls"] = [dict(call, replayedQueryExecutionId=child)]
        observation = benchmark.fetch_execution_cost(CostClient(rows), EXECUTION_ID)
        summary = benchmark.build_cost_summary([dict(case(), executionCost=observation)])
        self.assertTrue(summary["complete"])
        self.assertEqual(summary["observedTotalsByCurrency"], {"USD": "0.2"})

        first["responseToolCalls"].append(call)
        observation = benchmark.fetch_execution_cost(CostClient(rows), EXECUTION_ID)
        self.assertEqual(observation["status"], "unavailable")

    def test_search_and_document_read_billing_references_are_typed(self):
        for index, (name, kind) in enumerate(benchmark.TOOL_BILLING_KINDS.items(), 1):
            tool_id = f"00000000-0000-4000-8000-{20 + index:012d}"
            with self.subTest(name=name):
                root = component()
                call = tool_call(name)
                root["llmContext"]["iterations"][0]["responseToolCalls"] = [call]
                client = CostClient({EXECUTION_ID: root})
                observation = benchmark.fetch_execution_cost(client, EXECUTION_ID)
                summary = benchmark.build_cost_summary(
                    [dict(case(), executionCost=observation)]
                )
                self.assertTrue(summary["complete"])
                self.assertEqual(summary["observedTotalsByCurrency"], {"USD": "0.1"})
                self.assertEqual(
                    [path for path in client.paths if path.startswith("/billing/")],
                    [f"/billing/executions/query_execution/{EXECUTION_ID}"],
                )

                root["llmContext"]["iterations"][0]["responseToolCalls"] = [
                    tool_call(name, tool_id, kind), tool_call(name, tool_id, kind)
                ]
                rows = {
                    EXECUTION_ID: root,
                    tool_id: {"billing": tool_billing(tool_id, kind)},
                }
                client = CostClient(rows)
                observation = benchmark.fetch_execution_cost(client, EXECUTION_ID)
                summary = benchmark.build_cost_summary(
                    [dict(case(), executionCost=observation)]
                )
                self.assertTrue(summary["complete"])
                self.assertEqual(summary["observedTotalsByCurrency"], {"USD": "0.12"})
                self.assertEqual(
                    [path for path in client.paths if path.startswith("/billing/")],
                    [
                        f"/billing/executions/query_execution/{EXECUTION_ID}",
                        f"/billing/executions/{kind}/{tool_id}",
                    ],
                )
                self.assertEqual(
                    len(observation["evidence"]["components"][0]["toolBillings"]),
                    1,
                )
                self.assertEqual(
                    observation["evidence"]["components"][0]["toolBillings"][0]["billing"][
                        "owningExecutionId"
                    ],
                    tool_id,
                )
                record = dict(case(), executionCost=observation)
                report = comparison.build_cost_comparison(
                    matrix([record]), matrix([copy.deepcopy(record)]), "0"
                )
                self.assertTrue(report["passed"])

    def test_tool_billing_missing_or_null_is_unavailable_not_empty(self):
        for name in benchmark.TOOL_BILLING_KINDS:
            for marker in ("missing", "null"):
                root = component()
                call = tool_call(name)
                if marker == "missing":
                    call.pop("billingExecutions")
                else:
                    call["billingExecutions"] = None
                root["llmContext"]["iterations"][0]["responseToolCalls"] = [call]
                with self.subTest(name=name, marker=marker):
                    observation = benchmark.fetch_execution_cost(
                        CostClient({EXECUTION_ID: root}), EXECUTION_ID
                    )
                    self.assertEqual(observation["status"], "unavailable")
                    summary = benchmark.build_cost_summary(
                        [dict(case(), executionCost=observation)]
                    )
                    self.assertFalse(summary["complete"])
                    self.assertEqual(summary["observedTotalsByCurrency"], {})

    def test_only_tool_calls_carry_billing_references(self):
        root = component()
        root["llmContext"]["iterations"][0]["responseToolCalls"] = [
            {"name": "some_other_tool", "isError": False, "billingExecutions": []}
        ]
        observation = benchmark.fetch_execution_cost(
            CostClient({EXECUTION_ID: root}), EXECUTION_ID
        )
        self.assertEqual(observation["status"], "unavailable")

    def test_fake_or_unreferenced_tool_billing_components_are_refused(self):
        name, kind = "search_documents", "knowledge_search"
        tool_id = "00000000-0000-4000-8000-000000000031"
        other_id = "00000000-0000-4000-8000-000000000032"
        main = tool_record(name, tool_id, kind)
        self.assertTrue(
            benchmark.build_cost_summary([main])["complete"]
        )
        for mutation in (
            "kind",
            "identity",
            "workspace",
            "library",
            "missing_scope",
            "extra",
            "duplicate_conflict",
            "duplicate_identical",
            "missing",
            "wrong_tool_kind",
            "reference_kind",
            "two_references",
        ):
            record = copy.deepcopy(main)
            component_ = record["executionCost"]["evidence"]["components"][0]
            billing = component_["toolBillings"][0]["billing"]
            call = component_["llmContext"]["iterations"][0]["responseToolCalls"][0]
            if mutation == "kind":
                billing["owningExecutionKind"] = "mcp_document_read"
            elif mutation == "identity":
                billing["owningExecutionId"] = other_id
            elif mutation == "workspace":
                billing["workspaceId"] = other_id
            elif mutation == "library":
                billing["libraryId"] = other_id
            elif mutation == "missing_scope":
                billing.pop("libraryId")
            elif mutation == "extra":
                component_["toolBillings"].append(
                    {"billing": tool_billing(other_id, kind)}
                )
            elif mutation == "duplicate_conflict":
                component_["toolBillings"].append(
                    {"billing": dict(billing, totalCost="9")}
                )
            elif mutation == "duplicate_identical":
                component_["toolBillings"].append({"billing": dict(billing)})
            elif mutation == "missing":
                component_.pop("toolBillings")
            elif mutation == "wrong_tool_kind":
                call["name"] = "read_document"
            elif mutation == "reference_kind":
                call["billingExecutions"][0]["owningExecutionKind"] = (
                    "mcp_document_read"
                )
            else:
                call["billingExecutions"].append(
                    dict(call["billingExecutions"][0])
                )
            with self.subTest(mutation=mutation):
                summary = benchmark.build_cost_summary([record])
                self.assertEqual(summary["coverageCounts"]["unavailable"], 1)
                self.assertEqual(summary["observedTotalsByCurrency"], {})
                self.assertFalse(summary["complete"])
                self.assertFalse(
                    comparison.build_cost_comparison(
                        matrix([record]), matrix([record]), "0"
                    )["passed"]
                )

    def test_failed_tool_call_may_still_carry_a_receipt(self):
        name, kind = "read_document", "mcp_document_read"
        tool_id = "00000000-0000-4000-8000-000000000033"
        record = tool_record(name, tool_id, kind)
        record["executionCost"]["evidence"]["components"][0]["llmContext"][
            "iterations"
        ][0]["responseToolCalls"][0]["isError"] = True
        summary = benchmark.build_cost_summary([record])
        self.assertTrue(summary["complete"])
        self.assertEqual(summary["observedTotalsByCurrency"], {"USD": "0.12"})

    def test_shared_tool_receipts_are_counted_once_and_conflicts_refused(self):
        name, kind = "search_documents", "knowledge_search"
        tool_id = "00000000-0000-4000-8000-000000000034"
        other = "00000000-0000-4000-8000-000000000035"

        records = [
            dict(tool_record(name, tool_id, kind), caseId="one"),
            dict(tool_record(name, tool_id, kind, root=other), caseId="two"),
        ]
        for summary in (
            benchmark.build_cost_summary(records),
            benchmark.build_conversation_cost_summary([{"turnExecutions": records}]),
        ):
            self.assertEqual(summary["observedTotalsByCurrency"], {"USD": "0.22"})
            self.assertEqual(summary["coverageCounts"]["complete"], 2)

        independent = rebind_cost(case(case_id="three"), "00000000-0000-4000-8000-000000000078")
        for field, value in (("totalCost", "9"), ("updatedAt", json.loads("1e1000"))):
            with self.subTest(field=field):
                first, second = copy.deepcopy(records)
                tool = second["executionCost"]["evidence"]["components"][0]["toolBillings"][0]
                tool["billing"][field] = value
                for ordered in ([first, second], [second, first]):
                    conflicted = benchmark.build_cost_summary([*ordered, independent])
                    self.assertEqual(conflicted["coverageCounts"]["unavailable"], 2)
                    self.assertEqual(conflicted["observedTotalsByCurrency"], {"USD": "0.1"})

    def test_tool_reference_failure_preserves_answer_and_withholds_total(self):
        name, kind = "search_documents", "knowledge_search"
        tool_id = "00000000-0000-4000-8000-000000000036"

        class Client:
            def post_json(self, path, payload):
                if path.endswith("/search"):
                    return {"documentHits": []}
                return canonical_execution_detail(
                    "A grounded answer.", question="Neutral question?"
                )

            def get_json(self, path):
                if path.startswith(f"/billing/executions/{kind}/"):
                    response = requests.Response()
                    response.status_code = 503
                    raise requests.HTTPError(response=response)
                if path.startswith("/billing/"):
                    return evidence()
                if path.endswith("/llm-context"):
                    snap = snapshot()
                    snap["iterations"][0]["responseToolCalls"] = [
                        tool_call(name, tool_id, kind)
                    ]
                    return snap
                return canonical_execution_detail(
                    "A grounded answer.", question="Neutral question?"
                )

        result = benchmark.run_case(
            Client(),
            "00000000-0000-4000-8000-000000000007",
            "00000000-0000-4000-8000-000000000008",
            FIXTURE_CONVERSATION_ID,
            neutral_benchmark_case("one"),
            8,
        )
        self.assertEqual(result["answer"], "A grounded answer.")
        self.assertTrue(result["strictCasePass"])
        self.assertEqual(result["executionCost"]["status"], "unavailable")
        self.assertIsNotNone(result["executionCost"]["evidence"])
        summary = benchmark.build_cost_summary([result])
        self.assertEqual(summary["observedTotalsByCurrency"], {})
        self.assertFalse(summary["complete"])

    def test_tool_receipt_at_the_depth_limit_is_refused_online_and_offline(self):
        name, kind = "search_documents", "knowledge_search"
        ids = [
            f"00000000-0000-4000-8000-{number:012d}"
            for number in range(40, 49)
        ]
        tool_id = "00000000-0000-4000-8000-000000000060"
        rows = {
            identity: component(identity, ids[index + 1 : index + 2])
            for index, identity in enumerate(ids)
        }
        rows[ids[-1]]["llmContext"]["iterations"][0]["responseToolCalls"] = [
            tool_call(name, tool_id, kind)
        ]
        client = CostClient({**rows, tool_id: {"billing": tool_billing(tool_id, kind)}})
        observation = benchmark.fetch_execution_cost(client, ids[0])
        self.assertEqual(observation["status"], "unavailable")
        self.assertNotIn(f"/billing/executions/{kind}/{tool_id}", client.paths)

        components = [rows[identity] for identity in ids]
        components[-1]["toolBillings"] = [
            {"billing": tool_billing(tool_id, kind)}
        ]
        record = dict(
            case(),
            executionId=ids[0],
            executionCost={
                "status": "measured",
                "evidence": {
                    "rootExecutionId": ids[0],
                    "components": components,
                },
                "error": None,
            },
        )
        summary = benchmark.build_cost_summary([record])
        self.assertEqual(summary["coverageCounts"]["unavailable"], 1)
        self.assertEqual(summary["observedTotalsByCurrency"], {})
        self.assertFalse(summary["complete"])

    def test_accumulated_tool_references_are_bounded(self):
        name, kind = "search_documents", "knowledge_search"
        tool_id = "00000000-0000-4000-8000-000000000061"
        # Repeated links count toward the reference limit but name one execution.
        iterations = [
            dict(snapshot()["iterations"][0], iteration=number,
                 responseToolCalls=[tool_call(name, tool_id, kind)] * count)
            for number, count in enumerate((200, 57), 1)
        ]
        root = component()
        root["llmContext"].update(iterations=iterations, totalIterations=2)
        client = CostClient({EXECUTION_ID: root, tool_id: {"billing": tool_billing(tool_id, kind)}})
        observation = benchmark.fetch_execution_cost(client, EXECUTION_ID)
        self.assertEqual(observation["status"], "unavailable")
        self.assertNotIn(f"/billing/executions/{kind}/{tool_id}", client.paths)
        iterations[-1]["responseToolCalls"].pop()
        self.assertEqual(benchmark.fetch_execution_cost(client, EXECUTION_ID)["status"], "measured")

    def test_transport_does_not_repeat_a_failed_billing_get(self):
        client = benchmark.BenchmarkClient("https://api.invalid/v1", "", "1" * 64)
        paths = [
            f"/billing/executions/{kind}/{EXECUTION_ID}"
            for kind in ("query_execution", *benchmark.TOOL_BILLING_KINDS.values())
        ]
        for path in [*paths, "/version"]:
            with (
                self.subTest(path=path),
                mock.patch.object(requests.Session, "send", side_effect=requests.ConnectionError) as send,
                mock.patch.object(benchmark.time, "sleep") as pause,
                self.assertRaises(requests.ConnectionError),
            ):
                client.get_json(path)
            self.assertEqual(send.call_count, 3 if path == "/version" else 1)
            self.assertEqual(pause.call_count, send.call_count - 1)

    def test_confirmed_tool_receipt_survives_failure_in_either_order(self):
        name, kind = "search_documents", "knowledge_search"
        first = "00000000-0000-4000-8000-000000000070"
        second = "00000000-0000-4000-8000-000000000071"
        root = component()
        success = tool_call("read_document", first, "mcp_document_read")
        failure = tool_call(name, second, kind)
        rows = {
            EXECUTION_ID: root,
            first: {"billing": tool_billing(first, "mcp_document_read")},
        }
        faults = [
            ("wrong_id", tool_billing(first, kind), "ValueError"),
            ("not_object", [], "TypeError"),
        ]
        for status in (401, 403, 404, 503):
            response = requests.Response()
            response.status_code = status
            faults.append((status, requests.HTTPError(response=response), "HTTPError"))
        for fault, receipt, error in faults:
            rows[second] = {"billing": receipt}
            for calls in ([success, failure], [failure, success], [failure, success, failure, success]):
                with self.subTest(fault=fault, calls=[c["name"] for c in calls]):
                    root["llmContext"]["iterations"][0]["responseToolCalls"] = calls
                    client = CostClient(rows)
                    observation = benchmark.fetch_execution_cost(client, EXECUTION_ID)
                    self.assertEqual(observation["status"], "unavailable")
                    self.assertEqual(observation["error"], error)
                    receipts = observation["evidence"]["components"][0]["toolBillings"]
                    self.assertEqual(receipts, [rows[first]])
                    self.assertEqual(client.paths.count(f"/billing/executions/{kind}/{second}"), 1)
                    self.assertEqual(client.paths.count(f"/billing/executions/mcp_document_read/{first}"), 1)
                    summary = benchmark.build_cost_summary([dict(case(), executionCost=observation)])
                    self.assertFalse(summary["complete"])
                    self.assertEqual(summary["observedTotalsByCurrency"], {})

    def test_unavailable_child_does_not_hide_its_siblings_tool_cost(self):
        sibling = "00000000-0000-4000-8000-000000000075"
        failed = "00000000-0000-4000-8000-000000000076"
        tool_id = "00000000-0000-4000-8000-000000000077"
        kind = "knowledge_search"
        child = component(sibling)
        child["llmContext"]["iterations"][0]["responseToolCalls"] = [
            tool_call("search_documents", tool_id, kind)
        ]
        rows = {
            EXECUTION_ID: component(children=[sibling, failed]),
            failed: {"billing": requests.HTTPError()},
            sibling: child,
            tool_id: {"billing": tool_billing(tool_id, kind)},
        }
        observation = benchmark.fetch_execution_cost(CostClient(rows), EXECUTION_ID)
        self.assertEqual(observation["status"], "unavailable")
        self.assertEqual(observation["error"], "HTTPError")
        root, paid = observation["evidence"]["components"]
        self.assertEqual(root["billing"]["owningExecutionId"], EXECUTION_ID)
        self.assertEqual(paid["toolBillings"], [rows[tool_id]])

    def test_invalid_child_receipt_keeps_confirmed_sibling_in_either_order(self):
        bad_child = "00000000-0000-4000-8000-000000000083"
        foreign_id = "00000000-0000-4000-8000-000000000084"
        good_child = "00000000-0000-4000-8000-000000000085"
        grandchild = "00000000-0000-4000-8000-000000000086"
        base = component(bad_child, children=[grandchild])
        foreign_identity = copy.deepcopy(base)
        foreign_identity["billing"]["owningExecutionId"] = foreign_id
        scope_contradiction = copy.deepcopy(base)
        scope_contradiction["billing"]["workspaceId"] = foreign_id
        scope_contradiction["billing"]["libraryId"] = base["executionDetail"]["execution"]["libraryId"]
        foreign_scope = copy.deepcopy(scope_contradiction)
        foreign_scope["executionDetail"]["execution"]["workspaceId"] = foreign_id
        foreign_snapshot = copy.deepcopy(base)
        foreign_snapshot["llmContext"]["executionId"] = foreign_id
        foreign_lost_detail = dict(foreign_scope, executionDetail=requests.HTTPError())
        missing_summary = dict(base, executionDetail={"execution": base["executionDetail"]["execution"]})

        def changed_execution(**fields):
            bad = copy.deepcopy(base)
            bad["executionDetail"]["execution"].update(fields)
            return bad

        rejected = [EXECUTION_ID, good_child]
        kept = [EXECUTION_ID, bad_child, good_child]
        faults = (
            ("identity", foreign_identity, "ValueError", rejected, 0),
            ("scope", scope_contradiction, "ValueError", rejected, 0),
            ("foreign_scope", foreign_scope, "ValueError", rejected, 0),
            ("foreign_lost_detail", foreign_lost_detail, "ValueError", rejected, 0),
            ("missing_detail", dict(base, executionDetail={}), "ValueError", rejected, 0),
            ("empty_execution", dict(base, executionDetail={"execution": {}}), "ValueError", rejected, 0),
            ("missing_summary", missing_summary, "KeyError", rejected, 0),
            ("foreign_query", changed_execution(id=foreign_id), "ValueError", rejected, 0),
            ("runtime", changed_execution(runtimeExecutionId=foreign_id), "ValueError", rejected, 0),
            ("historical", changed_execution(startedAt="2026-08-25T00:00:00Z"), "ValueError", rejected, 0),
            ("lost_detail", dict(base, executionDetail=requests.HTTPError()), "HTTPError", kept, 0),
            ("foreign_snapshot", foreign_snapshot, "ValueError", kept, 1),
            ("lost_snapshot", dict(base, llmContext=requests.HTTPError()), "HTTPError", kept, 1),
        )
        for fault, bad, error, expected, snapshot_reads in faults:
            for children in (
                [good_child, bad_child],
                [bad_child, good_child],
                [bad_child, good_child, bad_child],
            ):
                rows = {
                    EXECUTION_ID: component(children=children),
                    bad_child: bad,
                    good_child: component(good_child),
                    grandchild: component(grandchild),
                }
                with self.subTest(fault=fault, children=children):
                    client = CostClient(rows)
                    observation = benchmark.fetch_execution_cost(client, EXECUTION_ID)
                    self.assertEqual(observation["status"], "unavailable")
                    self.assertEqual(observation["error"], error)
                    parts = observation["evidence"]["components"]
                    self.assertCountEqual([p["billing"]["owningExecutionId"] for p in parts], expected)
                    for child in (good_child, bad_child):
                        lookup = f"/billing/executions/query_execution/{child}"
                        self.assertEqual(client.paths.count(lookup), 1)
                    snapshot_path = f"/query/executions/{bad_child}/llm-context"
                    self.assertEqual(client.paths.count(snapshot_path), snapshot_reads)
                    self.assertNotIn(f"/billing/executions/query_execution/{grandchild}", client.paths)
                    self.assertNotIn(foreign_id, json.dumps(parts))
                    summary = benchmark.build_cost_summary(
                        [dict(case(), executionCost=observation)]
                    )
                    self.assertFalse(summary["complete"])
                    self.assertEqual(summary["observedTotalsByCurrency"], {})

    def test_shared_child_is_read_once_and_requires_a_valid_edge(self):
        child = "00000000-0000-4000-8000-000000000087"
        grandchild = "00000000-0000-4000-8000-000000000088"
        wrong_runtime = "00000000-0000-4000-8000-000000000089"
        for invalid in ((0,), (1,), (0, 1)):
            with self.subTest(invalid=invalid):
                root = component(children=[child, child])
                runtimes = root["llmContext"]["iterations"][0]["childRuntimeExecutionIds"]
                for index in invalid:
                    runtimes[index] = wrong_runtime
                client = CostClient({
                    EXECUTION_ID: root,
                    child: component(child, children=[grandchild]),
                    grandchild: component(grandchild),
                })
                observation = benchmark.fetch_execution_cost(client, EXECUTION_ID)
                self.assertEqual(observation["status"], "unavailable")
                self.assertEqual(len(client.paths), len(set(client.paths)))
                self.assertIn(f"/billing/executions/query_execution/{child}", client.paths)
                self.assertIn(f"/query/executions/{child}", client.paths)
                valid_edge = len(invalid) == 1
                self.assertEqual(f"/query/executions/{child}/llm-context" in client.paths, valid_edge)
                self.assertEqual(any(grandchild in path for path in client.paths), valid_edge)
                parts = observation["evidence"]["components"]
                self.assertCountEqual(
                    [part["billing"]["owningExecutionId"] for part in parts],
                    [EXECUTION_ID, child, grandchild] if valid_edge else [EXECUTION_ID],
                )
                summary = benchmark.build_cost_summary([dict(case(), executionCost=observation)])
                self.assertEqual(summary["observedTotalsByCurrency"], {})
                self.assertFalse(summary["complete"])

    def test_tool_components_are_counted_before_a_child_request(self):
        name, kind = "search_documents", "knowledge_search"
        child = "00000000-0000-4000-8000-000000000500"
        tool_ids = [
            f"00000000-0000-4000-8000-{number:012d}"
            for number in range(501, 564)
        ]
        root = component(children=[child])
        root["llmContext"]["iterations"][0]["responseToolCalls"].extend(
            tool_call(name, tool_id, kind) for tool_id in tool_ids
        )
        rows = {
            EXECUTION_ID: root,
            child: component(child),
            **{
                tool_id: {"billing": tool_billing(tool_id, kind)}
                for tool_id in tool_ids
            },
        }
        client = CostClient(rows)
        observation = benchmark.fetch_execution_cost(client, EXECUTION_ID)
        self.assertEqual(observation["status"], "unavailable")
        self.assertNotIn(f"/billing/executions/query_execution/{child}", client.paths)

    def test_native_zero_iteration_snapshot_is_valid_for_leaf_and_child(self):
        child = "00000000-0000-4000-8000-000000000014"
        for payload in (evidence("0", calls=1), evidence("0.00157591")):
            for nested in (False, True):
                with self.subTest(payload=payload, nested=nested):
                    leaf_id = child if nested else EXECUTION_ID
                    leaf = component(leaf_id, payload=payload)
                    leaf["llmContext"].update(iterations=[], totalIterations=0)
                    components = {leaf_id: leaf}
                    if nested:
                        components[EXECUTION_ID] = component(
                            children=[child], payload=evidence("0", calls=1)
                        )
                    observation = benchmark.fetch_execution_cost(
                        CostClient(components), EXECUTION_ID
                    )
                    record = dict(case(), executionCost=observation)
                    summary = benchmark.build_cost_summary([record])
                    self.assertEqual(observation["status"], "measured")
                    self.assertTrue(summary["complete"])
                    self.assertEqual(
                        summary["observedTotalsByCurrency"],
                        {"USD": payload["totalCost"]},
                    )
                    report = comparison.build_cost_comparison(
                        matrix([record]), matrix([copy.deepcopy(record)]), "10"
                    )
                    self.assertTrue(report["comparable"])
                    self.assertTrue(report["passed"])

    def test_distinct_descendants_and_repeated_lineage_references(self):
        left, right, leaf = [
            f"00000000-0000-4000-8000-{number:012d}" for number in (11, 12, 13)
        ]
        components = {
            EXECUTION_ID: component(
                children=[left, left, right], payload=evidence("0", calls=1)
            ),
            left: component(left, [leaf], evidence("0.1")),
            right: component(right, [leaf], evidence("1.25", "EUR")),
            leaf: component(leaf, payload=evidence("0.20000000000000000000000000001")),
        }
        # Neither messages nor arbitrary tool-result JSON are lineage.
        components[leaf]["llmContext"]["iterations"][0]["responseText"] = EXECUTION_ID
        client = CostClient(components)
        observation = benchmark.fetch_execution_cost(client, EXECUTION_ID)
        summary = benchmark.build_cost_summary(
            [dict(case(), executionCost=observation)]
        )
        self.assertEqual(
            summary["observedTotalsByCurrency"],
            {"USD": "0.30000000000000000000000000001", "EUR": "1.25"},
        )
        self.assertTrue(summary["complete"])
        self.assertEqual(
            len([path for path in client.paths if path.startswith("/billing/")]), 4
        )
        self.assertEqual(
            observation["evidence"]["components"][0], components[EXECUTION_ID]
        )

    def test_shared_descendant_is_unique_across_cases_and_turns(self):
        other, child = [f"00000000-0000-4000-8000-{number:012d}" for number in (11, 12)]
        client = CostClient(
            {
                EXECUTION_ID: component(children=[child]),
                other: component(other, [child]),
                child: component(child),
            }
        )
        records = [
            dict(
                case(),
                executionCost=benchmark.fetch_execution_cost(client, EXECUTION_ID),
            ),
            dict(
                case(case_id="two"),
                executionId=other,
                executionCost=benchmark.fetch_execution_cost(client, other),
            ),
        ]
        for summary in (
            benchmark.build_cost_summary(records),
            benchmark.build_conversation_cost_summary([{"turnExecutions": records}]),
        ):
            self.assertEqual(summary["observedTotalsByCurrency"], {"USD": "0.3"})
            self.assertEqual(summary["coverageCounts"]["complete"], 2)
        duplicate = benchmark.build_cost_summary(
            [records[0], copy.deepcopy(records[0])]
        )
        self.assertFalse(duplicate["complete"])
        self.assertEqual(duplicate["observedTotalsByCurrency"], {})
        self.assertEqual(duplicate["coverageCounts"]["unavailable"], 2)
        records[1]["executionCost"]["evidence"]["components"][1]["billing"][
            "totalCost"
        ] = "9"
        conflicted = benchmark.build_cost_summary(records)
        self.assertEqual(conflicted["coverageCounts"]["unavailable"], 2)
        self.assertEqual(conflicted["observedTotalsByCurrency"], {})

    def test_duplicate_root_with_invalid_receipt_cannot_restore_a_subtotal(self):
        first_turn = case(case_id="first")
        first = dict(first_turn, turnExecutions=[first_turn])
        sibling_turn = rebind_cost(
            case(evidence("0.25"), case_id="sibling"),
            "00000000-0000-4000-8000-000000000022",
        )
        sibling = dict(sibling_turn, turnExecutions=[sibling_turn])
        for fault, observation in (
            ("unavailable", {"status": "unavailable"}),
            ("empty", {"status": "measured", "evidence": {}}),
            ("invalid", {"status": "invalid"}),
            ("different_root", first_turn["executionCost"]),
            ("null_root", first_turn["executionCost"]),
            ("missing_root", first_turn["executionCost"]),
        ):
            turn = dict(case(case_id="repeat"), executionCost=observation)
            duplicate = dict(turn, turnExecutions=[turn])
            if fault == "different_root":
                duplicate["executionId"] = "00000000-0000-4000-8000-000000000023"
            elif fault == "null_root":
                duplicate["executionId"] = None
            elif fault == "missing_root":
                del duplicate["executionId"]
            for pair in ((first, duplicate), (duplicate, first)):
                for summarize in (benchmark.build_cost_summary, benchmark.build_conversation_cost_summary):
                    with self.subTest(fault=fault, first=pair[0]["caseId"], summary=summarize.__name__):
                        summary = summarize([*pair, sibling])
                        self.assertEqual(summary["observedTotalsByCurrency"], {"USD": "0.25"})
                        self.assertEqual(summary["coverageCounts"]["unavailable"], 2)
                        self.assertEqual(summary["coverageCounts"]["complete"], 1)
                        self.assertIn("first", summary["invalidCaseIds"])
                        self.assertFalse(summary["complete"])

    def test_snapshot_and_scope_failures_are_unavailable_not_zero(self):
        child = "00000000-0000-4000-8000-000000000011"
        mutations = (
            lambda rows: rows[EXECUTION_ID].update(llmContext=None),
            lambda rows: rows[EXECUTION_ID]["llmContext"].pop("iterations"),
            lambda rows: rows[EXECUTION_ID]["llmContext"].update(totalIterations=2),
            lambda rows: rows[EXECUTION_ID]["llmContext"]["iterations"][0].pop(
                "childQueryExecutionIds"
            ),
            lambda rows: rows[EXECUTION_ID]["llmContext"]["iterations"][0].update(
                childQueryExecutionIds=["not-a-uuid"]
            ),
            lambda rows: rows[EXECUTION_ID]["llmContext"]["iterations"][0].update(
                childRuntimeExecutionIds=[]
            ),
            lambda rows: rows[EXECUTION_ID]["llmContext"]["iterations"][0].update(
                childRuntimeExecutionIds=[child]
            ),
            lambda rows: rows[EXECUTION_ID]["llmContext"]["iterations"][0].update(
                childQueryExecutionIds=[child] * (benchmark.MAX_COST_REFERENCES + 1)
            ),
            lambda rows: rows[child]["llmContext"].update(executionId=EXECUTION_ID),
            lambda rows: rows[child]["llmContext"].update(libraryId=child),
            lambda rows: rows[child]["executionDetail"]["execution"].update(
                workspaceId=child
            ),
            lambda rows: rows[child]["llmContext"]["iterations"][0].update(
                childQueryExecutionIds=[EXECUTION_ID]
            ),
            lambda rows: rows[child].update(
                llmContext=RuntimeError("credential-bearing URL must not escape")
            ),
            lambda rows: rows.pop(child),
        )
        for index, mutate in enumerate(mutations):
            rows = {
                EXECUTION_ID: component(
                    children=[child], payload=evidence("0", calls=1)
                ),
                child: component(child),
            }
            mutate(rows)
            with self.subTest(index=index):
                observation = benchmark.fetch_execution_cost(
                    CostClient(rows), EXECUTION_ID
                )
                self.assertEqual(observation["status"], "unavailable")
                self.assertNotIn("credential", observation["error"])
                self.assertEqual(
                    observation["evidence"]["components"][0]["billing"],
                    rows[EXECUTION_ID]["billing"],
                )
                summary = benchmark.build_cost_summary(
                    [dict(case(), executionCost=observation)]
                )
                self.assertFalse(summary["complete"])
                self.assertEqual(summary["observedTotalsByCurrency"], {})

    def test_depth_and_cardinality_are_bounded(self):
        for limit_name, count in (("MAX_COST_DEPTH", 11), ("MAX_COST_EXECUTIONS", 66)):
            ids = [
                f"00000000-0000-4000-8000-{number:012d}"
                for number in range(1, count + 1)
            ]
            if limit_name == "MAX_COST_DEPTH":
                rows = {
                    identity: component(identity, ids[index + 1 : index + 2])
                    for index, identity in enumerate(ids)
                }
            else:
                rows = {identity: component(identity) for identity in ids}
                rows[EXECUTION_ID] = component(children=ids[1:])
            client = CostClient(rows)
            observation = benchmark.fetch_execution_cost(client, EXECUTION_ID)
            with self.subTest(limit=limit_name):
                self.assertEqual(observation["status"], "unavailable")
                self.assertLessEqual(
                    len(client.paths), benchmark.MAX_COST_EXECUTIONS * 3
                )

    def test_cached_or_historical_attribution_is_refused(self):
        child = "00000000-0000-4000-8000-000000000011"
        for replay in (False, True):
            rows = {EXECUTION_ID: component(children=[child]), child: component(child)}
            if replay:
                rows[EXECUTION_ID]["executionDetail"]["responseTurn"]["id"] = child
            else:
                rows[child]["executionDetail"]["execution"]["startedAt"] = (
                    "2026-08-25T00:00:00Z"
                )
            observation = benchmark.fetch_execution_cost(CostClient(rows), EXECUTION_ID)
            self.assertEqual(observation["status"], "unavailable")

    def test_comparator_recomputes_native_components_and_lineage(self):
        child = "00000000-0000-4000-8000-000000000011"
        rows = {
            EXECUTION_ID: component(children=[child], payload=evidence("0", calls=1)),
            child: component(child),
        }
        record = dict(
            case(),
            executionCost=benchmark.fetch_execution_cost(
                CostClient(rows), EXECUTION_ID
            ),
        )
        record["executionCost"]["evidence"]["totalCost"] = "999"
        record["executionCost"]["evidence"]["costCoverage"] = "unknown"
        report = comparison.build_cost_comparison(
            matrix([record]), matrix([record]), "0"
        )
        self.assertTrue(report["passed"])
        self.assertEqual(report["baseline"]["observedTotalsByCurrency"], {"USD": "0.1"})
        for mutation in (
            "missing",
            "orphan",
            "duplicate",
            "historical",
            "old_contract",
        ):
            tampered = copy.deepcopy(record)
            observation = tampered["executionCost"]["evidence"]
            if mutation == "missing":
                observation["components"].pop()
            elif mutation == "orphan":
                observation["components"][0]["llmContext"]["iterations"][0][
                    "childQueryExecutionIds"
                ] = []
            elif mutation == "duplicate":
                observation["components"].append(
                    copy.deepcopy(observation["components"][0])
                )
            elif mutation == "historical":
                observation["components"][1]["executionDetail"]["execution"][
                    "startedAt"
                ] = "2026-08-25T00:00:00Z"
            else:
                tampered["executionCost"]["evidence"] = evidence("0", calls=0)
            with self.subTest(mutation=mutation):
                report = comparison.build_cost_comparison(
                    matrix([record]), matrix([tampered]), "0"
                )
                self.assertFalse(report["passed"])
                self.assertFalse(report["comparable"])

    def test_nested_partial_and_unknown_coverage_remain_explicit(self):
        child = "00000000-0000-4000-8000-000000000011"
        for unpriced in (1, 2):
            rows = {
                EXECUTION_ID: component(
                    children=[child], payload=evidence("0", calls=1)
                ),
                child: component(
                    child, payload=evidence("0.1" if unpriced == 1 else "0", unpriced=unpriced)
                ),
            }
            record = dict(
                case(),
                executionCost=benchmark.fetch_execution_cost(
                    CostClient(rows), EXECUTION_ID
                ),
            )
            summary = benchmark.build_cost_summary([record])
            self.assertFalse(summary["complete"])
            self.assertEqual(
                summary["coverageCounts"]["partial" if unpriced == 1 else "unknown"], 1
            )
            self.assertFalse(
                comparison.build_cost_comparison(
                    matrix([record]), matrix([record]), "0"
                )["passed"]
            )

    def test_zero_outer_paid_typed_child_is_not_complete_zero(self):
        child = "00000000-0000-4000-8000-000000000011"

        class Client:
            def get_json(self, path):
                execution_id = (
                    path.split("/")[-2]
                    if path.endswith("/llm-context")
                    else path.rsplit("/", 1)[-1]
                )
                if path.startswith("/billing/"):
                    result = evidence(
                        "0" if execution_id == EXECUTION_ID else "0.00157591",
                        calls=1 if execution_id == EXECUTION_ID else 6,
                    )
                    result["owningExecutionId"] = execution_id
                    return result
                if path.endswith("/llm-context"):
                    return snapshot(
                        execution_id, [child] if execution_id == EXECUTION_ID else []
                    )
                return canonical_execution_detail(execution_id=execution_id)

        observation = benchmark.fetch_execution_cost(Client(), EXECUTION_ID)
        summary = benchmark.build_cost_summary(
            [dict(case(), executionCost=observation)]
        )
        self.assertEqual(summary["observedTotalsByCurrency"], {"USD": "0.00157591"})
        self.assertTrue(summary["complete"])

    def test_native_coverage(self):
        for payload in (
            evidence(),
            evidence(unpriced=1),
            evidence("0", unpriced=2),
            evidence("0", calls=1),
        ):
            with self.subTest(payload=payload):
                summary = benchmark.build_cost_summary([case(payload)])
                self.assertEqual(summary["coverageCounts"][payload["costCoverage"]], 1)
                self.assertEqual(
                    summary["complete"], payload["costCoverage"] == "complete"
                )

    def test_fetch_rejects_invalid_evidence_without_losing_failure_status(self):
        class Client:
            def get_json(self, path):
                return evidence("1_000")

        observation = benchmark.fetch_execution_cost(Client(), EXECUTION_ID)
        self.assertEqual(
            observation,
            {
                "status": "unavailable",
                "evidence": None,
                "error": "ValueError",
            },
        )

    def test_unpriced_calls_can_exceed_completed_calls(self):
        for payload in (
            evidence("0", calls=0, unpriced=3),
            evidence("0.1", calls=1, unpriced=2),
        ):
            observation = benchmark.fetch_execution_cost(
                CostClient({EXECUTION_ID: component(payload=payload)}), EXECUTION_ID
            )
            summary = benchmark.build_cost_summary(
                [dict(case(), executionCost=observation)]
            )
            self.assertEqual(observation["status"], "measured")
            self.assertEqual(summary["coverageCounts"][payload["costCoverage"]], 1)
            self.assertFalse(summary["complete"])

    def test_unknown_nested_and_shared_components_preserve_lower_bounds(self):
        child = "00000000-0000-4000-8000-000000000011"
        other = "00000000-0000-4000-8000-000000000012"
        rows = {
            EXECUTION_ID: component(children=[child, child], payload=evidence("0", calls=1)),
            other: component(other, [child], evidence("2", "EUR")),
            child: component(child, payload=evidence("0", calls=2, unpriced=1)),
        }
        records = [
            dict(
                case(case_id=name),
                executionId=root,
                executionCost=benchmark.fetch_execution_cost(CostClient(rows), root),
            )
            for name, root in (("one", EXECUTION_ID), ("two", other))
        ]
        summary = benchmark.build_cost_summary(records)
        self.assertEqual(summary["coverageCounts"]["unknown"], 1)
        self.assertEqual(summary["coverageCounts"]["partial"], 1)
        self.assertEqual(summary["observedTotalsByCurrency"], {"EUR": "2", "USD": "0"})
        report = comparison.build_cost_comparison(matrix(records), matrix(records), "0")
        self.assertFalse(report["comparable"])
        self.assertFalse(report["passed"])

    def test_contradictory_cost_rows_and_missing_billing_are_unavailable(self):
        invalid = []
        for changes in (
            {
                "totalCost": "0",
                "currencyCode": "USD",
                "costCoverage": "partial",
                "unpricedProviderCallCount": 1,
            },
            {"totalCost": "0", "currencyCode": "USD", "costCoverage": "unknown"},
            {"totalCost": None, "currencyCode": "USD", "costCoverage": "unknown"},
            {"providerCallCount": 0, "unpricedProviderCallCount": 0, "totalCost": "0"},
            {"costCoverage": "complete", "unpricedProviderCallCount": 1},
            {"workspaceId": None, "libraryId": None},
            {"workspaceId": canonical_execution_detail()["execution"]["workspaceId"]},
            {"workspaceId": EXECUTION_ID, "libraryId": snapshot()["libraryId"]},
        ):
            payload = evidence()
            payload.update(changes)
            invalid.append(payload)
        for payload in invalid:
            with self.subTest(payload=payload):
                observation = benchmark.fetch_execution_cost(
                    CostClient({EXECUTION_ID: component(payload=payload)}), EXECUTION_ID
                )
                self.assertEqual(observation["status"], "unavailable")
                summary = benchmark.build_cost_summary(
                    [dict(case(), executionCost=observation)]
                )
                self.assertEqual(summary["observedTotalsByCurrency"], {})
                self.assertFalse(summary["complete"])
        rows = {EXECUTION_ID: component()}
        rows[EXECUTION_ID]["billing"] = RuntimeError("404")
        observation = benchmark.fetch_execution_cost(CostClient(rows), EXECUTION_ID)
        self.assertEqual(observation["status"], "unavailable")
        self.assertEqual(
            benchmark.build_cost_summary([dict(case(), executionCost=observation)])[
                "observedTotalsByCurrency"
            ],
            {},
        )

    def test_currency_separation_and_exact_decimal_sum(self):
        summary = benchmark.build_cost_summary(
            [
                case(evidence("0.10000000000000000000000000001")),
                rebind_cost(
                    case(evidence("0.2"), "two"), "00000000-0000-4000-8000-000000000002"
                ),
                rebind_cost(
                    case(evidence("1.25", "EUR"), "three"),
                    "00000000-0000-4000-8000-000000000003",
                ),
            ]
        )
        self.assertEqual(
            summary["observedTotalsByCurrency"],
            {
                "USD": "0.30000000000000000000000000001",
                "EUR": "1.25",
            },
        )

    def test_untrusted_evidence_is_unavailable_not_zero(self):
        for field, value in (
            ("totalCost", "NaN"),
            ("totalCost", "-1"),
            ("totalCost", 0.1),
            ("totalCost", "1e999999"),
            ("currencyCode", "bad currency"),
            ("providerCallCount", True),
            ("unpricedProviderCallCount", -1),
            ("costCoverage", "unknown"),
            ("owningExecutionId", "another"),
            ("owningExecutionKind", "document_ingestion"),
        ):
            payload = evidence()
            payload[field] = value
            with self.subTest(field=field, value=value):
                summary = benchmark.build_cost_summary([case(payload)])
                self.assertEqual(summary["coverageCounts"]["unavailable"], 1)
                self.assertEqual(summary["observedTotalsByCurrency"], {})
                self.assertFalse(summary["complete"])

    def test_runner_fetch_failure_preserves_answer_and_evaluation(self):
        for failure in (False, True):
            paths = []

            class Client:
                def __init__(self, paths, failure):
                    self.paths = paths
                    self.failure = failure

                def post_json(self, path, payload):
                    if path.endswith("/search"):
                        return {"documentHits": []}
                    return canonical_execution_detail(
                        "A grounded answer.", question="Neutral question?"
                    )

                def get_json(self, path):
                    self.paths.append(path)
                    if path.startswith("/billing/"):
                        if self.failure:
                            raise RuntimeError("do not persist authenticated URL")
                        return evidence()
                    if path.endswith("/llm-context"):
                        return snapshot()
                    return canonical_execution_detail(
                        "A grounded answer.", question="Neutral question?"
                    )

            result = benchmark.run_case(
                Client(paths, failure),
                "00000000-0000-4000-8000-000000000007",
                "00000000-0000-4000-8000-000000000008",
                FIXTURE_CONVERSATION_ID,
                neutral_benchmark_case("one"),
                8,
            )
            self.assertEqual(result["answer"], "A grounded answer.")
            self.assertTrue(result["strictCasePass"])
            observation = result["executionCost"]
            self.assertEqual(
                observation["status"], "unavailable" if failure else "measured"
            )
            self.assertEqual(observation["error"], "RuntimeError" if failure else None)
            self.assertIn(f"/billing/executions/query_execution/{EXECUTION_ID}", paths)
            suite = {
                "suite": {"suiteId": "suite"},
                "strictBlocking": True,
                "cases": [result],
                "summary": benchmark.build_summary([result]),
            }
            self.assertEqual(
                benchmark.build_matrix_summary([suite])["executionCost"],
                suite["summary"]["executionCost"],
            )

    def test_old_results_and_invalid_observations_do_not_pass_opt_in_gate(self):
        for cases in (
            [],
            [{"caseId": "one"}],
            [case(evidence(unpriced=1))],
            [dict(case(), executionCost=None)],
            [dict(case(), executionCost=42)],
        ):
            with self.subTest(cases=cases):
                report = comparison.build_cost_comparison(
                    matrix(cases), matrix(cases), "10"
                )
                self.assertFalse(report["passed"])
                self.assertFalse(report["comparable"])
                self.assertTrue(
                    comparison.build_cost_comparison(matrix(cases), matrix(cases))[
                        "passed"
                    ]
                )

    def test_downgrade_is_visible_but_advisory_by_default(self):
        old = matrix([case()])
        for new_case in (
            case(evidence(unpriced=1)),
            case(evidence("0", unpriced=2)),
            {"caseId": "one"},
        ):
            report = comparison.build_cost_comparison(old, matrix([new_case]))
            self.assertEqual(report["coverageDowngrades"], ["suite/one"])
            self.assertTrue(report["passed"])
            self.assertFalse(
                comparison.build_cost_comparison(old, matrix([new_case]), "10")[
                    "passed"
                ]
            )

    def test_opt_in_budget_including_zero_baseline_and_currency_change(self):
        for old, new, passed in (
            ("0.1", "0.11", True),
            ("0.1", "0.11000000000000000000001", False),
            ("0", "0", True),
            ("0", "0.01", False),
            ("1", "0.9", True),
        ):
            report = comparison.build_cost_comparison(
                matrix([case(evidence(old))]), matrix([case(evidence(new))]), "10"
            )
            self.assertEqual(report["passed"], passed)
        self.assertFalse(
            comparison.build_cost_comparison(
                matrix([case()]), matrix([case(evidence(currency="EUR"))]), "10"
            )["passed"]
        )
        changed = copy.deepcopy(matrix([case()]))
        changed["suites"][0]["cases"][0]["caseId"] = "different"
        self.assertFalse(
            comparison.build_cost_comparison(matrix([case()]), changed, "10")["passed"]
        )

    def test_invalid_threshold_rejected(self):
        baseline = matrix([case()])
        candidate = matrix([case()])
        for value in ("NaN", "Infinity", "-1", "bad", "1e9999"):
            with self.subTest(value=value), self.assertRaises(ValueError):
                comparison.build_cost_comparison(baseline, candidate, value)
        args = comparison.parse_args(
            ["base", "candidate", "--max-cost-regression-percent", "0.5"]
        )
        self.assertEqual(args.max_cost_regression_percent, "0.5")
        for value in ("NaN", "-1", "bad"):
            with (
                self.subTest(cli=value),
                contextlib.redirect_stderr(io.StringIO()),
                self.assertRaises(SystemExit) as error,
            ):
                comparison.parse_args(
                    ["base", "candidate", "--max-cost-regression-percent", value]
                )
            self.assertEqual(error.exception.code, 2)

    def test_uncanonical_cost_invalidates_the_input_without_discarding_the_report(self):
        record = benchmark_case("one", 100.0)
        record["executionCost"] = case()["executionCost"]
        rebind_cost(record, record["rawEvaluationEvidence"]["executionDetail"]["execution"]["id"])
        bad = copy.deepcopy(record)
        bad["executionCost"]["evidence"]["components"][0]["billing"]["updatedAt"] = json.loads("1e1000")
        report = comparison.build_comparison_report(
            baseline_matrix([record]), candidate_matrix([bad])
        )
        self.assertFalse(report["passed"])
        self.assertFalse(report["benchmarkIntegrityGate"]["passed"])
        self.assertIsNone(report["inputMatrixSha256"]["candidate"])
        self.assertTrue(report["executionCost"]["baseline"]["complete"])
        self.assertEqual(report["executionCost"]["candidate"]["coverageCounts"]["unavailable"], 1)
        json.dumps(report, allow_nan=False)

    def test_report_cost_gate_controls_overall_result_only_when_enabled(self):
        before = benchmark_case("one", 100.0)
        after = copy.deepcopy(before)
        before["executionCost"] = case(evidence("1"))["executionCost"]
        after["executionCost"] = case(evidence("2"))["executionCost"]
        # Bind billing evidence to the fixture's real execution identity.
        for item in (before, after):
            item["executionId"] = item["rawEvaluationEvidence"]["executionDetail"][
                "execution"
            ]["id"]
            rebind_cost(item, item["executionId"])
        baseline, candidate = baseline_matrix([before]), candidate_matrix([after])
        advisory = comparison.build_comparison_report(baseline, candidate)
        self.assertTrue(advisory["passed"])
        gated = comparison.build_comparison_report(
            baseline, candidate, max_cost_regression_percent="10"
        )
        self.assertFalse(gated["passed"])
        self.assertEqual(gated["executionCost"]["regressedCurrencies"], ["USD"])


if __name__ == "__main__":
    unittest.main()
