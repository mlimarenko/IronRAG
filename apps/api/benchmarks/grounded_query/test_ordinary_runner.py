from __future__ import annotations

import hashlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock
from uuid import uuid4

import requests

sys.path.insert(0, str(Path(__file__).resolve().parent))

import run_live_benchmark as benchmark
from test_execution_cost import evidence, snapshot, tool_billing, tool_call
from test_latency_regression import healthy_measurement_protocol

from apps.api.benchmarks.benchmark_test_support import FIXTURE_TIMESTAMP, canonical_execution_detail


class FakeResponse:
    def __init__(self, status_code: int, payload: object, headers: dict[str, str] | None = None):
        self.status_code = status_code
        self._payload = payload
        self.headers = headers or {}
        self.content = json.dumps(payload).encode("utf-8")

    def json(self):
        return self._payload


class FakeSession:
    def __init__(self):
        self.responses: list[FakeResponse | requests.RequestException] = []
        self.requests: list[dict[str, object]] = []
        self.receipt = True
        self.force_nonce: str | None = None

    def _respond(self, method: str, url: str, headers=None, data=None):
        headers = headers or {}
        identity = headers.get(benchmark.ORDINARY_IDENTITY_HEADER)
        nonce = headers.get(benchmark.ORDINARY_NONCE_HEADER)
        response_headers = {}
        if identity and self.receipt:
            response_headers[benchmark.ORDINARY_IDENTITY_HEADER] = identity
            response_headers[benchmark.ORDINARY_NONCE_HEADER] = self.force_nonce or nonce
        self.requests.append(
            {
                "method": method,
                "url": url,
                "headers": dict(headers),
                "data": data,
            }
        )
        response = self.responses.pop(0) if self.responses else FakeResponse(200, {})
        if isinstance(response, requests.RequestException):
            raise response
        response.headers.update(response_headers)
        return response

    def get(self, url, headers=None, **kwargs):
        return self._respond("GET", url, headers)

    def request(self, method, url, data=None, headers=None, **kwargs):
        return self._respond(method, url, headers, data)


def target() -> benchmark.OrdinaryTarget:
    release = release_bundle_payload()
    return benchmark.OrdinaryTarget(
        base_url="https://graph.example/v1",
        release_bundle_sha256=hashlib.sha256(json.dumps(release).encode()).hexdigest(),
        release_pipeline_id=release["pipeline_id"],
        source_commit=release["commit"],
        backend_image_digest=release["images"][0]["digest"],
        release=release["version"],
        service="ironrag-api",
        environment="test",
        role="api",
        executable_sha256="c" * 64,
        postgres_deployment_id="11111111-1111-4111-8111-111111111111",
        postgres_instance_fingerprint_sha256="d" * 64,
        redis_run_id_sha256="e" * 64,
        redis_logical_db=0,
    )


def release_bundle_payload() -> dict:
    repository = "registry.example/ironrag/backend"
    digest = "sha256:" + "b" * 64
    return {
        "schema": "ci-components.release/v1",
        "commit": "a" * 40,
        "version": "0.6.6-rc.1",
        "pipeline_id": "1",
        "images": [{
            "artifact_key": "backend",
            "build_job": "image:backend:build",
            "repository": repository,
            "digest": digest,
            "digest_ref": f"{repository}@{digest}",
        }],
    }


def target_payload() -> dict:
    t = target()
    return {
        "baseUrl": t.base_url,
        "releaseBundleSha256": t.release_bundle_sha256,
        "service": t.service,
        "environment": t.environment,
        "role": t.role,
        "executableSha256": t.executable_sha256,
        "postgres": {
            "deploymentId": t.postgres_deployment_id,
            "instanceFingerprintSha256": t.postgres_instance_fingerprint_sha256,
        },
        "redis": {"runIdSha256": t.redis_run_id_sha256, "logicalDb": t.redis_logical_db},
    }


def write_ordinary_inputs(
    directory: Path, payload: dict | None = None, release: dict | None = None
) -> tuple[Path, str, Path]:
    release_bytes = json.dumps(release if release is not None else release_bundle_payload()).encode()
    bundle = directory / "release.json"
    bundle.write_bytes(release_bytes)
    if payload is None:
        payload = target_payload()
        payload["releaseBundleSha256"] = hashlib.sha256(release_bytes).hexdigest()
    target_bytes = json.dumps(payload).encode()
    path = directory / "ordinary.json"
    path.write_bytes(target_bytes)
    path.chmod(0o600)
    return path, hashlib.sha256(target_bytes).hexdigest(), bundle


