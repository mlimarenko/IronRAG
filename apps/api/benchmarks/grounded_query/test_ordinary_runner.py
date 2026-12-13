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

from apps.api.benchmarks.benchmark_test_support import canonical_execution_detail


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
                "--workspace-id", "workspace",
                "--ordinary-target", str(path),
                "--ordinary-target-sha256", pin,
                "--ordinary-release-bundle", str(bundle),
                "--skip-upload",
                "--canonicalize-reused-library",
                "--library-id", "22222222-2222-4222-8222-222222222222",
                "--suite", "suite.json",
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
                mock.patch.object(benchmark, "load_suite", return_value=([], [], {"suiteId": "s"})),
                mock.patch.object(benchmark, "build_environment_identity", return_value={}),
                mock.patch.object(benchmark, "BenchmarkClient", return_value=client),
                mock.patch.object(benchmark, "write_json") as write_json,
            ):
                self.assertEqual(benchmark.main(), 2)
                write_json.assert_not_called()

    def test_missing_cost_transport_receipt_aborts_matrix_but_receipted_error_does_not(self) -> None:
        question = "Which value was recorded?"
        detail = canonical_execution_detail("The recorded value was seven.", question=question)
        execution = detail["execution"]
        billing_path = "/billing/executions/query_execution/" + execution["id"]
        for billing, expected_exit in (
            (requests.ConnectionError("private transport detail"), 2),
            (FakeResponse(503, {}), 0),
        ):
            with self.subTest(billing=type(billing).__name__), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                target_file, pin, bundle = write_ordinary_inputs(root)
                suite_file = root / "suite.json"
                suite_file.write_text(json.dumps({
                    "suiteId": "receipt",
                    "documents": [],
                    "cases": [{"id": "test", "question": question}],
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
                    FakeResponse(200, {}),
                    FakeResponse(200, {"id": execution["conversationId"]}),
                    FakeResponse(200, detail), FakeResponse(200, detail),
                    billing, FakeResponse(200, {"documentHits": []}),
                    FakeResponse(200, process), FakeResponse(200, version()),
                ]
                with (
                    mock.patch.object(benchmark, "parse_args", return_value=args),
                    mock.patch.object(benchmark, "resolve_session_cookie", return_value="session"),
                    mock.patch.object(benchmark, "capture_host_activity_sample", return_value=({}, {})),
                    mock.patch.object(benchmark, "evaluate_host_snapshot", return_value={"passed": True}),
                    mock.patch.object(benchmark, "build_environment_identity", return_value={}),
                    mock.patch.object(benchmark, "capture_host_snapshot", return_value={}),
                    mock.patch.object(benchmark, "build_measurement_protocol", return_value={"releaseEvidenceEligible": True}),
                    mock.patch.object(benchmark, "wait_for_library_state", return_value=([], 0.1, 0.2)),
                    mock.patch.object(benchmark, "verify_server_corpus_bytes", return_value={}),
                    mock.patch.object(benchmark.BenchmarkClient, "_new_session", return_value=fake),
                    mock.patch("sys.stdout", new_callable=io.StringIO),
                    mock.patch("sys.stderr", new_callable=io.StringIO) as stderr,
                ):
                    observed_exit = benchmark.main()
                self.assertEqual(observed_exit, expected_exit, stderr.getvalue())
                if expected_exit:
                    self.assertFalse(output.exists())
                    self.assertTrue(fake.requests[-1]["url"].endswith(billing_path))
                    self.assertNotIn("private transport detail", stderr.getvalue())
                else:
                    matrix = json.loads((output / "matrix.result.json").read_text(encoding="utf-8"))
                    self.assertEqual(
                        matrix["suites"][0]["cases"][0]["executionCost"]["status"],
                        "unavailable",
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
