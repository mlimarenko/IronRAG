"""FastAPI factory and process bootstrap.

A connector script typically does::

    from ironrag_connector import build_app
    from my_connector.adapter import MyAdapter
    from my_connector.config import MySettings

    settings = MySettings()  # extends BaseConnectorSettings
    app = build_app(settings, lambda settings, policies: MyAdapter(settings))

``build_app`` passes the adapter the live policy table. A routing reload
updates that table in place.

``GET /health`` is public. ``GET /sync/status``, ``POST /sync/run`` and
``POST /webhook/{name}`` require the admin bearer. Each :class:`WebhookHandler`
can require an additional signature and receives a parsed JSON object.

In webhook-only mode, connectors with dependents share a background cleanup
sweep across deliveries. They do not poll periodically.
"""

import asyncio
import hmac
import json
from collections.abc import AsyncIterator, Awaitable, Callable
from contextlib import AsyncExitStack, asynccontextmanager, suppress
from dataclasses import dataclass
from typing import Any

from fastapi import FastAPI, HTTPException, Request, status
from fastapi.responses import JSONResponse

from .config import BaseConnectorSettings, PolicyDefaults, RunMode
from .ironrag import IronRagClient
from .observability import configure_logging, get_logger, install_uvicorn_access_filter
from .orchestrator import Orchestrator
from .routing import (
    PolicyOverrides,
    Router,
    RoutingReloader,
    load_routing_config,
    require_policy_kinds,
)
from .source import SourceAdapter, dependent_kinds
from .state import StateStore
from .sync import SyncAlreadyRunningError, SyncManager
from .version import connector_version

log = get_logger(__name__)


WebhookCallable = Callable[[dict[str, Any]], Awaitable[Any]]


@dataclass
class WebhookHandler:
    """Adapter-provided hook the framework mounts at /webhook/{name}."""

    name: str
    handler: WebhookCallable
    """Called with the parsed JSON body; return value is JSON-encoded."""

    extra_auth: Callable[[Request, bytes], None] | None = None
    """Optional callback for HMAC verification on top of the bearer."""


AdapterFactory = Callable[[Any, PolicyOverrides], SourceAdapter]
WebhookFactory = Callable[[SourceAdapter, Orchestrator], list[WebhookHandler]]


@dataclass
class ConnectorComponents:
    adapter: SourceAdapter
    ironrag: IronRagClient
    router: Router
    policies: PolicyOverrides
    routing_reloader: RoutingReloader
    state: StateStore
    orchestrator: Orchestrator


def build_components(
    settings: BaseConnectorSettings, adapter_factory: AdapterFactory
) -> ConnectorComponents:
    configure_logging(settings.log_level)
    routing = load_routing_config(settings.routing_config_path)
    router = Router(routing)
    policy_defaults = PolicyDefaults().as_push_policy()
    policies = router.build_policies(policy_defaults)
    adapter = adapter_factory(settings, policies)
    # The adapter is the only holder of the emitted kinds, so the typo gate
    # runs as soon as it exists and before anything is served.
    require_policy_kinds(routing, adapter.kinds)
    ironrag = IronRagClient(settings)
    routing_reloader = RoutingReloader(
        path=settings.routing_config_path,
        router=router,
        policies=policies,
        defaults=policy_defaults,
        kinds=adapter.kinds,
        resolver=ironrag.resolve_library_refs,
    )
    log.info(
        "routing.loaded",
        rules=len(routing.rules),
        has_default=routing.default is not None,
        path=str(settings.routing_config_path),
        policy_overrides=list(routing.policies.keys()),
    )

    state = StateStore.open_writer(settings, adapter.name)
    try:
        orchestrator = Orchestrator(
            adapter=adapter,
            ironrag=ironrag,
            router=router,
            state=state,
            policies=policies,
        )
    except BaseException:
        state.close()
        raise
    return ConnectorComponents(
        adapter,
        ironrag,
        router,
        policies,
        routing_reloader,
        state,
        orchestrator,
    )