def witness() -> dict:
    t = target()
    return {
        "startupId": str(uuid4()),
        "identitySha256": "f" * 64,
        "service": t.service,
        "version": t.release,
        "environment": t.environment,
        "role": t.role,
        "binarySha256": t.executable_sha256,
        "resolvedConfigSha256": "1" * 64,
        "runtimeResourcesSha256": benchmark.stable_json_sha256({}),
        "postgres": {
            "deploymentId": t.postgres_deployment_id,
            "instanceFingerprintSha256": t.postgres_instance_fingerprint_sha256,
        },
        "redis": {"runIdSha256": t.redis_run_id_sha256, "logicalDb": t.redis_logical_db},
    }


def version() -> dict:
    t = target()
    w = witness()
    return {
        "service": t.service,
        "version": t.release,
        "environment": t.environment,
        "role": t.role,
        "deploymentId": t.postgres_deployment_id,
        "binarySha256": t.executable_sha256,
        "resolvedConfigSha256": w["resolvedConfigSha256"],
        "runtimeResources": {},
        "runtimeResourcesSha256": w["runtimeResourcesSha256"],
        "redisEndpointSha256": None,
        "redisServiceSha256": None,
        "databaseTlsLeafSha256": None,
        "redisTlsLeafSha256": None,
    }


