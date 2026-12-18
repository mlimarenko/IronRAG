"""Shared vendor retry backoff and request pacing with injectable clocks."""

from __future__ import annotations

import asyncio
import time
from collections.abc import Callable
from datetime import UTC
from email.utils import parsedate_to_datetime

import httpx


def backoff_delay(attempt: int, *, backoff_seconds: float, max_sleep_seconds: float) -> float:
    """Exponential backoff for `attempt`, capped."""
    return float(min(backoff_seconds * (2**attempt), max_sleep_seconds))


def retry_delay(
    headers: httpx.Headers,
    attempt: int,
    *,
    backoff_seconds: float,
    max_sleep_seconds: float,
    wall_clock: Callable[[], float] = time.time,
) -> float:
    """How long to wait before retrying, honouring `Retry-After` when present.

    `Retry-After` is either a delay in seconds or an HTTP date. An unparseable
    value falls back to exponential backoff rather than failing the request:
    a malformed header from a vendor must not be able to end a sweep.
    """
    retry_after = headers.get("Retry-After")
    if retry_after:
        stripped = retry_after.strip()
        if stripped.isascii() and stripped.isdigit():
            return min(float(stripped), max_sleep_seconds)
        try:
            target = parsedate_to_datetime(stripped)
            if target.tzinfo is None:
                target = target.replace(tzinfo=UTC)
            delta = max(0.0, target.timestamp() - wall_clock())
            return min(delta, max_sleep_seconds)
        except (TypeError, ValueError, OverflowError):
            pass
    return backoff_delay(
        attempt, backoff_seconds=backoff_seconds, max_sleep_seconds=max_sleep_seconds
    )


class RequestThrottle:
    """Space request starts without serialising the HTTP exchanges."""

    def __init__(
        self,
        min_interval_seconds: float,
        *,
        monotonic: Callable[[], float] = time.monotonic,
        sleep: Callable[[float], object] = asyncio.sleep,
    ) -> None:
        self._min_interval = min_interval_seconds
        self._monotonic = monotonic
        self._sleep = sleep
        self._lock = asyncio.Lock()
        self._last_request_at: float | None = None
        self._cooldown_until: float | None = None

    def retry_after_response(
        self,
        response: httpx.Response,
        attempt: int,
        *,
        retry_max: int,
        backoff_seconds: float,
        max_sleep_seconds: float,
    ) -> float | None:
        """Return the delay for a retryable response, or None to stop retrying."""
        limited = response.status_code == 429
        if attempt >= retry_max and not limited:
            return None
        delay = retry_delay(
            response.headers,
            attempt,
            backoff_seconds=backoff_seconds,
            max_sleep_seconds=max_sleep_seconds,
        )
        # A final 429 still pauses other callers on this client.
        if limited:
            self.penalize(delay)
        return delay if attempt < retry_max else None

    def penalize(self, delay_seconds: float) -> None:
        if delay_seconds <= 0:
            return
        deadline = self._monotonic() + delay_seconds
        if self._cooldown_until is None or deadline > self._cooldown_until:
            self._cooldown_until = deadline

    async def __aenter__(self) -> RequestThrottle:
        await self._lock.acquire()
        try:
            # Another response can extend the cooldown while this caller waits.
            while True:
                now = self._monotonic()
                deadline = now
                if self._min_interval > 0 and self._last_request_at is not None:
                    deadline = max(deadline, self._last_request_at + self._min_interval)
                if self._cooldown_until is not None:
                    deadline = max(deadline, self._cooldown_until)
                if deadline <= now:
                    break
                await self._sleep(deadline - now)  # type: ignore[misc]
            self._last_request_at = self._monotonic()
        finally:
            self._lock.release()
        return self

    async def __aexit__(self, *_exc: object) -> None:
        """No-op: ``__aenter__`` released the start slot before the exchange."""
        return None