def build_app(
    settings: BaseConnectorSettings,
    adapter_factory: AdapterFactory,
    *,
    webhook_factory: WebhookFactory | None = None,
) -> FastAPI:
    """Build the FastAPI app with the shared connector components."""
    components = build_components(settings, adapter_factory)
    try:
        return _build_app(settings, components, webhook_factory)
    except BaseException:
        components.state.close()
        raise


def _create_sync_manager(
    settings: BaseConnectorSettings,
    components: ConnectorComponents,
) -> SyncManager:
    return SyncManager(
        adapter=components.adapter,
        ironrag=components.ironrag,
        orchestrator=components.orchestrator,
        router=components.router,
        state=components.state,
        policies=components.policies,
        concurrency=settings.sync_concurrency,
        interval_seconds=settings.sync_interval_seconds,
        item_timeout_seconds=settings.sync_item_timeout_seconds,
        item_retry_timeout_seconds=settings.sync_item_retry_timeout_seconds,
        reaper_list_timeout_seconds=settings.reaper_list_timeout_seconds,
        target_duration_seconds=settings.sync_target_duration_seconds,
        progress_interval_seconds=settings.sync_progress_interval_seconds,
        routing_reloader=components.routing_reloader,
    )


async def _run_startup_sync(sync_manager: SyncManager) -> None:
    try:
        await sync_manager.run_once(reason="startup")
    except SyncAlreadyRunningError as exc:
        log.info("sync.startup_skipped", reason=str(exc))
    except Exception:
        # run_once already logged the failed startup sweep.
        return


async def _cancel_background_tasks(tasks: tuple[asyncio.Task[None] | None, ...]) -> None:
    for task in tasks:
        if task is not None:
            task.cancel()
    for task in tasks:
        if task is None:
            continue
        with suppress(asyncio.CancelledError):
            await task


def _start_background_tasks(
    settings: BaseConnectorSettings,
    sync_manager: SyncManager,
    cancel_event: asyncio.Event,
    cleanup_requested: asyncio.Event | None,
) -> tuple[asyncio.Task[None] | None, asyncio.Task[None] | None, asyncio.Task[None] | None]:
    cleanup_task = (
        asyncio.create_task(sync_manager.run_on_request(cleanup_requested))
        if cleanup_requested is not None
        else None
    )
    if settings.run_mode is RunMode.WEBHOOK:
        return None, None, cleanup_task
    startup_task = (
        asyncio.create_task(_run_startup_sync(sync_manager))
        if settings.sync_run_on_startup
        else None
    )
    sync_task = asyncio.create_task(sync_manager.run_forever(cancel_event))
    return sync_task, startup_task, cleanup_task


def _register_admin_routes(
    app: FastAPI,
    settings: BaseConnectorSettings,
    adapter_name: str,
    sync_manager: SyncManager,
) -> None:
    @app.get("/health")
    async def health() -> dict[str, str]:
        return {
            "status": "ok",
            "connector": adapter_name,
            "version": connector_version(),
        }

    @app.get("/sync/status")
    async def sync_status(request: Request) -> JSONResponse:
        _require_admin_bearer(settings, request)
        return JSONResponse(status_code=status.HTTP_200_OK, content=sync_manager.status_snapshot())

    @app.post("/sync/run")
    async def trigger_sync(request: Request) -> JSONResponse:
        _require_admin_bearer(settings, request)
        try:
            report = await sync_manager.run_once(reason="manual")
        except SyncAlreadyRunningError as exc:
            raise HTTPException(
                status_code=status.HTTP_409_CONFLICT,
                detail=str(exc),
            ) from exc
        return JSONResponse(status_code=status.HTTP_200_OK, content=report.as_dict())


def _register_webhooks(
    app: FastAPI,
    settings: BaseConnectorSettings,
    components: ConnectorComponents,
    webhook_factory: WebhookFactory | None,
    cleanup_requested: asyncio.Event | None,
    mounted_webhooks: list[str],
) -> None:
    if webhook_factory is None:
        return
    resolved_handlers = list(webhook_factory(components.adapter, components.orchestrator))
    if settings.run_mode is RunMode.POLL:
        if resolved_handlers:
            log.info(
                "connector.webhook_handlers_ignored",
                reason="run_mode=poll",
                handler_names=[h.name for h in resolved_handlers],
            )
        return
    for handler in resolved_handlers:
        _mount_webhook(app, settings, handler, components.routing_reloader, cleanup_requested)
        mounted_webhooks.append(handler.name)


