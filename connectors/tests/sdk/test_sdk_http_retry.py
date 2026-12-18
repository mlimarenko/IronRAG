"""Retry backoff and the request throttle, on a clock the test controls."""

from __future__ import annotations

import asyncio
from uuid import uuid4

import httpx
import pytest

from ironrag_connector.config import BaseConnectorSettings
from ironrag_connector.http_retry import RequestThrottle, backoff_delay, retry_delay
from ironrag_connector.ironrag import IronRagClient, IronRagProblemError
from ironrag_connector.sources.bookstack.bookstack import BookStackClient
from ironrag_connector.sources.bookstack.config import BookStackSettings
from ironrag_connector.sources.confluence.config import ConfluenceSettings
from ironrag_connector.sources.confluence.confluence import ConfluenceClient
from ironrag_connector.sources.youtrack.config import YouTrackSettings
from ironrag_connector.sources.youtrack.youtrack import YouTrackClient


def test_backoff_doubles_and_is_capped() -> None:
    delays = [
        backoff_delay(attempt, backoff_seconds=1.0, max_sleep_seconds=8.0) for attempt in range(6)
    ]
    assert delays == [1.0, 2.0, 4.0, 8.0, 8.0, 8.0]


def test_retry_after_seconds_wins_over_backoff() -> None:
    headers = httpx.Headers({"Retry-After": "3"})
    assert retry_delay(headers, 5, backoff_seconds=1.0, max_sleep_seconds=60.0) == 3.0


def test_retry_after_is_capped_like_backoff() -> None:
    headers = httpx.Headers({"Retry-After": "3600"})
    assert retry_delay(headers, 0, backoff_seconds=1.0, max_sleep_seconds=30.0) == 30.0


def test_retry_after_http_date_is_measured_against_the_injected_clock() -> None:
    headers = httpx.Headers({"Retry-After": "Wed, 21 Oct 2026 07:28:10 GMT"})
    target = 1792567690.0  # the same instant, as a POSIX timestamp
    delay = retry_delay(
        headers,
        0,
        backoff_seconds=1.0,
        max_sleep_seconds=600.0,
        wall_clock=lambda: target - 42.0,
    )
    assert delay == pytest.approx(42.0)


def test_a_date_already_past_does_not_go_negative() -> None:
    headers = httpx.Headers({"Retry-After": "Wed, 21 Oct 2026 07:28:10 GMT"})
    delay = retry_delay(
        headers,
        0,
        backoff_seconds=1.0,
        max_sleep_seconds=600.0,
        wall_clock=lambda: 1792567690.0 + 5.0,
    )
    assert delay == 0.0


@pytest.mark.parametrize("value", [b"soon-ish", b"\xb2"])
def test_unparseable_retry_after_falls_back_to_backoff(value: bytes) -> None:
    headers = httpx.Headers({b"Retry-After": value})
    assert retry_delay(headers, 2, backoff_seconds=1.0, max_sleep_seconds=60.0) == 4.0


class FakeClock:
    """A monotonic clock that only moves when a sleep is awaited."""

    def __init__(self) -> None:
        self.now = 0.0
        self.slept: list[float] = []

    def monotonic(self) -> float:
        return self.now

    async def sleep(self, seconds: float) -> None:
        self.slept.append(seconds)
        self.now += seconds


async def test_throttle_waits_out_the_remaining_interval() -> None:
    clock = FakeClock()
    throttle = RequestThrottle(2.0, monotonic=clock.monotonic, sleep=clock.sleep)

    async with throttle:
        pass
    clock.now += 0.5
    async with throttle:
        pass

    assert clock.slept == [pytest.approx(1.5)]


async def test_throttle_does_not_sleep_when_the_interval_has_passed() -> None:
    clock = FakeClock()
    throttle = RequestThrottle(1.0, monotonic=clock.monotonic, sleep=clock.sleep)

    async with throttle:
        pass
    clock.now += 10.0
    async with throttle:
        pass

    assert clock.slept == []


async def test_zero_interval_never_sleeps() -> None:
    clock = FakeClock()
    throttle = RequestThrottle(0.0, monotonic=clock.monotonic, sleep=clock.sleep)
    for _ in range(3):
        async with throttle:
            pass
    assert clock.slept == []


async def test_concurrent_callers_get_staggered_start_slots() -> None:
    clock = FakeClock()
    throttle = RequestThrottle(1.0, monotonic=clock.monotonic, sleep=clock.sleep)
    order: list[str] = []

    async def call(name: str) -> None:
        async with throttle:
            order.append(name)

    await asyncio.gather(call("a"), call("b"), call("c"))

    assert sorted(order) == ["a", "b", "c"]
    # The first caller does not wait; the two behind it each wait out the interval.
    assert len(clock.slept) == 2


