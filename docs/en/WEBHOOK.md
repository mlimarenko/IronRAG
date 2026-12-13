# Outbound webhooks

IronRAG sends a signed HTTP POST when it publishes a revision or deletes a
document. To import events from another system, use a
[connector](../../connectors/README.md) or the [document API](./PIPELINE.md).

## Create a subscription

You need `workspace_admin` in the workspace. This example subscribes to all
its libraries (`libraryId: null`):

```http
POST /v1/webhooks/workspaces/{workspaceId}/subscriptions
Content-Type: application/json

{
  "libraryId": null,
  "displayName": "Search index",
  "targetUrl": "https://hooks.example.com/ironrag-events",
  "secret": "<signing key from protected storage>",
  "eventTypes": ["revision.ready", "document.deleted"]
}
```

Use a library UUID for a single library. Supply an HMAC-SHA256 key of at
least 32 bytes and 1 to 8 distinct supported event names. `customHeaders`
accepts up to 32 string headers. Transport, signature and tracing headers
are reserved. IronRAG [encrypts the key and header values](./CREDENTIAL-ENCRYPTION.md).

New subscriptions are active. A workspace can have 100 active subscriptions
and 1000 total. Inactive subscriptions are not automatically deleted.

| Action | Request |
| --- | --- |
| List subscriptions | `GET /v1/webhooks/workspaces/{workspaceId}/subscriptions` |
| Read settings | `GET /v1/webhooks/subscriptions/{subscriptionId}` |
| Update or pause (`active: false`) | `PATCH /v1/webhooks/subscriptions/{subscriptionId}` |
| Inspect attempts | `GET /v1/webhooks/subscriptions/{subscriptionId}/attempts` |
| Delete | `DELETE /v1/webhooks/subscriptions/{subscriptionId}` |

Lists return `items`. Pass `cursor=<nextCursor>` unchanged for the next page.
Subscriptions are oldest first (default 100), attempts newest first (200).
Both cap `limit` at 200. Missing and inaccessible subscriptions return `404`.

## Receive an event

`revision.ready` means a revision became readable. A `publication_withheld`
outcome does not produce this event. Check vector and graph
[readiness separately](./PIPELINE.md).

```json
{
  "event_type": "revision.ready",
  "event_id": "revision.ready:<revision_uuid>",
  "occurred_at": "2026-04-25T12:30:42Z",
  "workspace_id": "<uuid>",
  "library_id": "<uuid>",
  "document_id": "<uuid>",
  "revision_id": "<uuid>"
}
```

`document.deleted` becomes eligible for delivery after the deletion commits.
It has the same fields except `revision_id`. Its `event_id` is
`document.deleted:<document_uuid>:<deleted_at_unix_microseconds>`.

```http
Content-Type: application/json
X-Ironrag-Signature: t=<unix_seconds>,v1=<hex_hmac_sha256>
X-Ironrag-Event-Type: revision.ready
X-Ironrag-Event-Id: revision.ready:<uuid>
```

### Verify the signature

Verify **before parsing JSON**. Sign the timestamp in seconds, a literal `.`
and the original bytes. Reject deliveries outside a five-minute window.

```python
import hashlib
import hmac
import re
import time

def verify(secret: bytes, header: str, body: bytes) -> bool:
    match = re.fullmatch(r"t=([0-9]{1,12}),v1=([0-9a-f]{64})", header)
    if not match:
        return False
    timestamp, signature = match.groups()
    if abs(time.time() - int(timestamp)) > 300:
        return False
    message = timestamp.encode("ascii") + b"." + body
    expected = hmac.new(secret, message, hashlib.sha256).hexdigest()
    return hmac.compare_digest(expected, signature)
```

The same POST can arrive more than once. Deduplicate using the signed
`event_id`, which matches `X-Ironrag-Event-Id`. Acknowledge an already
processed event with a successful status.

| Receiver outcome | IronRAG action |
| --- | --- |
| HTTP 2xx | Mark `delivered` |
| HTTP 408, 429, 5xx, network error or timeout | Retry after 2, 4, 8, 16, 32, 64 and 128 minutes. Mark `abandoned` after the eighth failure |
| Any other status, including 3xx and other 4xx | Mark `failed` without retrying |

## Delete a subscription or library

If a delivery is in progress, subscription `DELETE` returns `202`. Retry the
same request until it returns `204`. `PATCH` cannot reactivate it. If the
worker crashed, check the outcome with the receiver. An expired lease does
not prove that the request failed to arrive. Only after checking and
accounting for duplicate delivery risk, use
`ironrag-maintenance repair webhook-delivery-abandon --subscription <uuid> --acknowledge-duplicate-delivery-risk`.

The following block library and workspace deletion:

- `webhook_lifecycle_outbox` events in `pending`, `dispatching` or `dead_letter`;
- `webhook_delivery` jobs in any state except `completed` and `canceled`;
- `pending`, `delivering` or retryable `failed` attempts without an active job.

Synchronous conflicts return `409`. If the REST API already accepted deletion
(`202`), check the operation result. A blocker causes `failed`. Finish delivery
or settle the queue before retrying deletion. `abandoned` describes an attempt,
not a job.

## Lifecycle outbox dead-letter operations

Inspect events without reading secrets or payloads:

```sh
ironrag-maintenance audit webhook-outbox --state dead-letter --limit 100 --json
```

States are `pending`, `dispatching`, `dispatched`, `dead-letter` (default)
and `resolved`. Use `--library <uuid>` to filter and `--limit` from 1 to 500.
When `has_more=true`, keep the filters and pass both cursor values:
`--before-created-at <next_cursor.created_at> --before-id <next_cursor.id>`.

If delivery is still required, fix the cause and return the specific UUID
from `dead_letter` to `pending`:

```sh
ironrag-maintenance repair webhook-outbox-dead-letter --outbox "$OUTBOX_ID" --json
```

This resets attempts, error and lease fields. The worker sends the event.
If the row is missing or its state has changed, the command leaves it alone
and exits with a nonzero code.

If delivery is no longer required, record the decision **without sending**:

```sh
ironrag-maintenance repair webhook-outbox-dead-letter-resolve \
  --outbox "$OUTBOX_ID" --reason-code receiver_retired \
  --acknowledge-not-delivered --json
```

Use a lowercase `snake_case` reason (1–64 ASCII bytes). This sets `resolved`
and records `webhook.lifecycle_outbox.dead_letter_resolved` in the audit log.
It does not confirm delivery. Neither `resolved` nor `dispatched` blocks deletion.

For delays, check attempts and [shared worker capacity](./CAPACITY-PLANNING.md#connections-and-concurrency).
Metrics under `ironrag.webhook.lifecycle_outbox.` include `event_age_seconds`,
`drain_duration_seconds`, `lease_conflicts`, `lease_renewals` and `outcomes`.