def _build_app(
    settings: BaseConnectorSettings,
    components: ConnectorComponents,
    webhook_factory: WebhookFactory | None,
) -> FastAPI:
    adapter = components.adapter
    ironrag = components.ironrag
    router = components.router
    state = components.state
    sync_manager = _create_sync_manager(settings, components)

    mounted_webhooks: list[str] = []
    cleanup_requested = (
        asyncio.Event()
        if settings.run_mode is RunMode.WEBHOOK and dependent_kinds(adapter)
        else None
    )

    @asynccontextmanager
    async def lifespan(_: FastAPI) -> AsyncIterator[None]:
        async with AsyncExitStack() as resources:
            resources.callback(state.close)
            resources.push_async_callback(adapter.close)
            resources.push_async_callback(ironrag.aclose)

            await router.initialize(ironrag.resolve_library_refs)
            log.info(
                "routing.resolved",
                library_refs=sorted(router.target_library_refs()),
                libraries=len(router.target_libraries()),
            )

            cancel_event = asyncio.Event()
            sync_task, startup_task, cleanup_task = _start_background_tasks(
                settings,
                sync_manager,
                cancel_event,
                cleanup_requested,
            )

            install_uvicorn_access_filter()
            log.info(
                "connector.lifespan.up",
                run_mode=settings.run_mode.value,
                sync_active=sync_task is not None,
                dependent_cleanup_active=cleanup_task is not None,
                webhook_mounted=bool(mounted_webhooks),
            )

            try:
                yield
            finally:
                cancel_event.set()
                await _cancel_background_tasks((sync_task, startup_task, cleanup_task))

    app = FastAPI(
        title=f"IronRAG connector — {adapter.name}",
        version="0.1.0",
        lifespan=lifespan,
    )
    _register_admin_routes(app, settings, adapter.name, sync_manager)
    _register_webhooks(
        app,
        settings,
        components,
        webhook_factory,
        cleanup_requested,
        mounted_webhooks,
    )
    return app


def _mount_webhook(
    app: FastAPI,
    settings: BaseConnectorSettings,
    handler: WebhookHandler,
    routing_reloader: RoutingReloader,
    cleanup_requested: asyncio.Event | None = None,
) -> None:
    name = handler.name

    async def _webhook(request: Request) -> JSONResponse:
        _require_admin_bearer(settings, request)
        body = await request.body()
        if handler.extra_auth is not None:
            handler.extra_auth(request, body)
        await routing_reloader.reload_if_changed()
        try:
            payload = json.loads(body.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise HTTPException(
                status_code=status.HTTP_400_BAD_REQUEST,
                detail=f"invalid JSON payload: {exc}",
            ) from exc
        if not isinstance(payload, dict):
            raise HTTPException(
                status_code=status.HTTP_400_BAD_REQUEST,
                detail="invalid JSON payload: expected an object",
            )
        try:
            result = await handler.handler(payload)
        finally:
            # Even a failed primary can have settled/released real dependents.
            # Queue cleanup, but never await a full sweep in the delivery path.
            if cleanup_requested is not None:
                cleanup_requested.set()
        return JSONResponse(
            status_code=status.HTTP_202_ACCEPTED,
            content={"webhook": name, "result": result},
        )

    app.post(f"/webhook/{name}")(_webhook)


def _require_admin_bearer(settings: BaseConnectorSettings, request: Request) -> None:
    expected = settings.admin_bearer_token
    if not expected:
        raise HTTPException(
            status_code=status.HTTP_403_FORBIDDEN,
            detail=(
                "connector misconfigured: ADMIN_BEARER_TOKEN is required to "
                "authorise admin endpoints"
            ),
        )
    auth = request.headers.get("authorization") or ""
    if not hmac.compare_digest(auth.encode("utf-8"), f"Bearer {expected}".encode()):
        raise HTTPException(
            status_code=status.HTTP_401_UNAUTHORIZED,
            detail="invalid bearer token",
        )