async def test_throttle_spaces_starts_and_keeps_the_minimum_interval() -> None:
    clock = FakeClock()
    throttle = RequestThrottle(1.0, monotonic=clock.monotonic, sleep=clock.sleep)
    starts: list[float] = []

    async def call() -> None:
        async with throttle:
            starts.append(clock.monotonic())

    await asyncio.gather(call(), call(), call())

    assert starts == [pytest.approx(0.0), pytest.approx(1.0), pytest.approx(2.0)]


async def test_lock_is_not_held_across_the_caller_body() -> None:
    """A second caller enters while the first body is still open.

    On the serialising implementation the second caller blocks on the throttle
    lock until the first body exits, so ``second_inside`` is never set.
    """
    clock = FakeClock()
    throttle = RequestThrottle(1.0, monotonic=clock.monotonic, sleep=clock.sleep)
    first_inside = asyncio.Event()
    release_first = asyncio.Event()
    second_inside = asyncio.Event()

    async def first() -> None:
        async with throttle:
            first_inside.set()
            await release_first.wait()

    async def second() -> None:
        await first_inside.wait()
        async with throttle:
            second_inside.set()

    first_task = asyncio.create_task(first())
    second_task = asyncio.create_task(second())
    try:
        await asyncio.wait_for(second_inside.wait(), timeout=5.0)
    finally:
        release_first.set()
        await asyncio.gather(first_task, second_task, return_exceptions=True)

    assert clock.slept == [pytest.approx(1.0)]


async def test_cancelling_a_caller_waiting_for_its_slot_releases_the_lock() -> None:
    """A cancelled interval wait must not leave the throttle lock held.

    The slot is released in ``__aenter__``'s ``finally``. If cancellation
    skipped that release, every later caller would deadlock.
    """
    clock = FakeClock()
    sleeps = 0
    waiting = asyncio.Event()

    async def blocking_sleep(seconds: float) -> None:
        nonlocal sleeps
        sleeps += 1
        if sleeps == 1:
            waiting.set()
            await asyncio.Event().wait()  # released only by cancellation
        clock.now += seconds

    throttle = RequestThrottle(1.0, monotonic=clock.monotonic, sleep=blocking_sleep)

    async with throttle:
        pass  # first caller takes its slot without waiting

    async def waiter() -> None:
        async with throttle:
            pass

    pending = asyncio.create_task(waiter())
    await waiting.wait()
    pending.cancel()
    with pytest.raises(asyncio.CancelledError):
        await pending

    # The cancelled wait released the lock, so the next caller still gets a slot.
    await asyncio.wait_for(waiter(), timeout=5.0)
    assert sleeps == 2


@pytest.mark.asyncio
async def test_penalty_during_an_interval_wait_moves_the_start_slot() -> None:
    """A sibling's 429 while this caller sleeps must extend its slot."""
    clock = FakeClock()
    throttle: RequestThrottle

    async def sleep_and_penalize(seconds: float) -> None:
        clock.slept.append(seconds)
        if len(clock.slept) == 1:
            clock.now = 0.25
            throttle.penalize(5.0)  # the sibling's Retry-After lands mid-wait
            clock.now = 1.0  # the interval wait itself finishes here
        else:
            clock.now += seconds

    throttle = RequestThrottle(1.0, monotonic=clock.monotonic, sleep=sleep_and_penalize)
    starts: list[float] = []

    async def call() -> None:
        async with throttle:
            starts.append(clock.now)

    await asyncio.gather(call(), call())

    assert starts == [pytest.approx(0.0), pytest.approx(5.25)]
    assert clock.slept == [pytest.approx(1.0), pytest.approx(4.25)]


@pytest.mark.parametrize(
    ("min_interval", "last_start", "now"),
    [
        (0.1, 0.30000000000000004, 0.4),
        (0.025, 0.07500000000000001, 0.1),
    ],
)
async def test_interval_remainder_below_clock_resolution_does_not_stall(
    min_interval: float, last_start: float, now: float
) -> None:
    clock = FakeClock()

    async def sleep(seconds: float) -> None:
        before = clock.now
        clock.now += seconds
        assert clock.now != before, "a sleep that cannot advance the clock is not a wait"

    throttle = RequestThrottle(min_interval, monotonic=clock.monotonic, sleep=sleep)
    clock.now = last_start
    async with throttle:
        pass
    clock.now = now
    async with throttle:
        pass

    assert clock.now == now


@pytest.mark.asyncio
async def test_request_throttle_penalize_delays_subsequent_callers() -> None:
    clock = FakeClock()
    throttle = RequestThrottle(0.0, monotonic=clock.monotonic, sleep=clock.sleep)

    async with throttle:
        pass
    assert clock.now == 0.0

    # One worker receives HTTP 429 with Retry-After: 5s and penalizes the shared gate.
    throttle.penalize(5.0)
    async with throttle:
        pass
    assert clock.now == 5.0

    # Once the cooldown has elapsed, callers proceed without extra delay.
    async with throttle:
        pass
    assert clock.now == 5.0


