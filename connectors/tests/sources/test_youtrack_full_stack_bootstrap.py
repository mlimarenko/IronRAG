import asyncio
import os
import subprocess
from copy import deepcopy
from pathlib import Path
from secrets import token_hex
from types import SimpleNamespace
from typing import Any

import bootstrap_full_stack
import pytest
from bootstrap_full_stack import Config, _has_exact_runtime_scope
from prepare_connector_runtime import (
    PrepareError,
    RuntimeContract,
    _host_environment,
    _parse_dotenv,
    _routing_yaml,
    _validate_runtime_token,
)
from test_youtrack_full_stack_lifecycle import FullStackClient

LIBRARY_ID = "00000000-0000-0000-0000-000000000123"
WORKSPACE_ID = "00000000-0000-0000-0000-000000000456"


def test_compose_bootstrap_generates_a_complete_admin(tmp_path: Path) -> None:
    env_file = tmp_path / "ironrag.env"
    script = Path(bootstrap_full_stack.__file__).with_name("bootstrap_ironrag.cjs")
    subprocess.run(
        ["node", str(script)],
        env={
            "PATH": os.environ["PATH"],
            "IRONRAG_E2E_ENV_FILE": str(env_file),
            "IRONRAG_E2E_VERSION": "v1.2.3",
        },
        check=True,
        timeout=10,
    )
    values = _parse_dotenv(env_file.read_text())
    assert env_file.stat().st_mode & 0o777 == 0o600
    for field in ("LOGIN", "EMAIL", "PASSWORD"):
        assert values.get(f"IRONRAG_UI_BOOTSTRAP_ADMIN_{field}")
    assert "IRONRAG_UI_BOOTSTRAP_ADMIN_API_TOKEN" not in values
    assert "IRONRAG_E2E_TOKEN" not in values


@pytest.mark.parametrize("value", ["irt_" + "a" * 32, "inrg_" + "a" * 31, "inrg_" + "g" * 32])
def test_rejects_invalid_runtime_token(value: str) -> None:
    with pytest.raises(PrepareError, match="token contract"):
        _validate_runtime_token(value)


def _identity() -> dict[str, Any]:
    return {
        "principal": {"principalKind": "api_token"},
        "user": None,
        "workspaceMemberships": [],
        "effectiveGrants": [
            {
                "resourceKind": "library",
                "resourceId": LIBRARY_ID,
                "permissionKind": "library_read",
            },
            {
                "resourceKind": "library",
                "resourceId": LIBRARY_ID,
                "permissionKind": "library_write",
            },
        ],
    }


def test_exact_runtime_scope_accepts_only_required_library_grants() -> None:
    assert _has_exact_runtime_scope(_identity(), LIBRARY_ID)


@pytest.mark.parametrize(
    "extra_grant",
    [
        {
            "resourceKind": "library",
            "resourceId": LIBRARY_ID,
            "permissionKind": "library_admin",
        },
        {
            "resourceKind": "library",
            "resourceId": "00000000-0000-0000-0000-000000000999",
            "permissionKind": "library_read",
        },
        {
            "resourceKind": "system",
            "resourceId": "00000000-0000-0000-0000-000000000000",
            "permissionKind": "system_admin",
        },
    ],
)
def test_exact_runtime_scope_rejects_any_extra_grant(extra_grant: dict[str, str]) -> None:
    identity = _identity()
    identity["effectiveGrants"].append(extra_grant)

    assert not _has_exact_runtime_scope(identity, LIBRARY_ID)


def test_exact_runtime_scope_rejects_duplicate_grant() -> None:
    identity = _identity()
    identity["effectiveGrants"].append(deepcopy(identity["effectiveGrants"][0]))

    assert not _has_exact_runtime_scope(identity, LIBRARY_ID)


@pytest.mark.parametrize(
    ("field", "value"),
    [
        ("principal", {"principalKind": "user"}),
        ("user", {"id": "00000000-0000-0000-0000-000000000456"}),
        ("workspaceMemberships", [{"workspaceId": "00000000-0000-0000-0000-000000000789"}]),
    ],
)
def test_exact_runtime_scope_rejects_non_token_identity_context(field: str, value: object) -> None:
    identity = _identity()
    identity[field] = value

    assert not _has_exact_runtime_scope(identity, LIBRARY_ID)


