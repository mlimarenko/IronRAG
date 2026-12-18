import importlib.util
import json
import sys
import unittest
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch


spec = importlib.util.spec_from_file_location(
    "profile_agent_surfaces", Path(__file__).with_name("profile-agent-surfaces.py")
)
profile = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = profile
spec.loader.exec_module(profile)


class AnswerSurfaceTests(unittest.TestCase):
    def setUp(self):
        self.inputs = SimpleNamespace(
            assistant_require_all=["3", "4", "7"],
            assistant_forbid_any=["8"],
            external_agent_answer=None,
        )
        self.answer = profile.NativeAgentTerminal("3, 4, 7", "agent", "a" * 32, 1, 3)

    def statuses(self, checks):
        return {check.label: check.status for check in checks}

    def test_document_windows_share_identity_across_surfaces_without_collapsing_ranges(self):
        first = {
            "documentId": "00000000-0000-4000-8000-000000000022",
            "revisionId": "00000000-0000-4000-8000-000000000023",
            "sliceStartOffset": 0, "sliceEndOffset": 2, "excerpt": "Да",
        }
        windows = [first, {**first, "sliceStartOffset": 8, "sliceEndOffset": 10}]
        ui = {"documentWindowReferences": windows}
        compact = [{"kind": "document_window", **row} for row in reversed(windows)]
        assistant = profile.summarize_assistant_turn_artifacts(ui)
        mcp = profile.summarize_grounded_answer({
            "responseProfile": "compact", "referenceSummary": {"references": compact},
        })
        self.assertEqual(profile.total_reference_count(ui), 2)
        self.assertEqual(len(assistant.references), 2)
        self.assertEqual(assistant.references, mcp.references)

    def test_same_text_rule_on_both_surfaces(self):
        for text, required, forbidden in [
            ("3, 4, 7", "pass", "pass"),
            ("3, 4", "fail", "pass"),
            ("3, 4, 7, 8", "pass", "fail"),
        ]:
            with self.subTest(text=text):
                portal = self.statuses(profile._answer_text_gate_checks("assistant.run_1", text, self.inputs))
                external = self.statuses(profile.external_agent_gate_checks(
                    replace(self.answer, answer_text=text), self.inputs
                ))
                self.assertEqual(portal["assistant.run_1.required_terms"], required)
                self.assertEqual(portal["assistant.run_1.forbidden_terms"], forbidden)
                self.assertEqual(external["external_agent.required_terms"], required)
                self.assertEqual(external["external_agent.forbidden_terms"], forbidden)
                self.assertEqual(external["external_agent.provenance"], "fail")
                self.assertEqual(external["external_agent.terminal"], "pass")

    def test_grounded_answer_diagnostic_is_opt_in(self):
        args = SimpleNamespace(diagnostic_grounded_answer=False)
        with patch.object(profile, "_probe_grounded_answer") as probe:
            self.assertEqual(
                profile._probe_optional_grounded_answer(None, args, None, None),
                (None, None),
            )
            probe.assert_not_called()
        args.diagnostic_grounded_answer = True
        with patch.object(
            profile, "_probe_grounded_answer", return_value=("sample", "summary")
        ) as probe:
            self.assertEqual(
                profile._probe_optional_grounded_answer(None, args, None, None),
                ("sample", "summary"),
            )
            probe.assert_called_once()
        self.assertEqual(
            profile._build_grounded_answer_gate_checks(
                SimpleNamespace(
                    grounded_answer_summary=None, diagnostic_grounded_answer=False
                ),
                None,
            ),
            [],
        )
        checks = profile._build_grounded_answer_gate_checks(
            SimpleNamespace(
                grounded_answer_summary=None, diagnostic_grounded_answer=True
            ),
            None,
        )
        self.assertEqual(checks[0].label, "mcp.grounded_answer")

    def test_runtime_trace_mismatch_fails(self):
        trace = profile.RuntimeTraceProbeSummary("other", 1, 0, 0)
        self.assertEqual(self.statuses(profile._runtime_trace_gate_checks(trace, "trace"))["mcp.get_runtime_execution_trace_alignment"], "fail")
        self.assertEqual(self.statuses(profile._runtime_trace_gate_checks(
            profile.RuntimeTraceProbeSummary(None, 1, 0, 0), None
        ))["mcp.get_runtime_execution_trace_alignment"], "fail")

    def test_portal_nonterminal_fails(self):
        summary = profile.AssistantTurnSummary(
            1.0, 7, "3, 4, 7", 1, "verified", "running", "query", "trace",
            stream_event_count=2, tool_call_started_count=1, tool_call_finished_count=1,
        )
        thresholds = SimpleNamespace(
            assistant_expected_verification=None, assistant_min_references=1,
            max_first_frame_ms=None, max_completed_ms=None,
        )
        checks = profile._assistant_run_gate_checks(1, summary, self.inputs, thresholds)
        self.assertEqual(self.statuses(checks)["assistant.run_1.completed"], "fail")

    def test_direct_mcp_payload_never_counts_as_agent_capture(self):
        payload = {"responseProfile": "compact", "answerBody": "3, 4, 7", "finalAnswerReady": True}
        diagnostic = profile.summarize_grounded_answer(payload)
        for candidate in (None, payload, diagnostic):
            with self.subTest(candidate=candidate):
                self.assertEqual(self.statuses(profile.external_agent_gate_checks(candidate, self.inputs))["external_agent.capture"], "fail")
        with patch.object(profile, "_build_graph_gate_checks", return_value=[]), \
             patch.object(profile, "_build_document_gate_checks", return_value=[]), \
             patch.object(profile, "_build_assistant_gate_checks", return_value=[]), \
             patch.object(profile, "_build_runtime_gate_checks", return_value=[]), \
             patch.object(profile, "_build_grounded_answer_gate_checks", return_value=[
                 profile.GateCheck("mcp.grounded_answer.answer", "fail", "draft missing")
             ]), \
             patch.object(profile, "_build_tool_latency_gate_checks", return_value=[]):
            statuses = self.statuses(profile.build_gate_checks(self.inputs, None))
            self.assertEqual(statuses["external_agent.capture"], "fail")
            self.assertEqual(statuses["mcp.grounded_answer.answer"], "warn")


