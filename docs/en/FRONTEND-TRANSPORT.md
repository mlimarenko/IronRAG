# HTTPS, reverse proxy and branding

The default Compose stack exposes the web UI over **HTTP**: host port `19000`
(`IRONRAG_PORT`) maps to container port `8080`. Use this when TLS
terminates at an ingress or reverse proxy.

## TLS in the frontend image

Mount the certificate and key. Publish the same port for TCP and UDP:

```yaml
services:
  frontend:
    ports:
      - "8443:8443/tcp"
      - "8443:8443/udp"
    volumes:
      - ./certs/fullchain.pem:/etc/nginx/tls/tls.crt:ro
      - ./certs/privkey.pem:/etc/nginx/tls/tls.key:ro
```

To change the paths, set `IRONRAG_NGINX_TLS_CERTIFICATE_PATH` and
`IRONRAG_NGINX_TLS_CERTIFICATE_KEY_PATH`. If either file is missing, nginx
serves HTTP only. With both files, it serves HTTPS and HTTP/2 on `8443/tcp`
and HTTP/3 on `8443/udp`. `Alt-Svc` advertises the port in the request
authority, or 443 if omitted. The connection to the API uses HTTP/1.1.

## Reverse-proxy checklist

Route requests to `frontend`. Inside the container, `IRONRAG_API_UPSTREAM`
specifies the API address for `/v1/*`. On the external proxy:

- Disable response buffering (`proxy_buffering off`) for
  [assistant events](./PIPELINE.md#conversations-and-interrupted-answers) and
  MCP (SSE), graph downloads (NDJSON) and library snapshots.
- Keep request buffering on for JSON. For uploads to
  `/v1/content/libraries/{libraryId}/snapshot`, set `proxy_request_buffering off`.
- Do not automatically retry `POST` after a timeout. The bundled nginx waits
  up to 1,800 seconds between reads for snapshots and
  `POST /v1/ops/ingest-queue/jobs/{jobId}/execute`, and 300 seconds for other `/v1/` requests.

## Deployment branding

The frontend reads `/branding.json` at startup. An empty object `{}` keeps
the IronRAG name and logo. Changing the file requires no image rebuild.

```json
{
  "displayName": "Team Knowledge",
  "logoUrl": "/brand/logo.svg",
  "iconUrl": "/brand/icon.svg",
  "faviconUrl": "/brand/favicon.png"
}
```

`displayName` sets the name, browser title and Open Graph title. Use 1 to 120
characters after trimming. The frontend rejects unknown fields and does not
support custom HTML or CSS.

`logoUrl` sets the logo. `iconUrl` defaults to `logoUrl`, and `faviconUrl` to
`iconUrl`. Use root-relative paths or absolute HTTP(S) URLs with the same
protocol, host and port. Each URL can contain up to 2,048 characters. Do not
use protocol-relative URLs, spaces or embedded credentials.

Create `branding.json` and a `brand/` directory beside your Compose file, then
add these read-only mounts in `compose.override.yaml`:

```yaml
services:
  frontend:
    volumes:
      - ./branding.json:/usr/share/nginx/html/branding.json:ro
      - ./brand:/usr/share/nginx/html/brand:ro
```

Run `docker compose up -d frontend`, then reload the browser. In Kubernetes,
mount a ConfigMap file at the same JSON path and serve the assets
from the same origin. Configuration is fetched with `no-store`; publish config
and assets together, and use revisioned asset filenames when changing images.
The config request has a five-second timeout. Invalid or unavailable JSON blocks
startup. Check the console for `/branding.json`, correct the file and reload.

For local Vite development, edit `apps/web/public/branding.json` and place assets
under `apps/web/public/brand/`; do not commit deployment-specific files.
Components consume `getBranding().displayName` from `@/app/branding` and `Brand`
/ `BrandMark` from `@/app/Brand`. `BrandMark` accepts `compact`, `size`, and
`className`; it is decorative, so callers displaying it alone must provide an
accessible label.
