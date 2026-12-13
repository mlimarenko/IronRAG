# HTTP mocks

After `make openapi-emit`, run `make frontend-mocks-regen` from the repository
root. The generator replaces `handlers.ts`. Each route uses the lowest 2xx
status in OpenAPI, or a redirect for OIDC. A response without `content` has
no body. `fixtures/response.ts` provides sample sessions, web run receipts and
ingest activity. Lists default to `[]` and other JSON objects to `{}`.
Non-JSON responses have an empty body with the declared media type.

Use `createBrowserMockHandlers` from `e2e.ts` for stateful scenarios such as
sign-in and sign-out. The browser worker installs these handlers before the
generated ones. An unhandled `/v1/` request fails the browser scenario.

In Vitest, `server.use` overrides a route for one test. `src/shared/test/setup.ts`
resets handlers after each test and lets unhandled requests pass through.

```ts
import { http, HttpResponse } from 'msw'
import { iamSession } from '@/shared/api/mocks/fixtures'
import { server } from '@/shared/api/mocks/server'

server.use(http.get('/v1/iam/session', () => HttpResponse.json(iamSession())))
```
