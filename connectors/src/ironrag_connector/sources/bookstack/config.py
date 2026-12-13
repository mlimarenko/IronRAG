"""BookStack-specific settings on top of the framework's base.

Adds vendor credentials, export format, retry/rate-limit knobs, and the
BookStack webhook-signing secrets. Inherits IronRAG creds, sync loop
tuning, server bind, state path, pidfile, and admin bearer from
``BaseConnectorSettings``.

Guest polling is an explicit, separate mode. It reads only the public HTML
surfaces BookStack serves to a logged-out visitor and therefore carries no API
token. It is never selected because an authenticated call failed.
"""

from __future__ import annotations

from typing import Literal

from pydantic import Field, model_validator

from ironrag_connector import BaseConnectorSettings
from ironrag_connector.config import RunMode

ExportFormat = Literal["markdown", "html", "plaintext", "pdf"]


class BookStackSettings(BaseConnectorSettings):
    # --- BookStack API ---
    bookstack_base_url: str
    # Required for the authenticated REST mode. Guest polling must leave both
    # unset: a guest request carries no upstream authorization at all.
    bookstack_token_id: str | None = None
    bookstack_token_secret: str | None = None

    bookstack_page_format: ExportFormat = "markdown"
    bookstack_retry_max: int = 5
    bookstack_retry_backoff_seconds: float = 1.5
    bookstack_retry_max_sleep_seconds: float = 30.0
    bookstack_shelf_cache_ttl_seconds: int = Field(900, ge=10)
    bookstack_min_request_interval_seconds: float = Field(default=0.7, ge=0.0)

    # --- Mode ---
    bookstack_guest_polling: bool = False
    """Poll only content BookStack serves anonymously.

    Enabled explicitly by the operator. It cannot be triggered by a refused
    API token, and incompatible settings (API credentials, webhooks, a
    non-HTML guest format or a non-poll run mode) fail startup instead of
    silently widening or narrowing source scope.
    """

    # --- BookStack webhook signing ---
    # Either or both: HMAC-SHA256 (X-BookStack-Signature) and a fixed
    # bearer. At least one is required for the /webhook/bookstack route
    # to be considered safe to mount.
    bookstack_webhook_secret: str | None = None
    bookstack_webhook_bearer: str | None = None

    @model_validator(mode="after")
    def _validate_guest_mode(self) -> BookStackSettings:
        token_id = (self.bookstack_token_id or "").strip()
        token_secret = (self.bookstack_token_secret or "").strip()

        if self.bookstack_guest_polling:
            if token_id or token_secret:
                raise ValueError(
                    "BOOKSTACK_GUEST_POLLING=true must not set BOOKSTACK_TOKEN_ID or "
                    "BOOKSTACK_TOKEN_SECRET: guest requests carry no API token"
                )
            if self.bookstack_page_format != "html":
                raise ValueError(
                    "BOOKSTACK_GUEST_POLLING=true supports BOOKSTACK_PAGE_FORMAT=html only: "
                    "guest mode materializes the public page-content HTML"
                )
            if self.run_mode is not RunMode.POLL:
                raise ValueError(
                    "BOOKSTACK_GUEST_POLLING=true requires RUN_MODE=poll: public content has "
                    "no complete lifecycle webhook"
                )
            if self.bookstack_webhook_secret or self.bookstack_webhook_bearer:
                raise ValueError(
                    "BOOKSTACK_GUEST_POLLING=true must not configure webhook signing secrets"
                )
        elif not token_id or not token_secret:
            raise ValueError(
                "BOOKSTACK_TOKEN_ID and BOOKSTACK_TOKEN_SECRET are required unless "
                "BOOKSTACK_GUEST_POLLING=true"
            )
        return self
