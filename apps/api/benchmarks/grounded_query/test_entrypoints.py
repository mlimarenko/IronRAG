from __future__ import annotations

import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import run_live_benchmark as benchmark  # noqa: E402


class BenchmarkEntrypointTests(unittest.TestCase):
    def test_make_and_cli_select_every_registered_suite(self) -> None:
        result = subprocess.run(
            [
                "make", "--no-print-directory", "--eval",
                'entrypoint-registry:;@printf "%s\\n" "$(IRONRAG_GOLDEN_SUITES)"',
                "entrypoint-registry",
            ],
            cwd=benchmark.REPOSITORY_ROOT,
            check=True,
            capture_output=True,
            text=True,
            timeout=15,
        )
        make_paths = [benchmark.REPOSITORY_ROOT / item for item in result.stdout.split()]
        cli_paths = benchmark.default_suite_paths()
        registry = sorted(Path(benchmark.__file__).parent.glob("golden_*_suite.json"))
        self.assertTrue(registry)
        self.assertEqual(cli_paths, registry)
        self.assertEqual(make_paths, registry)
        for path in cli_paths:
            documents, cases, _ = benchmark.load_suite(path)
            self.assertTrue(documents, path.name)
            self.assertTrue(cases, path.name)

    def test_registry_discovery_is_stable_and_includes_added_suites(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in ("golden_z_suite.json", "golden_a_suite.json", "rank_relevance.json"):
                (root / name).write_text("{}", encoding="utf-8")
            with mock.patch.object(benchmark, "__file__", str(root / "run_live_benchmark.py")):
                self.assertEqual(
                    [path.name for path in benchmark.default_suite_paths()],
                    ["golden_a_suite.json", "golden_z_suite.json"],
                )
                (root / "golden_b_suite.json").write_text("{}", encoding="utf-8")
                self.assertEqual(
                    [path.name for path in benchmark.default_suite_paths()],
                    ["golden_a_suite.json", "golden_b_suite.json", "golden_z_suite.json"],
                )

    def test_empty_registry_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            with mock.patch.object(benchmark, "__file__", str(Path(directory) / "runner.py")):
                with self.assertRaises(ValueError):
                    benchmark.default_suite_paths()

    def test_make_refuses_empty_selection_instead_of_running_the_registry(self) -> None:
        for target, variable in (
            ("benchmark-grounded", "IRONRAG_BENCHMARK_SUITES"),
            ("benchmark-grounded-seed", "IRONRAG_BENCHMARK_SUITES"),
            ("benchmark-golden", "IRONRAG_GOLDEN_SUITES"),
            ("benchmark-golden-seed", "IRONRAG_GOLDEN_SUITES"),
            ("benchmark-golden", "IRONRAG_BENCHMARK_SUITES"),
        ):
            with self.subTest(target=target, variable=variable):
                result = subprocess.run(
                    ["make", "--no-print-directory", target, f"{variable}= "],
                    cwd=benchmark.REPOSITORY_ROOT,
                    env={"PATH": os.environ["PATH"]},
                    capture_output=True,
                    text=True,
                    timeout=15,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("No benchmark suites selected", result.stderr)

    def test_invalid_selection_stops_before_network_or_output(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            output = root / "results"

            def suite(name: str, suite_id: str, *, empty: bool = False, **policy) -> str:
                path = root / name
                path.parent.mkdir(exist_ok=True)
                path.write_text(json.dumps({
                    "suiteId": suite_id,
                    "documents": [],
                    "cases": [] if empty else [{"id": "test", "question": "What?"}],
                    **policy,
                }), encoding="utf-8")
                return str(path)

            first = suite("one.json", "first")
            alias = root / "alias.json"
            alias.hardlink_to(first)
            for selection, diagnostic in (
                (["--suite", ""], "empty benchmark suite selection"),
                (["--suite", suite("bad.json", " ")], "missing benchmark suite id"),
                (["--suite", suite("null.json", "null", strictBlocking=None)], "strictBlocking"),
                (["--suite", suite("text.json", "text", strictBlocking="false")], "strictBlocking"),
                (["--suite", suite("empty.json", "empty", empty=True)], "no cases selected"),
                (["--suite", suite("names.json", "names", documents=["a/x", "b/x"])], "filename is ambiguous"),
                (["--suite", first, "--workspace-id", "invalid"], "--workspace-id"),
                (["--suite", first, "--library-id", "invalid"], "--library-id"),
                (["--suite", first, "--suite", first], "duplicate benchmark suite id"),
                (["--suite", first, "--suite", suite("copy.json", "first")], "duplicate benchmark suite id"),
                (["--suite", first, "--suite", suite("sub/one.json", "other")], "distinct paths"),
                (["--suite", suite("matrix.json", "matrix")], "distinct paths"),
                (["--suite", first, "--output", str(output / "one.result.json")], "distinct paths"),
                (["--suite", first, "--output", str(output / benchmark.RANK_TREND_FILE_NAME)], "distinct paths"),
                (["--suite", first, "--output", str(output)], "also used as a directory"),
                (["--suite", first, "--upload-only", "--output", str(output)], "also used as a directory"),
                (["--suite", first, "--output", str(root / "sub")], "not a regular file"),
                (["--suite", first, "--output", first], "overwrite an input"),
                (["--suite", first, "--upload-only", "--output", str(alias)], "overwrite an input"),
            ):
                args = benchmark.parse_args([
                    "--base-url", "https://api.invalid/v1", "--workspace-id", "00000000-0000-4000-8000-000000000007",
                    "--tls-certificate-sha256", "1" * 64, "--output-dir", str(output),
                    *selection,
                ])
                with (
                    self.subTest(selection=selection),
                    mock.patch.object(benchmark, "parse_args", return_value=args),
                    mock.patch.object(benchmark, "resolve_session_cookie"),
                    mock.patch.object(benchmark, "BenchmarkClient") as client,
                    contextlib.redirect_stderr(io.StringIO()) as stderr,
                ):
                    self.assertEqual(benchmark.main(), 2)
                    self.assertIn(diagnostic, stderr.getvalue())
                    client.assert_not_called()
                    self.assertFalse(output.exists())

    def test_existing_results_cannot_alias_another_output(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shared = root / "shared.json"
            shared.write_text("original", encoding="utf-8")
            for name in ("upload.result.json", "matrix.result.json", "one.result.json"):
                (root / name).hardlink_to(shared)
            for flags in ([], ["--upload-only"]):
                args = benchmark.parse_args(["--output-dir", directory, "--output", str(shared), *flags])
                with self.subTest(flags=flags), self.assertRaisesRegex(ValueError, "same file"):
                    benchmark.plan_results(args, [Path("one.json")], [])
            self.assertEqual(shared.read_text(encoding="utf-8"), "original")

    def test_result_paths_protect_corpus_rank_and_run_inputs(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "document.txt"
            source.write_text("original", encoding="utf-8")
            suite = root / "one.json"
            (root / benchmark.RANK_TREND_FILE_NAME).symlink_to(source)
            args = benchmark.parse_args(["--output-dir", directory])
            with self.assertRaisesRegex(ValueError, "overwrite an input"):
                benchmark.plan_results(args, [suite], [source])
            for flag in ("--ordinary-target", "--ordinary-release-bundle", "--data-state-file"):
                args = benchmark.parse_args(["--output", str(source), flag, str(source)])
                with self.subTest(flag=flag), self.assertRaisesRegex(ValueError, "overwrite an input"):
                    benchmark.plan_results(args, [suite], [])
            with mock.patch.dict(os.environ, {"IRONRAG_SESSION_COOKIE_FILE": str(source)}):
                for path in (source, root / benchmark.RANK_RELEVANCE_FILE_NAME):
                    args = benchmark.parse_args(["--output", str(path)])
                    with self.subTest(path=path), self.assertRaisesRegex(ValueError, "overwrite an input"):
                        benchmark.plan_results(args, [suite], [])

    def test_explicit_suite_does_not_expand_to_registry(self) -> None:
        args = benchmark.parse_args([
            "--base-url", "https://api.invalid/v1",
            "--tls-certificate-sha256", "1" * 64,
            "--workspace-id", "workspace",
            "--suite", "selected_suite.json",
        ])
        with (
            mock.patch.object(benchmark, "parse_args", return_value=args),
            mock.patch.object(benchmark, "resolve_session_cookie", return_value="session"),
            mock.patch.object(benchmark, "capture_host_activity_sample", return_value=({}, {})),
            mock.patch.object(benchmark, "evaluate_host_snapshot", return_value={"passed": True}),
            mock.patch.object(benchmark, "default_suite_paths") as registry,
            mock.patch.object(benchmark, "load_suite", side_effect=RuntimeError("selected")) as load,
            mock.patch.object(benchmark, "BenchmarkClient") as client,
        ):
            with self.assertRaisesRegex(RuntimeError, "selected"):
                benchmark.main()
            registry.assert_not_called()
            load.assert_called_once_with(Path("selected_suite.json").resolve())
            client.assert_not_called()

    def test_missing_target_is_refused_before_network(self) -> None:
        with (
            mock.patch.dict(os.environ, {}, clear=True),
            mock.patch.object(sys, "argv", ["run_live_benchmark.py"]),
            mock.patch.object(benchmark, "BenchmarkClient") as client,
            contextlib.redirect_stderr(io.StringIO()),
        ):
            self.assertEqual(benchmark.main(), 2)
            client.assert_not_called()

    def test_bad_endpoint_authority_is_rejected_without_echoing_userinfo(self) -> None:
        with (
            mock.patch.object(benchmark.BenchmarkClient, "_new_session") as open_session,
            self.assertRaises(ValueError) as rejected,
        ):
            benchmark.BenchmarkClient(
                "https://test:marker@example.invalid\uff0fhost/v1", "test-session", "1" * 64
            )
        self.assertEqual(
            str(rejected.exception), "benchmark base URL must be a canonical HTTPS /v1 endpoint"
        )
        self.assertTrue(rejected.exception.__suppress_context__)
        open_session.assert_not_called()

    def test_make_missing_target_refuses_before_creating_artifacts(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "not-created"
            result = subprocess.run(
                [
                    "make", "--no-print-directory", "benchmark-grounded",
                    "IRONRAG_BENCHMARK_BASE_URL=",
                    "IRONRAG_BENCHMARK_WORKSPACE_ID=workspace",
                    f"IRONRAG_BENCHMARK_OUTPUT_DIR={output}",
                ],
                cwd=benchmark.REPOSITORY_ROOT,
                env={**os.environ, "IRONRAG_SESSION_COOKIE": "test-only-session"},
                capture_output=True,
                timeout=15,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
