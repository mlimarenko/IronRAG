# Sign-in and permissions

[Overview](./README.md) | [Русский](../ru/IAM.md) | [MCP](./MCP.md) | [CLI](./CLI.md)

## Check library access

Use the knowledge summary to [check document readiness](./PIPELINE.md#check-through-the-api).
Each request requires one of the permissions in its row.

| What you need | Request | Permission |
| --- | --- | --- |
| Document status counts and graph coverage | `GET /v1/knowledge/libraries/{libraryId}/summary` | `library_read`, `document_read`, `query_run` or `workspace_admin` |
| Library state, generations and warnings | `GET /v1/ops/libraries/{libraryId}` | `ops_read` or `workspace_admin` |
| Dashboard, recent documents and import issues | `GET /v1/ops/libraries/{libraryId}/dashboard` | `ops_read` or `workspace_admin` |

On `401`, check the credentials and grant scope. With `library_read` alone,
the summary returns `200` and the dashboard returns `401`. A grant on one
document does not cover the library summary. For these three requests,
`404` means the library was not found. A `403` means the `ordinary` benchmark
rejected the request.

## Roles and scopes

- A `viewer` cannot write even with a write grant. An `operator` needs
  permission for the resource.
- An `admin` can manage the entire instance without individual grants.
  Managing users and tokens requires an administrator session. To manage
  service identities, the administrator must sign in through OIDC.
- API tokens do not inherit the user's role. The server checks the token's
  grants on each request and ignores expired grants.

`PUT /v1/iam/users/{userId}/access` replaces all workspace and library grants
for a user. First call `GET /v1/iam/users/{userId}/access`. Include all grants
you want to keep and send the returned `ETag` in `If-Match`. On `409`, fetch
the current grants again before editing.

## Permission kinds

Grants on a `workspace` cover all its libraries. Only the first group below
can also be granted on a single `library`. The user and token APIs cannot
grant access to an individual `document`.

| Library or workspace | Purpose |
|---|---|
| `library_read` | read library data, documents and the graph |
| `library_write` | read, upload, update and delete documents, import web pages and ask questions |
| `document_read` | read documents |
| `document_write` | update documents |
| `query_run` | search and ask questions |
| `binding_admin` | manage model bindings and presets |
| `connector_admin` | manage connectors |

| Workspace only | Purpose |
|---|---|
| `workspace_admin` | manage the workspace and its libraries without the system `admin` role |
| `workspace_read` | view workspace metadata |
| `ops_read` | view the ingest queue, operation status, costs and library dashboard |
| `audit_read` | read audit events |
| `credential_admin` | manage provider credentials |

`iam_admin` can appear in API responses but cannot be granted.

Give a [sync connector](../../connectors/README.md#run-a-connector) `library_write`
on its target libraries. `document_write` lets it update existing documents,
but not create new ones. It does not need `ops_read` to poll the operation.
`library_write` alone does not grant access to [query history](./MCP.md#grounded-answers)
or [costs](./BILLING-COSTS.md#cost-of-an-assistant-turn).

Under `/v1/ops/ingest-queue/jobs/{jobId}`, `execute` returns only the job
and requires `library_write`. Since `move`, `retry`, `pause`, `resume` and
`cancel` return the queue, the server also checks `ops_read` before changing
the job. `workspace_admin` covers both permissions within its workspace.

## Token lifecycle

1. In the Admin UI or with `POST /v1/iam/tokens`, specify `label`,
   `workspaceId` and `permissionKinds`. To limit access to selected libraries,
   provide a nonempty `libraryIds` list and at least one valid library permission.
   **Omitting `libraryIds` or sending an empty list applies the specified
   permissions to the entire workspace.**
2. Save the token in a secret store immediately. The server shows it once
   and stores only its hash. Clients send `Authorization: Bearer inrg_...`.
   In [MCP](./MCP.md#tools-and-access), `tools/list` also depends on the endpoint.
3. `PATCH /v1/iam/tokens/{tokenId}` changes only `label` and `expiresAt`.
   To change permissions or libraries, issue a replacement token. Switch
   the client to it, then revoke the old one with `DELETE /v1/iam/tokens/{tokenId}`.

## Integration provisioning authority

For an integration that creates workspaces, set `provisioningAuthority=integration`
without `workspaceId` or grants. The service identity receives `workspace_read`
to find the workspace it created in the catalog. Use `/v1/provisioning/*` to
create and delete resources and manage child keys. The immutable
`provisioned_by_principal_id` identifies the owner.

Existing integration resources are assigned once by
`ironrag-maintenance migrate integration-provisioning-ownership` with explicit
authority, workspace, and library UUIDs. The command accepts only UUIDs and
rejects inactive resources, libraries of another workspace, and rows that
already have an owner. The API cannot set or change provisioning ownership.

## Sessions

- `POST /v1/iam/sessions` — sign in with a password. Returns `201` with the session on success.
- `GET /v1/iam/session` — get the current session.
- `DELETE /v1/iam/session` — sign out. Returns `204` with no body on success.
- `GET /v1/iam/context` — check whether setup is required and who is signed in.
- `GET /v1/iam/oidc/login` and `GET /v1/iam/oidc/callback` — when OIDC is configured.
- `GET /v1/iam/bootstrap` and `POST /v1/iam/bootstrap` — first-run setup.

## OpenID Connect SSO

For OpenID Connect sign-in (Authorization Code with PKCE), set the first five
variables together. Leave them all blank to disable SSO. A partial
configuration prevents the server from starting.

| Variable | Purpose |
|---|---|
| `IRONRAG_OIDC_ISSUER_URL` | Canonical HTTPS issuer URL without credentials, query, or fragment. |
| `IRONRAG_OIDC_CLIENT_ID` | Confidential client ID registered for IronRAG. |
| `IRONRAG_OIDC_CLIENT_SECRET` | Client secret. Pass it from a secret store to the server as an environment variable. |
| `IRONRAG_OIDC_REDIRECT_URL` | Callback URL such as `https://ironrag.example.com/v1/iam/oidc/callback` without credentials, query or fragment. The scheme, host and port must match an origin in `IRONRAG_FRONTEND_ORIGIN`. Cookies marked `Secure` require `https`. |
| `IRONRAG_OIDC_REQUIRED_GROUP` | Group required to admit a user. |
| `IRONRAG_OIDC_ADMIN_ON_FIRST_LOGIN` | Defaults to `false`. Set to `true` only if every admitted member of the required group should be an administrator. |
| `IRONRAG_OIDC_BOOTSTRAP_ADMIN_SUBJECT` | Optional exact OIDC `sub` of the user who should become an administrator on first sign-in. |

Do not enable `IRONRAG_OIDC_ADMIN_ON_FIRST_LOGIN` or set
`IRONRAG_OIDC_BOOTSTRAP_ADMIN_SUBJECT` without the full OIDC configuration.

Keep the client secret out of Git, command lines and images. To designate a
single administrator, verify that user's `sub` with the provider before the
first sign-in.

The `userinfo` response must include an email with `email_verified: true` and
a `groups` array containing `IRONRAG_OIDC_REQUIRED_GROUP`. IronRAG accepts
only the configured issuer. Before creating a session it checks the signature,
audience, expiry, `nonce`, PKCE binding and one-time state bound to the browser.

At first sign-in, IronRAG creates a user identified by issuer and `sub`.
Matching emails do not link accounts. New users default to `viewer`.
First-sign-in settings do not change existing roles. Removing a user from
the group blocks future sign-ins but does not revoke an open session.

### Local password administrator

Enabling OIDC does not disable the local administrator. Set
`IRONRAG_UI_BOOTSTRAP_ADMIN_LOGIN` and `IRONRAG_UI_BOOTSTRAP_ADMIN_EMAIL`
and supply `IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD` from a secret store.
At startup the server reconciles only this administrator's password,
without changing OIDC accounts. Passwords are hashed with Argon2id.