class NativeTerminalTests(unittest.TestCase):
    def setUp(self):
        self.user = {"id": "u", "type": "user", "text": "question", "time": {"created": 1},
                     "metadata": {"ironragTraceId": "a" * 32}}
        self.terminal = {"id": "a", "type": "assistant", "agent": "agent",
                         "model": {"providerID": "openai", "id": "gpt-6-luna"},
                         "finish": "stop", "time": {"created": 2, "completed": 3},
                         "content": [{"type": "reasoning", "text": "draft"},
                                     {"type": "text", "text": "3, 4"}]}
        self.idle = {"id": "i", "type": "idle", "outcome": "succeeded", "time": {"created": 4}}
        self.tool = {"id": "t", "type": "assistant", "finish": "tool-calls",
                     "time": {"created": 1},
                     "content": [{"type": "tool", "name": "configured_search_documents",
                                  "state": {"status": "completed"},
                                  "time": {"ran": 1, "completed": 2}}]}

    def test_terminal_and_rejections(self):
        messages = [self.user, self.tool, self.terminal, self.idle]
        result = profile.extract_native_agent_terminal(messages, "question", ("configured",), ("configured",))
        self.assertEqual(result.answer_text, "3, 4")
        self.assertEqual(result.trace_id, "a" * 32)
        self.assertFalse(profile.contains_all_terms(result.answer_text, ["3", "4", "7"]))
        for rows, question in [
            (messages, "other"),
            ([self.user, {**self.terminal, "finish": "tool-calls"}, self.idle], "question"),
            ([self.user, self.terminal], "question"),
            ([self.user, {**self.terminal, "model": {"id": "other", "providerID": "openai"}}, self.idle], "question"),
            ([{**self.user, "metadata": {}}, self.terminal, self.idle], "question"),
            ([self.user, {**self.terminal, "content": [{"type": "tool", "text": "answer"}]}, self.idle], "question"),
        ]:
            with self.subTest(rows=rows, question=question), self.assertRaises(RuntimeError):
                profile.extract_native_agent_terminal(rows, question, ("configured",), ("configured",))

    def code_mode(self, calls, *, ran=1, completed=2, status="completed", name="execute"):
        return {"id": "c", "type": "assistant", "finish": "tool-calls",
                "time": {"created": 1},
                "content": [{"type": "tool", "name": name,
                             "state": {"status": status, "metadata": {"toolCalls": calls}},
                             "time": {"ran": ran, "completed": completed}}]}

    def test_code_mode_completed_call_counts_once(self):
        completed = {"tool": "configured.search_documents", "status": "completed", "input": {}}
        messages = [self.user, self.code_mode([completed]), self.terminal, self.idle]
        result = profile.extract_native_agent_terminal(
            messages, "question", ("configured",), ("configured",))
        self.assertEqual(result.tool_windows, ((1, 2),))
        for rows in (
            [self.user, self.code_mode([{**completed, "status": "error"}]), self.terminal, self.idle],
            [self.user, self.code_mode([{**completed, "tool": "other.search_documents"}]), self.terminal, self.idle],
            [self.user, self.code_mode([{**completed, "tool": "configured_search_documents"}]), self.terminal, self.idle],
            [self.user, self.code_mode([{**completed, "tool": "configured."}]), self.terminal, self.idle],
            [self.user, self.code_mode([completed, completed]), self.terminal, self.idle],
            [self.user, self.code_mode([]), self.terminal, self.idle],
            [self.user, self.code_mode([completed], status="running"), self.terminal, self.idle],
            [self.user, self.code_mode([completed], name="search"), self.terminal, self.idle],
            [self.user, self.code_mode([completed], ran=0), self.terminal, self.idle],
            [self.user, self.code_mode([completed], completed=3), self.terminal, self.idle],
            [self.user, {"id": "c", "type": "assistant", "finish": "tool-calls",
                         "time": {"created": 1},
                         "content": [{"type": "tool", "name": "execute",
                                      "state": {"status": "completed"},
                                      "time": {"ran": 1, "completed": 2}}]},
             self.terminal, self.idle],
            [self.user, {"id": "c", "type": "assistant", "finish": "tool-calls",
                         "time": {"created": 1},
                         "content": [{"type": "text", "text": "configured.search_documents completed"}]},
             self.terminal, self.idle],
        ):
            with self.subTest(rows=rows), self.assertRaisesRegex(RuntimeError, "invocation missing"):
                profile.extract_native_agent_terminal(
                    rows, "question", ("configured",), ("configured",))

    def test_release_identity_requires_all_fields(self):
        release = {"service": "ironrag-api", "version": "rc1", "environment": "prod", "deploymentId": "id"}
        session = SimpleNamespace(request_json=lambda *args: SimpleNamespace(status_code=200, payload=release))
        self.assertEqual(profile.read_release_identity(session), release)
        for key in release:
            missing = {**release, key: None}
            session = SimpleNamespace(request_json=lambda *args: SimpleNamespace(status_code=200, payload=missing))
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                profile.read_release_identity(session)

    def test_pagination_end_and_duplicate(self):
        page = {"data": [self.user], "cursor": {"next": "opaque+cursor"}}
        end = {"data": [], "cursor": {"next": None}}
        def result(payload):
            return SimpleNamespace(returncode=0, stdout=json.dumps(payload))
        with patch.object(profile.subprocess, "run", side_effect=[result(page), result(end)]) as run:
            self.assertEqual(profile.read_native_agent_messages("ses_123"), [self.user])
            self.assertTrue(run.call_args_list[0].args[0][-1].endswith("?order=asc"))
            self.assertTrue(run.call_args_list[1].args[0][-1].endswith("?cursor=opaque%2Bcursor"))
        with patch.object(profile.subprocess, "run", side_effect=[result(page), result(page)]):
            with self.assertRaisesRegex(RuntimeError, "duplicate"):
                profile.read_native_agent_messages("ses_123")
        repeated = {"data": [{**self.user, "id": "different"}], "cursor": {"next": "opaque+cursor"}}
        with patch.object(profile.subprocess, "run", side_effect=[result(page), result(repeated)]):
            with self.assertRaisesRegex(RuntimeError, "repeated pagination cursor"):
                profile.read_native_agent_messages("ses_123")

    def test_probe_gate_captures_native_and_checks_trace_and_facts(self):
        messages = [self.user, self.tool, self.terminal, self.idle]
        release = {"service": "ironrag-api", "version": "rc1", "environment": "prod", "deploymentId": "deployment"}
        span = {"service": "ironrag-api", "name": "http_request",
                "serviceVersion": "rc1", "deploymentEnvironment": "prod", "deploymentId": "deployment",
                "httpMethod": "POST", "httpRoute": "/v1/mcp", "httpStatus": 200, "requestId": "request",
                "startTimeUnixNano": 1_100_000, "endTimeUnixNano": 1_900_000, "error": False}
        trace = {"traceId": "a" * 32, "spans": [span]}
        args = SimpleNamespace(external_agent_session="ses_123", assistant_require_all="3,4,7",
                               assistant_forbid_any="8", expected_search_top_label=None)
        summaries = SimpleNamespace(**{name: None for name in (
            "entity_search_summary", "document_search_summary", "document_read_summary",
            "graph_quality", "relation_list_summary", "community_summary", "assistant_summaries",
            "runtime_execution_summary", "runtime_trace_summary", "legacy_runtime_execution_error",
            "grounded_answer_summary")})
        execution = SimpleNamespace(summaries=summaries, samples=None,
                                    identity=SimpleNamespace(question="question", base_url="https://graph.example"))

        def result(payload, returncode=0):
            return SimpleNamespace(returncode=returncode, stdout=json.dumps(payload))

        def run_case(rows, trace_payload, code=0):
            page = {"data": rows, "cursor": {"next": None}}
            with patch.object(profile.subprocess, "run", side_effect=[result(page), result(trace_payload, code)]) as run, \
                 patch.object(profile, "native_ironrag_server", return_value=(("configured",), ("configured", "other"))), \
                 patch.object(profile, "_tool_samples", return_value=[]), \
                 patch.object(profile, "_gate_thresholds", return_value=None), \
                 patch.object(profile, "_build_graph_gate_checks", return_value=[]), \
                 patch.object(profile, "_build_document_gate_checks", return_value=[]), \
                 patch.object(profile, "_build_assistant_gate_checks", return_value=[]), \
                 patch.object(profile, "_build_runtime_gate_checks", return_value=[]), \
                 patch.object(profile, "_build_grounded_answer_gate_checks", return_value=[]), \
                 patch.object(profile, "_build_tool_latency_gate_checks", return_value=[]):
                try:
                    answer = profile.capture_native_agent_terminal("ses_123", "question", "https://graph.example", release)
                except RuntimeError:
                    answer = None
                checks = profile._probe_gate_checks(execution, args, answer)
                return {c.label: c.status for c in checks}, run

        checks, run = run_case(messages, trace)
        self.assertEqual(checks["external_agent.provenance"], "fail")
        self.assertEqual(checks["external_agent.required_terms"], "fail")
        self.assertEqual(run.call_args_list[1].args[0], ["otel-analyze", "trace", "a" * 32, "--json"])
        full = [self.user, self.tool, {**self.terminal, "content": [{"type": "text", "text": "3, 4, 7"}]}, self.idle]
        self.assertEqual(run_case(full, trace)[0]["external_agent.required_terms"], "pass")
        code_mode = self.code_mode([{"tool": "configured.search_documents", "status": "completed"}])
        code_rows = [self.user, code_mode, {**self.terminal, "content": [{"type": "text", "text": "3, 4, 7"}]}, self.idle]
        self.assertEqual(run_case(code_rows, trace)[0]["external_agent.required_terms"], "pass")
        for bad, code in [
            ({**trace, "traceId": "b" * 32}, 0),
            ({**trace, "spans": [{**span, "startTimeUnixNano": 3_900_000, "endTimeUnixNano": 4_000_000}]}, 0),
            ({**trace, "spans": [{**span, "name": "other"}]}, 0),
            ({**trace, "spans": [{**span, "startTimeUnixNano": 3_000_000, "endTimeUnixNano": 3_100_000}]}, 0),
            ({**trace, "spans": [{**span, "error": True}]}, 0),
            ({**trace, "spans": [{**span, "serviceVersion": "rc2"}]}, 0),
            ({**trace, "spans": [{**span, "deploymentId": None}]}, 0),
            ({**trace, "spans": [{**span, "deploymentEnvironment": "other"}]}, 0),
            ({**trace, "spans": [{**span, "httpRoute": "/other"}]}, 0),
            ({**trace, "spans": [{**span, "requestId": ""}]}, 0),
            ({**trace, "spans": [{**span, "endTimeUnixNano": "2900000"}]}, 0),
            (trace, 4),
        ]:
            with self.subTest(trace=bad, code=code):
                self.assertEqual(run_case(full, bad, code)[0]["external_agent.capture"], "fail")
        for bad_user in [{**self.user, "text": "different"}, {**self.user, "metadata": {}}]:
            with self.subTest(user=bad_user):
                checks, calls = run_case([bad_user, self.terminal, self.idle], trace)
                self.assertEqual(checks["external_agent.capture"], "fail")
                self.assertEqual(calls.call_count, 1)
        other_tool = {**self.tool, "content": [{**self.tool["content"][0], "name": "other_search"}]}
        incomplete = {**self.tool, "content": [{**self.tool["content"][0], "state": {"status": "running"}}]}
        for rows in ([self.user, self.terminal, self.idle],
                     [self.user, other_tool, self.terminal, self.idle],
                     [self.user, incomplete, self.terminal, self.idle]):
            self.assertEqual(run_case(rows, trace)[0]["external_agent.capture"], "fail")
        for ran, completed in [(0, 2), (2, 1), (1, 4)]:
            part = {**self.tool["content"][0], "time": {"ran": ran, "completed": completed}}
            rows = [self.user, {**self.tool, "content": [part]}, self.terminal, self.idle]
            self.assertEqual(run_case(rows, trace)[0]["external_agent.capture"], "fail")
        with patch.object(profile.subprocess, "run", return_value=result(
            {"data": [self.user, {**self.terminal, "finish": "tool-calls"}, self.idle],
             "cursor": {"next": None}}
        )), patch.object(profile, "native_ironrag_server", return_value=(("configured",), ("configured",))), \
             patch.object(profile, "_tool_samples", return_value=[]), \
             patch.object(profile, "_gate_thresholds", return_value=None), \
             patch.object(profile, "_build_graph_gate_checks", return_value=[]), \
             patch.object(profile, "_build_document_gate_checks", return_value=[]), \
             patch.object(profile, "_build_assistant_gate_checks", return_value=[]), \
             patch.object(profile, "_build_runtime_gate_checks", return_value=[]), \
             patch.object(profile, "_build_grounded_answer_gate_checks", return_value=[]), \
             patch.object(profile, "_build_tool_latency_gate_checks", return_value=[]):
            self.assertEqual({c.label: c.status for c in profile._probe_gate_checks(execution, args)}["external_agent.capture"], "fail")

    def test_server_is_resolved_from_session_location(self):
        session = {"data": {"location": {"directory": "/work"}}}
        config = [{"info": {"mcp": {"servers": {
            "arbitrary": {"type": "remote", "url": "https://graph.example/v1/mcp"},
            "other": {"type": "remote", "url": "https://other.example/v1/mcp"}}}}}]
        with patch.object(profile, "native_opencode_get", side_effect=[session, config]) as get:
            self.assertEqual(profile.native_ironrag_server("ses_123", "https://graph.example"),
                             (("arbitrary",), ("arbitrary", "other")))
            self.assertIn("location%5Bdirectory%5D=%2Fwork", get.call_args_list[1].args[0])
        config[0]["info"]["mcp"]["servers"]["arbitrary"]["disabled"] = True
        with patch.object(profile, "native_opencode_get", side_effect=[session, config]):
            with self.assertRaisesRegex(RuntimeError, "server missing"):
                profile.native_ironrag_server("ses_123", "https://graph.example")

    def test_preflight_blocks_unbound_provenance_before_target(self):
        missing = profile.ProbeInputs("password", None, "question")
        inputs = profile.ProbeInputs("password", "token", "question")
        release = {"service": "api", "version": "rc1", "environment": "prod", "deploymentId": "id"}
        args = SimpleNamespace(
            base_url="https://graph.example", external_agent_session="ses_123",
            login="admin", library_id="library",
        )
        answer = profile.NativeAgentTerminal("missing facts", "agent", "a" * 32, 1, 3)
        with patch.object(profile, "parse_args", return_value=args), \
             patch.object(profile, "resolve_probe_inputs", return_value=missing), \
             patch.object(profile, "capture_native_agent_terminal") as capture, \
             patch.object(profile, "read_release_identity", return_value=release), \
             patch.object(profile, "CurlSession") as session:
            self.assertEqual(profile.run_probe([]), 1)
            capture.assert_not_called()
            session.return_value.cleanup.assert_called_once()
        with patch.object(profile, "parse_args", return_value=args), \
             patch.object(profile, "resolve_probe_inputs", return_value=inputs), \
             patch.object(profile, "capture_native_agent_terminal", side_effect=RuntimeError("bad capture")), \
             patch.object(profile, "read_release_identity", return_value=release), \
             patch.object(profile, "read_expected_actor", return_value=profile.ExpectedAgentActor("p", "api_token", None)), \
             patch.object(profile, "read_authorized_portal_library", return_value=profile.PortalLibrary("library", "workspace")), \
             patch.object(profile, "CurlSession") as session:
            self.assertEqual(profile.run_probe([]), 1)
            session.return_value.cleanup.assert_called_once()
        with patch.object(profile, "parse_args", return_value=args), \
             patch.object(profile, "resolve_probe_inputs", return_value=inputs), \
             patch.object(profile, "capture_native_agent_terminal", return_value=answer) as capture, \
             patch.object(profile, "read_release_identity", return_value=release), \
             patch.object(profile, "read_expected_actor", return_value=profile.ExpectedAgentActor("p", "api_token", None)), \
             patch.object(profile, "read_authorized_portal_library", return_value=profile.PortalLibrary("library", "workspace")), \
             patch.object(profile, "verify_agent_provenance", side_effect=RuntimeError("unbound provenance")), \
             patch.object(profile, "CurlSession") as session, \
             patch.object(profile, "_run_probe_surfaces") as run:
            self.assertEqual(profile.run_probe([]), 1)
            capture.assert_called_once()
            session.return_value.cleanup.assert_called_once()
            run.assert_not_called()
        args.external_agent_session = None
        with patch.object(profile, "parse_args", return_value=args), \
             patch.object(profile, "resolve_probe_inputs", return_value=inputs), \
             patch.object(profile, "capture_native_agent_terminal") as capture, \
             patch.object(profile, "CurlSession") as session:
            self.assertEqual(profile.run_probe([]), 1)
            capture.assert_not_called()
            session.assert_not_called()

    def test_probe_dispatches_after_provenance_and_rechecks_release(self):
        inputs = profile.ProbeInputs("password", "token", "question")
        release = {"service": "api", "version": "rc1", "environment": "prod", "deploymentId": "id"}
        changed = {**release, "version": "rc2"}
        args = SimpleNamespace(
            base_url="https://graph.example", external_agent_session="ses_123",
            login="admin", library_id="library",
        )
        answer = profile.NativeAgentTerminal(
            "3, 4, 7", "agent", "a" * 32, 1, 3, (), ("request",)
        )
        portal_actor = profile.ExpectedAgentActor("portal", "user", "admin")
        actor = profile.ExpectedAgentActor("p", "api_token", None)
        library = profile.PortalLibrary("library", "workspace")
        provenance = profile.AgentProvenance(
            session_id="ses_123", trace_id="a" * 32, request_ids=("request",),
            portal_actor_id="portal", portal_actor_kind="user", portal_role="admin",
            external_actor_id="p", external_actor_kind="api_token", external_role=None,
            library_id="library", release_version="rc1", environment="prod",
            deployment_id=release["deploymentId"],
            tool_names=("search_documents",),
        )
        with patch.object(profile, "parse_args", return_value=args), \
             patch.object(profile, "resolve_probe_inputs", return_value=inputs), \
             patch.object(profile, "capture_native_agent_terminal", return_value=answer), \
             patch.object(profile, "read_release_identity", side_effect=[release, release]), \
             patch.object(profile, "read_expected_actor", side_effect=[portal_actor, actor]) as read_actor, \
             patch.object(profile, "read_authorized_portal_library", side_effect=[library, library]) as read_library, \
             patch.object(profile, "verify_agent_provenance", return_value=provenance), \
             patch.object(profile, "CurlSession") as session, \
             patch.object(profile, "_run_probe_surfaces", return_value="execution") as run, \
             patch.object(profile, "_finish_probe", return_value=0) as finish:
            self.assertEqual(profile.run_probe([]), 0)
            session.return_value.login.assert_called_once_with("admin", "password")
            self.assertEqual(
                [call.args[1] for call in read_actor.call_args_list], [None, "token"]
            )
            self.assertEqual(
                [call.args[1] for call in read_library.call_args_list], [None, "token"]
            )
            run.assert_called_once()
            finish.assert_called_once_with("execution", args, answer, provenance)
        with patch.object(profile, "parse_args", return_value=args), \
             patch.object(profile, "resolve_probe_inputs", return_value=inputs), \
             patch.object(profile, "capture_native_agent_terminal", return_value=answer), \
             patch.object(profile, "read_release_identity", side_effect=[release, release]), \
             patch.object(profile, "read_expected_actor", side_effect=[portal_actor, actor]), \
             patch.object(profile, "read_authorized_portal_library", side_effect=[
                 library, profile.PortalLibrary("other", "workspace")
             ]), \
             patch.object(profile, "verify_agent_provenance", return_value=provenance), \
             patch.object(profile, "CurlSession"), \
             patch.object(profile, "_run_probe_surfaces") as run:
            self.assertEqual(profile.run_probe([]), 1)
            run.assert_not_called()
        with patch.object(profile, "parse_args", return_value=args), \
             patch.object(profile, "resolve_probe_inputs", return_value=inputs), \
             patch.object(profile, "capture_native_agent_terminal", return_value=answer), \
             patch.object(profile, "read_release_identity", side_effect=[release, changed]), \
             patch.object(profile, "read_expected_actor", side_effect=[portal_actor, actor]), \
             patch.object(profile, "read_authorized_portal_library", side_effect=[library, library]), \
             patch.object(profile, "verify_agent_provenance", return_value=provenance), \
             patch.object(profile, "CurlSession"), \
             patch.object(profile, "_run_probe_surfaces", return_value="execution"), \
             patch.object(profile, "_finish_probe") as finish:
            self.assertEqual(profile.run_probe([]), 1)
            finish.assert_not_called()