def test_bootstrap_runtime_contains_slugs_for_routing_and_ids_for_scope_assertions(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    runtime_token = f"inrg_{token_hex(16)}"
    config = Config(
        base_url="http://127.0.0.1:18080",
        admin_login="fixture-admin",
        admin_email="fixture@example.test",
        admin_password="synthetic-password",
        mock_provider_url="http://mock-provider:8080/v1",
        mock_provider_api_key=None,
        workspace_slug="default",
        library_slug="youtrack-e2e",
        runtime_file=tmp_path / "runtime.json",
        ready_timeout_seconds=1,
        request_timeout_seconds=1,
    )
    captured: dict[str, str] = {}

    monkeypatch.setattr(bootstrap_full_stack, "_read_existing_runtime", lambda _: {})
    monkeypatch.setattr(bootstrap_full_stack, "_wait_for_bootstrap_status", lambda *_: {})
    monkeypatch.setattr(bootstrap_full_stack, "_authenticate_admin", lambda *_: None)
    monkeypatch.setattr(bootstrap_full_stack, "_get_workspace", lambda *_: {"id": WORKSPACE_ID})
    monkeypatch.setattr(
        bootstrap_full_stack,
        "_get_or_create_library",
        lambda *_: {"id": LIBRARY_ID},
    )
    monkeypatch.setattr(
        bootstrap_full_stack,
        "_get_or_create_account",
        lambda *_: {"id": "00000000-0000-0000-0000-000000000789"},
    )
    monkeypatch.setattr(
        bootstrap_full_stack.IronRagClient,
        "request",
        lambda _, method, path, *args: (
            [{"id": "provider-id", "providerKind": "ollama"}]
            if path == "/v1/ai/providers"
            else [
                {"modelName": name}
                for name in (bootstrap_full_stack.CHAT_MODEL, bootstrap_full_stack.EMBEDDING_MODEL)
            ]
        ),
    )
    monkeypatch.setattr(bootstrap_full_stack, "_fixture_models", lambda *_: {})
    monkeypatch.setattr(bootstrap_full_stack, "_ensure_bindings", lambda *_: None)
    monkeypatch.setattr(bootstrap_full_stack, "_verify_ingestion_ready", lambda *_: None)
    monkeypatch.setattr(
        bootstrap_full_stack,
        "_runtime_token_is_reusable",
        lambda values, *_: (
            values.get("IRONRAG_API_TOKEN")
            if values.get("IRONRAG_WORKSPACE_SLUG") == "default"
            and values.get("IRONRAG_LIBRARY_SLUG") == "youtrack-e2e"
            else None
        ),
    )
    monkeypatch.setattr(
        bootstrap_full_stack,
        "_mint_runtime_token",
        lambda *_: runtime_token,
    )
    monkeypatch.setattr(
        bootstrap_full_stack,
        "_atomic_write_runtime",
        lambda _, values: captured.update(values),
    )

    bootstrap_full_stack.bootstrap(config)

    assert captured == {
        "IRONRAG_BASE_URL": config.base_url,
        "IRONRAG_API_TOKEN": runtime_token,
        "IRONRAG_WORKSPACE_SLUG": "default",
        "IRONRAG_LIBRARY_SLUG": "youtrack-e2e",
        "IRONRAG_WORKSPACE_ID": WORKSPACE_ID,
        "IRONRAG_LIBRARY_ID": LIBRARY_ID,
    }


def test_host_environment_supplies_runtime_token_to_lifecycle_client(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    token = f"inrg_{token_hex(16)}"
    runtime = RuntimeContract(
        base_url="http://127.0.0.1:18080",
        api_token=token,
        workspace_slug="default",
        library_slug="youtrack-e2e",
        workspace_id=WORKSPACE_ID,
        library_id=LIBRARY_ID,
    )
    config = SimpleNamespace(
        ironrag=runtime,
        youtrack_host_url="http://127.0.0.1:18081",
        youtrack_token="synthetic",
        connector_port=18082,
        connector_container="fixture",
        connector_env_file=Path("/fixture/connector.env"),
        routing_file=Path("/fixture/routing.yaml"),
    )
    for key, value in _host_environment(config, "connector-secret").items():
        monkeypatch.setenv(key, value)
    client = FullStackClient()
    try:
        assert client._ironrag.headers["authorization"] == f"Bearer {token}"
    finally:
        asyncio.run(client.close())


def test_generated_routing_uses_friendly_catalog_ref_only() -> None:
    runtime = RuntimeContract(
        base_url="http://127.0.0.1:18080",
        api_token=f"inrg_{token_hex(16)}",
        workspace_slug="default",
        library_slug="youtrack-e2e",
        workspace_id=WORKSPACE_ID,
        library_id=LIBRARY_ID,
    )

    routing = _routing_yaml(runtime).decode()

    assert "library: 'default/youtrack-e2e'" in routing
    assert "workspace:" not in routing
    assert WORKSPACE_ID not in routing
    assert LIBRARY_ID not in routing


def test_library_lookup_consumes_all_server_pages() -> None:
    class Client:
        def request(self, method: str, path: str) -> dict[str, Any]:
            assert method == "GET"
            offset = int(path.split("offset=")[1].split("&")[0])
            return {"items": [{"id": str(offset)}], "totalCount": 2}

    assert bootstrap_full_stack._list_libraries(Client(), WORKSPACE_ID) == [
        {"id": "0"},
        {"id": "1"},
    ]