def _youtrack_with(transport: httpx.MockTransport) -> tuple[YouTrackClient, httpx.AsyncClient]:
    http = httpx.AsyncClient(
        base_url="https://tracker.example.com/youtrack/",
        transport=transport,
    )
    client = YouTrackClient(
        YouTrackSettings(
            youtrack_base_url="https://tracker.example.com/youtrack",
            youtrack_token="token",
            youtrack_retry_max=0,
            youtrack_retry_backoff_seconds=2.0,
            youtrack_min_request_interval_seconds=0.0,
            ironrag_base_url="https://ironrag.example.com",
            ironrag_api_token="token",
            admin_bearer_token="token",
        ),
        client=http,
    )
    return client, http


def _confluence_with(transport: httpx.MockTransport) -> tuple[ConfluenceClient, httpx.AsyncClient]:
    http = httpx.AsyncClient(base_url="https://wiki.example.com", transport=transport)
    client = ConfluenceClient(
        ConfluenceSettings(
            confluence_base_url="https://wiki.example.com",
            confluence_auth_mode="anonymous",
            confluence_retry_max=0,
            confluence_retry_backoff_seconds=2.0,
            confluence_min_request_interval_seconds=0.0,
            ironrag_base_url="http://ironrag.example.com",
            ironrag_api_token="token",
            admin_bearer_token="admin",
        ),
        client=http,
    )
    return client, http


def _bookstack_with(transport: httpx.MockTransport) -> tuple[BookStackClient, httpx.AsyncClient]:
    http = httpx.AsyncClient(base_url="http://wiki.example.com", transport=transport)
    client = BookStackClient(
        BookStackSettings.model_validate(
            {
                "bookstack_base_url": "http://wiki.example.com",
                "bookstack_token_id": "tid",
                "bookstack_token_secret": "tsecret",
                "bookstack_webhook_bearer": "bearer-token",
                "ironrag_base_url": "http://ironrag.example.com",
                "ironrag_api_token": "irtoken",
                "routing_config_path": "/nonexistent/routing.yaml",
                "bookstack_retry_max": 0,
                "bookstack_retry_backoff_seconds": 2.0,
                "bookstack_min_request_interval_seconds": 0.0,
            }
        ),
        client=http,
    )
    return client, http


def _ironrag_with(transport: httpx.MockTransport) -> tuple[IronRagClient, httpx.AsyncClient]:
    http = httpx.AsyncClient(base_url="http://ironrag.example.com", transport=transport)
    client = IronRagClient(
        BaseConnectorSettings(
            ironrag_base_url="http://ironrag.example.com",
            ironrag_api_token="token",
            request_timeout_seconds=60.0,
            ironrag_retry_max=0,
            ironrag_retry_backoff_seconds=2.0,
            ironrag_retry_max_sleep_seconds=5.0,
            operation_poll_interval_seconds=0.05,
            operation_poll_budget_seconds=1.0,
        ),
        client=http,
    )
    return client, http


@pytest.mark.parametrize(
    ("status", "retry_after", "waits"),
    [(429, b"5", [5.0]), (429, b"\xb2", [2.0]), (503, b"5", [])],
)
@pytest.mark.parametrize(
    ("make_client", "path"),
    [
        (_youtrack_with, "/api/issues"),
        (_confluence_with, "/rest/api/content"),
        (_bookstack_with, "/api/pages/1"),
        (_ironrag_with, "/v1/version"),
    ],
)
async def test_only_final_429_pauses_a_neighbouring_request(
    make_client, path: str, status: int, retry_after: bytes, waits: list[float]
) -> None:
    clock = FakeClock()
    calls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        if calls == 1:
            return httpx.Response(status, headers={b"Retry-After": retry_after})
        return httpx.Response(200)

    client, http = make_client(httpx.MockTransport(handler))
    client._throttle = RequestThrottle(0.0, monotonic=clock.monotonic, sleep=clock.sleep)

    assert (await client._request("GET", path)).status_code == status
    assert (await client._request("GET", path)).status_code == 200

    assert clock.slept == waits
    await client.aclose()
    await http.aclose()


async def test_execute_shares_the_cooldown_without_retrying() -> None:
    clock = FakeClock()
    starts: list[tuple[str, float]] = []

    def handle(request: httpx.Request) -> httpx.Response:
        starts.append((request.method, clock.now))
        return httpx.Response(
            429,
            headers={"Retry-After": "5"},
            json={"status": 429, "title": "Limited", "code": "rate_limited"},
        )

    client, http = _ironrag_with(httpx.MockTransport(handle))
    client._throttle = RequestThrottle(0.0, monotonic=clock.monotonic, sleep=clock.sleep)
    async with http:
        await client._request("GET", "/v1/version")
        with pytest.raises(IronRagProblemError):
            await client.execute_ingest_queue_job(uuid4())
        await client._request("GET", "/v1/version")
    assert starts == [("GET", 0.0), ("POST", 5.0), ("GET", 10.0)]
    assert client.rate_limited_responses == 3
