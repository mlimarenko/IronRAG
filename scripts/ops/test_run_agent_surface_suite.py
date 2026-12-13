import importlib.util
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "agent_surface_suite", Path(__file__).with_name("run-agent-surface-suite.py")
)
suite = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = suite
spec.loader.exec_module(suite)


class SuiteSessionTests(unittest.TestCase):
    def test_mapping_before_dispatch_and_propagation(self):
        cases = [{"id": "one", "question": "first"}, {"id": "two", "question": "second"}]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite_path = root / "suite.json"
            mapping_path = root / "sessions.json"
            suite_path.write_text(json.dumps({"cases": cases}))
            argv = ["--library-id", "lib", "--suite-path", str(suite_path),
                    "--external-agent-sessions", str(mapping_path), "--reports-dir", str(root / "reports")]
            invalid = [None, "{}", '{"one":"ses_A","one":"ses_B","two":"ses_C"}',
                       '{"one":"ses_A","two":"ses_A"}', '{"one":"bad","two":"ses_B"}',
                       '{"one":"ses_A","two":"ses_B","extra":"ses_C"}']
            with patch.dict(os.environ, {"IRONRAG_PROBE_PASSWORD": "test"}), \
                 patch.object(suite, "run_case") as run:
                for content in invalid:
                    if content is not None:
                        mapping_path.write_text(content)
                        mapping_path.chmod(0o600)
                    with self.subTest(content=content), self.assertRaises(SystemExit):
                        suite.main(argv)
                    run.assert_not_called()
                mapping_path.write_text('{"one":"ses_A","two":"ses_B"}')
                mapping_path.chmod(0o644)
                with self.assertRaises(SystemExit):
                    suite.main(argv)
                run.assert_not_called()
                mapping_path.chmod(0o600)
                run.side_effect = [
                    suite.CaseResult("one", 0, None, [], ""),
                    suite.CaseResult("two", 0, None, [], ""),
                ]
                self.assertEqual(suite.main(argv), 0)
                self.assertEqual([call.kwargs["external_agent_session"] for call in run.call_args_list],
                                 ["ses_A", "ses_B"])
                command = suite.build_case_command(
                    base_url="http://example", login="admin", library_id="lib", workspace_id=None,
                    case=cases[0], report_path=root / "report", external_agent_session="ses_A")
                index = command.index("--external-agent-session")
                self.assertEqual(command[index + 1], "ses_A")

    def test_duplicate_suite_ids_rejected(self):
        with self.assertRaisesRegex(ValueError, "duplicate case"):
            suite.load_session_mapping("unused", [
                {"id": "one", "question": "a"}, {"id": "one", "question": "b"}])


if __name__ == "__main__":
    unittest.main()