class OrdinaryTargetTests(unittest.TestCase):
    def test_target_shape_is_strict_and_witness_matches(self) -> None:
        t = target()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.assertEqual(benchmark.load_ordinary_target(*write_ordinary_inputs(root)), t)
            payload = target_payload()
            payload["extra"] = True
            with self.assertRaises(ValueError):
                benchmark.load_ordinary_target(*write_ordinary_inputs(root, payload))
        self.assertEqual(benchmark.validate_ordinary_witness(witness(), t)["service"], t.service)

    def test_source_commit_and_image_are_bound_to_the_pinned_release_bundle(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path, pin, bundle = write_ordinary_inputs(root)
            altered = release_bundle_payload()
            altered["commit"] = "9" * 40
            bundle.write_text(json.dumps(altered), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "release bundle does not match"):
                benchmark.load_ordinary_target(path, pin, bundle)

            path, pin, bundle = write_ordinary_inputs(root)
            altered = release_bundle_payload()
            backend = altered["images"][0]
            backend["digest"] = "sha256:" + "9" * 64
            backend["digest_ref"] = f"{backend['repository']}@{backend['digest']}"
            bundle.write_text(json.dumps(altered), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "release bundle does not match"):
                benchmark.load_ordinary_target(path, pin, bundle)

            path, pin, bundle = write_ordinary_inputs(root)
            payload = target_payload()
            payload["executableSha256"] = "9" * 64
            path.write_text(json.dumps(payload), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "ordinary target does not match"):
                benchmark.load_ordinary_target(path, pin, bundle)

    def test_unidentified_release_cannot_be_attested(self) -> None:
        release = release_bundle_payload()
        release["version"] = "unversioned-local-build"
        with tempfile.TemporaryDirectory() as directory:
            inputs = write_ordinary_inputs(Path(directory), release=release)
            with self.assertRaisesRegex(ValueError, "requires an identified release"):
                benchmark.load_ordinary_target(*inputs)

    def test_foreign_or_old_process_is_rejected(self) -> None:
        foreign = witness()
        foreign["service"] = "other"
        with self.assertRaises(benchmark.OrdinaryAttestationError):
            benchmark.validate_ordinary_witness(foreign, target())

    def test_ordinary_version_requires_explicit_null_dependency_pins(self) -> None:
        for key in benchmark.PINNED_DEPENDENCY_FIELDS:
            payload = version()
            del payload[key]
            with self.subTest(key=key, state="missing"), self.assertRaisesRegex(
                benchmark.OrdinaryAttestationError, key
            ):
                benchmark.validate_ordinary_version(payload, witness(), target())
            payload[key] = "a" * 64
            with self.subTest(key=key, state="pinned"), self.assertRaisesRegex(
                benchmark.OrdinaryAttestationError, key
            ):
                benchmark.validate_ordinary_version(payload, witness(), target())


class OrdinaryClientTests(unittest.TestCase):
    def client(self, fake: FakeSession) -> benchmark.BenchmarkClient:
        client = benchmark.BenchmarkClient(
            "https://graph.example/v1",
            "session",
            "3" * 64,
            ordinary_target=target(),
        )
        client.http = fake
        return client

    def test_preflight_and_guarded_get_post_receipts(self) -> None:
        fake = FakeSession()
        fake.responses = [FakeResponse(200, witness()), FakeResponse(200, version())]
        client = self.client(fake)
        self.assertEqual(client.preflight_ordinary()["version"], target().release)
        fake.responses = [FakeResponse(200, {"ok": True})]
        self.assertEqual(client.get_json("/ops/libraries/22222222-2222-4222-8222-222222222222"), {"ok": True})
        fake.responses = [FakeResponse(200, {"ok": True})]
        self.assertEqual(
            client.post_json(
                "/knowledge/libraries/22222222-2222-4222-8222-222222222222/search",
                {"query": "q"},
            ),
            {"ok": True},
        )
        self.assertEqual(fake.requests[-1]["headers"]["Content-Type"], benchmark.ORDINARY_MEDIA_TYPE)
        self.assertNotIn("+json", fake.requests[-1]["headers"]["Content-Type"])
        self.assertEqual(len(client.ordinary_receipts), 3)

    def test_missing_or_wrong_receipt_aborts_before_response(self) -> None:
        for mutate in ("missing", "wrong"):
            fake = FakeSession()
            fake.responses = [FakeResponse(200, witness()), FakeResponse(200, version())]
            client = self.client(fake)
            client.preflight_ordinary()
            fake.responses = [FakeResponse(200, {"ok": True})]
            if mutate == "missing":
                fake.receipt = False
            else:
                fake.force_nonce = str(uuid4())
            with self.subTest(mutate=mutate):
                with self.assertRaises(benchmark.OrdinaryAttestationError):
                    client.get_json("/query/executions/22222222-2222-4222-8222-222222222222")
                request_count = len(fake.requests)
                fake.receipt = True
                fake.force_nonce = None
                with self.assertRaises(benchmark.OrdinaryAttestationError):
                    client.get_json("/version")
                self.assertEqual(len(fake.requests), request_count)

    def test_finalize_detects_process_change_before_output(self) -> None:
        fake = FakeSession()
        fake.responses = [FakeResponse(200, witness()), FakeResponse(200, version())]
        client = self.client(fake)
        client.preflight_ordinary()
        changed = witness()
        changed["startupId"] = str(uuid4())
        fake.responses = [FakeResponse(200, changed)]
        with self.assertRaises(benchmark.OrdinaryAttestationError):
            client.finalize_ordinary()

    def test_invalid_ordinary_run_writes_no_artifact(self) -> None:
        t = target()
        with tempfile.TemporaryDirectory() as directory:
            path, pin, bundle = write_ordinary_inputs(Path(directory))
            args = benchmark.parse_args([
                "--base-url", t.base_url,
                "--tls-certificate-sha256", "3" * 64,
                "--workspace-id", "00000000-0000-4000-8000-000000000007",
                "--ordinary-target", str(path),
                "--ordinary-target-sha256", pin,
                "--ordinary-release-bundle", str(bundle),
                "--skip-upload",
                "--canonicalize-reused-library",
                "--library-id", "22222222-2222-4222-8222-222222222222",
                "--suite", str(benchmark.default_suite_paths()[0]),
            ])
            client = mock.Mock()
            client.preflight_ordinary.side_effect = benchmark.OrdinaryAttestationError("old process")
            with (
                mock.patch.object(benchmark, "parse_args", return_value=args),
                mock.patch.object(benchmark, "resolve_session_cookie", return_value="session"),
                mock.patch.object(benchmark, "build_host_eligibility_policy", return_value={}),
                mock.patch.object(benchmark, "validate_host_eligibility_policy", return_value=[]),
                mock.patch.object(benchmark, "validate_release_host_eligibility_policy", return_value=[]),
                mock.patch.object(benchmark, "capture_host_activity_sample", return_value=({}, {})),
                mock.patch.object(benchmark, "evaluate_host_snapshot", return_value={"passed": True}),
                mock.patch.object(benchmark, "build_environment_identity", return_value={}),
                mock.patch.object(benchmark, "BenchmarkClient", return_value=client),
                mock.patch.object(benchmark, "write_json") as write_json,
            ):
                self.assertEqual(benchmark.main(), 2)
                client.preflight_ordinary.assert_called_once()
                write_json.assert_not_called()

    def test_tool_costs_share_the_turn_witness_and_have_distinct_receipts(self) -> None:
        fake = FakeSession()
        client = self.client(fake)
        detail = canonical_execution_detail()
        root = detail["execution"]["id"]
        snap = snapshot(root)
        calls = snap["iterations"][0]["responseToolCalls"]
        fake.responses = [
            FakeResponse(200, witness()), FakeResponse(200, version()),
            FakeResponse(200, evidence()), FakeResponse(200, snap),
        ]
        paths = []
        for name, kind in benchmark.TOOL_BILLING_KINDS.items():
            tool_id = str(uuid4())
            calls.append(tool_call(name, tool_id, kind))
            paths.append(f"/billing/executions/{kind}/{tool_id}")
            fake.responses.append(FakeResponse(200, tool_billing(tool_id, kind)))
        client.preflight_ordinary()
        cost = benchmark.fetch_execution_cost(client, root, execution_detail=detail)
        self.assertEqual(cost["status"], "measured")
        receipts = client.ordinary_receipts
        self.assertEqual([r["path"] for r in receipts[-2:]], paths)
        self.assertEqual({r["identitySha256"] for r in receipts}, {client.ordinary_identity})
        self.assertEqual(len({r["nonce"] for r in receipts}), len(receipts))

    def test_guarded_case_failures_abort_only_without_a_receipt(self) -> None:
        question = "Which value was recorded?"
        detail = canonical_execution_detail("The recorded value was seven.", question=question)
        execution = detail["execution"]
        billing_path = "/billing/executions/query_execution/" + execution["id"]
        document = {
            "id": str(uuid4()), "readableRevisionId": str(uuid4()), "fileName": "source.json",
            "libraryId": execution["libraryId"], "workspaceId": execution["workspaceId"],
            "documentState": "active", "status": "ready",
        }
        source_path = f"/content/documents/{document['id']}/source?revisionId={document['readableRevisionId']}"
        source = FakeResponse(200, {"value": 7})
        tool_id = str(uuid4())
        tool_path = f"/billing/executions/knowledge_search/{tool_id}"
        other_session = str(uuid4())
        overflow = canonical_execution_detail(
            question=question, execution_id=str(uuid4()), conversation_id=other_session, with_chunk=True,
        )
        overflow["chunkReferences"][0]["score"] = 10**309
        for stage, failure, expected_exit in (
            ("state", FakeResponse(200, {"state": {"libraryId": str(uuid4())}}), 2),
            ("inventory", FakeResponse(200, {"items": [], "scopePending": True}), 2),
            ("inventory", requests.ConnectionError("private transport detail"), 2),
            ("source", FakeResponse(404, {}), 2),
            ("summary", FakeResponse(200, {"libraryId": str(uuid4())}), 2),
            ("session", requests.ConnectionError("private transport detail"), 2),
            ("session", FakeResponse(503, {}), 1),
            ("session", FakeResponse(200, {}), 1),
            ("session", FakeResponse(200, {"id": "not-a-session"}), 1),
            ("duplicate", FakeResponse(200, {"id": execution["conversationId"]}), 1),
            ("turn", FakeResponse(200, {}), 1),
            ("detail", FakeResponse(200, []), 1),
            ("score", FakeResponse(200, overflow), 1),
            ("rank", FakeResponse(200, {"documentHits": [{}]}), 1),
            ("rank", requests.ConnectionError("private transport detail"), 2),
            ("billing", requests.ConnectionError("private transport detail"), 2),
            ("billing", FakeResponse(503, {}), 0),
            ("tool", requests.ConnectionError("private transport detail"), 2),
            ("tool", FakeResponse(404, {}), 0),
        ):
            with self.subTest(stage=stage, exit=expected_exit), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                target_file, pin, bundle = write_ordinary_inputs(root)
                suite_file = root / "suite.json"
                cases = [{"id": "test", "question": question}]
                extra_case = []
                billing = [failure]
                if stage == "duplicate":
                    cases.append({"id": "another", "question": question})
                    billing = [FakeResponse(200, evidence()), FakeResponse(200, snapshot())]
                elif stage in ("session", "turn", "detail", "rank", "score"):
                    cases.append({"id": "another", "question": question})
                    if stage == "score":
                        cases[0]["precedingTurns"] = [
                            {"id": "context", "question": "What was measured?", "answerRequiredAll": ["second"]}
                        ]
                    other = canonical_execution_detail(
                        "A second answer.", question="What was measured?" if stage == "score" else question,
                        execution_id=str(uuid4()), conversation_id=other_session,
                    )
                    other_id = other["execution"]["id"]
                    other_cost = dict(evidence(), owningExecutionId=other_id, totalCost="0.2")
                    extra_case = [
                        FakeResponse(200, {"id": other["execution"]["conversationId"]}),
                        FakeResponse(200, other), FakeResponse(200, other),
                        FakeResponse(200, other_cost), FakeResponse(200, snapshot(other_id)),
                    ][:{"session": 0, "turn": 1, "detail": 2, "rank": 5, "score": 5}[stage]]
                    extra_case.append(failure)
                    billing = [FakeResponse(200, evidence()), FakeResponse(200, snapshot())]
                elif stage == "tool":
                    snap = snapshot()
                    snap["iterations"][0]["responseToolCalls"] = [
                        tool_call("search_documents", tool_id, "knowledge_search")
                    ]
                    billing = [FakeResponse(200, evidence()), FakeResponse(200, snap), failure]
                (root / document["fileName"]).write_bytes(source.content)
                suite_file.write_text(json.dumps({
                    "suiteId": "receipt",
                    "documents": [document["fileName"]],
                    "cases": cases,
                }), encoding="utf-8")
                output = root / "result"
                args = benchmark.parse_args([
                    "--base-url", target().base_url,
                    "--tls-certificate-sha256", "3" * 64,
                    "--workspace-id", execution["workspaceId"],
                    "--ordinary-target", str(target_file),
                    "--ordinary-target-sha256", pin,
                    "--ordinary-release-bundle", str(bundle),
                    "--skip-upload", "--canonicalize-reused-library",
                    "--library-id", execution["libraryId"],
                    "--suite", str(suite_file), "--output-dir", str(output), "--strict",
                ])
                fake = FakeSession()
                process = witness()
                fake.responses = [
                    FakeResponse(200, process), FakeResponse(200, version()),
                    failure if stage == "state" else FakeResponse(200, {"state": {
                        "libraryId": execution["libraryId"], "queueDepth": 0, "runningAttempts": 0,
                        "readableDocumentCount": 1, "degradedState": "healthy",
                        "knowledgeGenerationState": None, "latestKnowledgeGenerationId": None,
                    }}),
                    failure if stage == "inventory" else FakeResponse(200, {
                        "items": [document], "scopePending": False, "snapshotAt": FIXTURE_TIMESTAMP, "totalCount": 1,
                    }),
                    failure if stage == "source" else source,
                    failure if stage == "summary" else FakeResponse(200, {"libraryId": execution["libraryId"]}),
                    *extra_case,
                    FakeResponse(200, {"id": execution["conversationId"]}),
                    FakeResponse(200, detail), FakeResponse(200, detail),
                    *billing,
                    FakeResponse(200, {"documentHits": []}),
                    *([failure] if stage == "duplicate" else []),
                    FakeResponse(200, process), FakeResponse(200, version()),
                ]
                host = healthy_measurement_protocol(cache_policy=args.cache_policy, round_id=args.round_id)
                with (
                    mock.patch.object(benchmark, "parse_args", return_value=args),
                    mock.patch.object(benchmark, "resolve_session_cookie", return_value="session"),
                    mock.patch.object(benchmark, "capture_host_activity_sample",
                                      return_value=(host["hostPreflightStart"], host["hostPreflight"])),
                    mock.patch.object(benchmark, "build_environment_identity", return_value=host["environmentIdentity"]),
                    mock.patch.object(benchmark, "capture_host_snapshot",
                                      side_effect=[host["hostMidflight"], host["hostPostflight"]]),
                    mock.patch.object(benchmark.BenchmarkClient, "_new_session", return_value=fake),
                    mock.patch("sys.stdout", new_callable=io.StringIO),
                    mock.patch("sys.stderr", new_callable=io.StringIO) as stderr,
                ):
                    observed_exit = benchmark.main()
                self.assertEqual(observed_exit, expected_exit, stderr.getvalue())
                if expected_exit == 2:
                    self.assertFalse(output.exists())
                    failed_path = {
                        "state": "/ops/libraries/" + execution["libraryId"],
                        "inventory": "/documents?limit=100",
                        "source": source_path,
                        "summary": "/summary",
                        "session": "/sessions", "billing": billing_path, "tool": tool_path,
                        "rank": "/search",
                    }[stage]
                    self.assertTrue(fake.requests[-1]["url"].endswith(failed_path))
                    self.assertNotIn("private transport detail", stderr.getvalue())
                    continue
                matrix = json.loads((output / "matrix.result.json").read_text(encoding="utf-8"))
                self.assertTrue(matrix["measurementProtocol"]["releaseEvidenceEligible"])
                suite = matrix["suites"][0]
                if stage in ("billing", "tool"):
                    self.assertEqual(suite["cases"][0]["executionCost"]["status"], "unavailable")
                    continue
                self.assertEqual([row["caseId"] for row in suite["cases"]], suite["caseOrder"])
                failed, completed = reversed(suite["cases"]) if stage == "duplicate" else suite["cases"]
                self.assertEqual(
                    failed["caseDefinitionSha256"],
                    benchmark.case_definition_sha256(benchmark.BenchmarkCase(**failed["casePolicy"])),
                )
                self.assertIn("case_execution_error", failed["failedChecks"])
                self.assertFalse(failed["strictCasePass"])
                if failure.status_code == 503:
                    self.assertIn("503", failed["caseExecutionError"])
                self.assertTrue(completed["strictCasePass"])
                sessions = [execution["conversationId"]]
                if stage in ("session", "duplicate"):
                    self.assertIsNone(failed["querySessionId"])
                    self.assertIsNone(failed["answerLatencyMs"])
                else:
                    sessions.insert(0, other["execution"]["conversationId"])
                    self.assertEqual(failed["querySessionId"], sessions[0])
                    self.assertIsNotNone(failed["answerLatencyMs"])
                self.assertEqual(suite["querySessionIds"], sessions)
                self.assertEqual(matrix["summary"]["answerLatencyMs"]["sampleCount"], len(sessions))
                cost = matrix["summary"]["executionCost"]
                if stage == "rank":
                    self.assertEqual(failed["answer"], "A second answer.")
                    self.assertEqual(failed["executionCost"]["status"], "measured")
                    self.assertEqual(cost["observedTotalsByCurrency"], {"USD": "0.3"})
                    self.assertFalse(failed["conversationHistoryComplete"])
                else:
                    self.assertEqual(failed["executionCost"]["status"], "not_measured")
                    self.assertEqual(cost["observedTotalsByCurrency"], {"USD": "0.1"})
                    self.assertFalse(cost["complete"])
                self.assertEqual(sum(r["url"].endswith("/sessions") for r in fake.requests), 2)
                if stage == "score":
                    self.assertEqual(failed["conversationCost"]["observedTotalsByCurrency"], {"USD": "0.2"})
                    self.assertFalse(failed["conversationHistoryComplete"])
                    self.assertEqual(failed["turnExecutions"][0]["answer"], "A second answer.")
                self.assertEqual(
                    sum(r["url"].endswith("/turns") for r in fake.requests),
                    len(sessions) + (stage == "score"),
                )
                self.assertEqual(
                    sum("/billing/" in r["url"] for r in fake.requests),
                    1 + (stage in ("rank", "score")),
                )

    def test_normal_pinned_client_does_not_require_ordinary_headers(self) -> None:
        fake = FakeSession()
        fake.responses = [FakeResponse(200, version())]
        client = benchmark.BenchmarkClient(
            "https://graph.example/v1", "session", "3" * 64
        )
        client.http = fake
        self.assertEqual(client.get_json("/version")["version"], target().release)
        self.assertNotIn(benchmark.ORDINARY_IDENTITY_HEADER, fake.requests[0]["headers"])


if __name__ == "__main__":
    unittest.main()