class AgentProvenanceTests(unittest.TestCase):
    def setUp(self):
        self.release = {
            "service": "ironrag-api", "version": "rc1",
            "environment": "prod", "deploymentId": "id",
        }
        self.portal = profile.ExpectedAgentActor("portal", "user", "admin")
        self.expected = profile.ExpectedAgentActor("principal", "api_token", None)
        self.library = profile.PortalLibrary("library", "workspace")
        self.terminal = profile.NativeAgentTerminal(
            "answer", "agent", "a" * 32, 1, 3, (), ("request",)
        )
        self.actor = {"id": "principal", "principalKind": "api_token", "status": "active"}

    @staticmethod
    def sample(payload, status=200):
        return profile.CurlSample(status, 0.1, len(json.dumps(payload)), payload)

    def event(self, action, **overrides):
        event = {
            "requestId": "request",
            "actorPrincipalId": "principal",
            "actorPrincipal": dict(self.actor),
            "actionKind": action,
            "resultKind": "succeeded",
            "redactedMessage": None,
            "subjects": [],
        }
        event.update(overrides)
        return event

    def session(self, events=None, *, iam=None, library=None):
        def request_json(method, uri, **kwargs):
            if uri.startswith(profile.AUDIT_EVENTS_ROUTE):
                return self.sample({"items": events or []})
            if uri == "/v1/iam/me":
                return self.sample(iam or {})
            if uri == "/v1/catalog/libraries/library":
                return self.sample(library or {})
            raise AssertionError(uri)
        return SimpleNamespace(request_json=request_json)

    def statuses(self, checks):
        return {check.label: check.status for check in checks}

    def test_provenance_accepts_exact_actor_and_library(self):
        events = [
            self.event(
                profile.MCP_TOOL_CALL_ACTION,
                redactedMessage="MCP tool 'search_documents' call succeeded.",
            ),
            self.event("agent.memory.search", subjects=[{"libraryId": "library"}]),
        ]
        provenance = profile.verify_agent_provenance(
            self.session(events), self.terminal, self.portal, self.expected,
            self.library, self.release, "ses_123",
        )
        self.assertEqual(provenance.tool_names, ("search_documents",))
        self.assertEqual(provenance.library_id, "library")
        self.assertEqual(provenance.portal_actor_id, "portal")
        self.assertEqual(provenance.external_actor_id, "principal")
        self.assertEqual(provenance.rights_equal, "unproven")
        self.assertEqual(provenance.diagnostic_count, 0)
        inputs = SimpleNamespace(
            assistant_require_all=[], assistant_forbid_any=[],
            external_agent_provenance=provenance,
        )
        gate = profile.external_agent_gate_checks(
            replace(self.terminal, answer_text="answer"), inputs
        )
        checks = self.statuses(gate)
        self.assertEqual(checks["external_agent.provenance"], "pass")
        detail = next(check.detail for check in gate if check.label == "external_agent.provenance")
        for fragment in (
            "session=ses_123", f"trace={'a' * 32}", "portal=portal/user/admin",
            "external=principal/api_token/none", "audit_role=absent",
            "rights_equal=unproven", "library=library", "release=rc1@prod",
            f"deploymentId={self.release['deploymentId']}",
        ):
            self.assertIn(fragment, detail)

    def test_audit_role_presence_is_reported_without_comparison(self):
        events = [
            self.event(
                profile.MCP_TOOL_CALL_ACTION,
                actorPrincipal={**self.actor, "role": "admin"},
                redactedMessage="MCP tool 'search_documents' call succeeded.",
            ),
            self.event("agent.memory.search", subjects=[{"libraryId": "library"}]),
        ]
        provenance = profile.verify_agent_provenance(
            self.session(events), self.terminal, self.portal, self.expected,
            self.library, self.release, "ses_123",
        )
        self.assertTrue(provenance.audit_role_present)
        detail = profile._external_agent_provenance_detail(provenance)
        self.assertIn("audit_role=present", detail)
        self.assertIn("rights_equal=unproven", detail)

    def test_provenance_accepts_failed_and_protocol_events_as_diagnostics(self):
        events = [
            self.event(
                profile.MCP_TOOL_CALL_ACTION, resultKind="failed",
                redactedMessage="MCP tool 'search_documents' call failed.",
            ),
            self.event("mcp.initialize"),
            self.event(
                profile.MCP_TOOL_CALL_ACTION,
                redactedMessage="MCP tool 'read_document' call succeeded.",
            ),
            self.event("agent.memory.read", subjects=[{"libraryId": "library"}]),
        ]
        provenance = profile.verify_agent_provenance(
            self.session(events), self.terminal, self.portal, self.expected,
            self.library, self.release, "ses_123",
        )
        self.assertEqual(provenance.tool_names, ("read_document",))
        self.assertEqual(provenance.diagnostic_count, 2)

    def test_provenance_rejects_wrong_actor_scope_and_unknown(self):
        tool = self.event(
            profile.MCP_TOOL_CALL_ACTION,
            redactedMessage="MCP tool 'search_documents' call succeeded.",
        )
        scope = self.event("agent.memory.search", subjects=[{"libraryId": "library"}])
        cases = [
            ("actor id", [self.event(
                profile.MCP_TOOL_CALL_ACTION, actorPrincipalId="other",
                actorPrincipal={**self.actor, "id": "other"},
                redactedMessage="MCP tool 'search_documents' call succeeded.",
            ), scope], "actor does not match"),
            ("actor kind", [self.event(
                profile.MCP_TOOL_CALL_ACTION,
                actorPrincipal={**self.actor, "principalKind": "user"},
                redactedMessage="MCP tool 'search_documents' call succeeded.",
            ), scope], "actor kind does not match"),
            ("actor status", [self.event(
                profile.MCP_TOOL_CALL_ACTION,
                actorPrincipal={**self.actor, "status": "disabled"},
                redactedMessage="MCP tool 'search_documents' call succeeded.",
            ), scope], "not active"),
            ("scope", [tool, self.event(
                "agent.memory.search", subjects=[{"libraryId": "other"}]
            )], "scope does not match"),
            ("init only", [self.event("mcp.initialize")], "no successful tool call"),
            ("failed tool only", [self.event(
                profile.MCP_TOOL_CALL_ACTION, resultKind="failed",
                redactedMessage="MCP tool 'search_documents' call failed.",
            )], "no successful tool call"),
            ("scope only", [scope], "no successful tool call"),
            ("unknown action", [tool, self.event("mcp.other")], "action is unknown"),
            ("no scope", [tool], "no successful scope evidence"),
            ("failed scope", [tool, self.event(
                "agent.memory.search", resultKind="failed",
                subjects=[{"libraryId": "library"}],
            )], "no successful scope evidence"),
            ("unbound subject", [tool, self.event(
                "agent.memory.search", subjects=[{}]
            )], "subject scope missing"),
        ]
        for label, events, message in cases:
            with self.subTest(label=label), self.assertRaisesRegex(RuntimeError, message):
                profile.verify_agent_provenance(
                    self.session(events), self.terminal, self.portal, self.expected,
                    self.library, self.release, "ses_123",
                )

    def test_expected_actor_requires_active_matching_shape(self):
        payload = {
            "principal": {"id": "principal", "principalKind": "user", "status": "active"},
            "user": {"role": "operator"},
            "effectiveGrants": [],
        }
        self.assertEqual(
            profile.read_expected_actor(self.session(iam=payload), None),
            profile.ExpectedAgentActor("principal", "user", "operator"),
        )
        for key, value, message in [
            ("principal", {"id": "p", "principalKind": "user", "status": "disabled"}, "not active"),
            ("user", {"role": ""}, "role missing"),
            ("effectiveGrants", None, "grants unavailable"),
        ]:
            changed = json.loads(json.dumps(payload))
            changed[key] = value
            with self.subTest(key=key), self.assertRaisesRegex(RuntimeError, message):
                profile.read_expected_actor(self.session(iam=changed), None)

    def test_wrong_fact_fails_with_bound_provenance(self):
        provenance = profile.AgentProvenance(
            session_id="ses_123", trace_id="a" * 32, request_ids=("request",),
            portal_actor_id="portal", portal_actor_kind="user", portal_role="admin",
            external_actor_id="principal", external_actor_kind="api_token",
            external_role=None, library_id="library", release_version="rc1",
            environment="prod", deployment_id=self.release["deploymentId"],
            tool_names=("search_documents",),
        )
        inputs = SimpleNamespace(
            assistant_require_all=["3", "4", "7"], assistant_forbid_any=["8"],
            external_agent_provenance=provenance,
        )
        checks = self.statuses(profile.external_agent_gate_checks(
            replace(self.terminal, answer_text="3, 4"), inputs
        ))
        self.assertEqual(checks["external_agent.provenance"], "pass")
        self.assertEqual(checks["external_agent.required_terms"], "fail")


if __name__ == "__main__":
    unittest.main()
