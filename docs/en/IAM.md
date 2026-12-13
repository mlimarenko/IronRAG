# IronRAG IAM

[Overview](./README.md) | [MCP](./MCP.md) | [CLI](./CLI.md)

The web UI, HTTP API and MCP check access to the requested resource.
System roles belong to users. Tokens have only their assigned grants.

## Core concepts

| Term | Meaning |
|---|---|
| Principal | authenticated identity: user or API token |
| System role | user role: `viewer`, `operator`, or `admin` |
| Grant | permission assigned at a `workspace`, `library`, `document`, or single-resource scope |
| Permission kind | named capability such as `workspace_admin` or `library_read` |
| Token | bearer secret prefixed `inrg_` |

## Permission kinds

| Permission | Purpose |
|---|---|
| `iam_admin` | full system administration; an API response value, no new grant can be created with it |
| `workspace_admin` | manage workspaces and libraries |
| `workspace_read` | view workspace metadata |
| `library_read` | read libraries, documents, graph, and related read surfaces |
| `library_write` | upload, update, delete, and web-ingest content |
| `document_read` | read a specific document |
| `document_write` | mutate a specific document |
| `query_run` | execute assistant and query turns |
| `ops_read` | view the ingest queue, operation status, costs and library dashboard |
| `audit_read` | read audit events |
| `credential_admin` | manage provider credentials |
| `binding_admin` | manage model bindings and presets |
| `connector_admin` | manage connectors |

## Roles and scopes

- The `admin` role bypasses per-resource checks. A `viewer` cannot write even
  with a write grant; `operator` and `admin` can.
- Only the `admin` role manages users, service identities, and tokens. API
  tokens do not inherit the user's role.
- Within a workspace, `workspace_admin` is accepted in place of every other
  IronRAG permission, and `library_write` includes reading the library and
  writing documents.
- Broader scopes cover narrower ones: `workspace` -> `library` -> `document`.
  `library_read` on a workspace covers every library in it; `document_write` on
  one document does not grant access to sibling documents.
- Under `/v1/ops/ingest-queue/jobs/{jobId}`, `move`, `retry`, `pause`,
  `resume` and `cancel` return the updated queue. Before changing the job,
  the server checks `ops_read` for the queue and `library_write` for the
  library. `execute` returns only the named job and needs just `library_write`.

## Integration provisioning authority

An integration provisioner is a root worker identity created by an administrator
with an OIDC identity and `provisioningAuthority=integration`. It receives a
`workspace_read` grant on the workspace it provisions, used only for catalog
discovery. Catalog creation, child-key management, and deletion use
`/v1/provisioning/*`, where authorization is bound to the resource's immutable
`provisioned_by_principal_id`; an unrelated grant never establishes ownership.

Existing integration resources are assigned once by
`ironrag-maintenance migrate integration-provisioning-ownership` with explicit
authority, workspace, and library UUIDs. The command accepts only UUIDs and
rejects inactive resources, libraries of another workspace, and rows that
already have an owner. The API cannot set or change provisioning ownership.

## Session and token routes

- `POST /v1/iam/sessions` — sign in with a password. Returns `201` with the session on success.
- `GET /v1/iam/session` — get the current session.
- `DELETE /v1/iam/session` — sign out. Returns `204` with no body on success.
- `GET /v1/iam/context` — sign-in state and application context.
- `GET /v1/iam/oidc/login` and `GET /v1/iam/oidc/callback` — when OIDC is configured.
- `GET /v1/iam/bootstrap` and `POST /v1/iam/bootstrap` — first-run setup.

API tokens use the same authorization checks as session-authenticated users.

## OpenID Connect SSO

IronRAG supports server-side OpenID Connect Authorization Code login with PKCE.
Leave every required OIDC setting unset to disable it. If any required setting is
set, startup requires the complete set and fails rather than silently falling
back to a different login path.

| Variable | Purpose |
|---|---|
| `IRONRAG_OIDC_ISSUER_URL` | Canonical HTTPS issuer URL without credentials, query, or fragment. |
| `IRONRAG_OIDC_CLIENT_ID` | Confidential client ID registered for IronRAG. |
| `IRONRAG_OIDC_CLIENT_SECRET` | Confidential client secret. Supply it only through the runtime secret environment. |
| `IRONRAG_OIDC_REDIRECT_URL` | Exact callback URL. For example, for a deployment at `https://ironrag.example.com`: `https://ironrag.example.com/v1/iam/oidc/callback`. Its origin must exactly match one of `IRONRAG_FRONTEND_ORIGIN`, and the scheme must be `https` when sessions use secure cookies. |
| `IRONRAG_OIDC_REQUIRED_GROUP` | Group required to admit a user. |
| `IRONRAG_OIDC_ADMIN_ON_FIRST_LOGIN` | Defaults to `false`. Set to `true` only if every admitted member of the required group should be an administrator. |
| `IRONRAG_OIDC_BOOTSTRAP_ADMIN_SUBJECT` | Optional exact OIDC `sub` that receives the local IronRAG admin role on its first JIT provisioning. |

Do not enable `IRONRAG_OIDC_ADMIN_ON_FIRST_LOGIN` or set
`IRONRAG_OIDC_BOOTSTRAP_ADMIN_SUBJECT` without the full OIDC configuration.

The client secret is a credential: keep it in the deployment secret manager
(for example, Vault) and expose it to the API as an environment variable. Never
put it in Git, a command line, or an image. The bootstrap subject is an identity
selector, not a secret; obtain and verify its immutable `sub` from the identity
provider before that user first signs in.

The callback accepts only the provider discovered from the configured issuer.
Before creating a session, IronRAG verifies the issuer, audience, signature,
expiry, `nonce`, authorization-code PKCE binding, and one-time state bound to the
browser. Admission also requires the provider's userinfo to return a `groups`
array containing `IRONRAG_OIDC_REQUIRED_GROUP` and an email with
`email_verified: true`; otherwise sign-in is rejected.

An admitted user is provisioned just in time by the pair of issuer and `sub`.
Email is profile data only: IronRAG never links a password account or another
OIDC account by email. The initial local role is `viewer` unless the identity
matches the exact bootstrap subject or admin on first login is enabled. Neither
setting changes an existing user's role.

Token creation and token scope remain governed by the local role and grants.
IronRAG checks group membership at sign-in; removing membership blocks future
sign-ins but does not revoke an existing IronRAG session.

### Local password administrator

OIDC does not remove the separately configured password administrator. Its
password remains `IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD`, alongside
`IRONRAG_UI_BOOTSTRAP_ADMIN_LOGIN` and `IRONRAG_UI_BOOTSTRAP_ADMIN_EMAIL`. At
startup, IronRAG reconciles that password only for the exact configured local
password administrator. It never changes an OIDC user's credential or links an
OIDC identity to that account. In managed deployments, mount this password from
the same secret manager as other runtime credentials.

## Token lifecycle

1. Create the token in the Admin UI or with `POST /v1/iam/tokens`.
2. Copy the plaintext token once.
3. The backend stores only the hashed token.
4. Clients authenticate with `Authorization: Bearer inrg_...`.
5. Grants are resolved against the target scope for each HTTP or MCP call.

Tokens created from an OIDC session are issued by that IronRAG user principal
and follow the same hashing, scope, revocation, and audit rules as tokens
created from a password session.

`tools/list` depends on grants and the endpoint. See [MCP access rules](./MCP.md).

## Security rules

- Passwords use Argon2id.
- Expired grants are ignored.
- The `admin` role intentionally bypasses per-resource checks; grant it only to
  those who administer the whole instance.
