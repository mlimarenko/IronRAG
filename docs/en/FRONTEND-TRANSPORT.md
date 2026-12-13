# Frontend transport

The default Compose stack exposes the web UI over **HTTP**: host port `19000`
(`IRONRAG_PORT`) maps to container port `8080`. Use this when TLS
terminates at an ingress or reverse proxy.

## TLS in the frontend image

The image serves HTTPS on `8443/tcp` and HTTP/3 on `8443/udp`. Mount a
certificate and key at `/etc/nginx/tls/tls.crt` and `/etc/nginx/tls/tls.key`
(other paths are set with `IRONRAG_NGINX_TLS_CERTIFICATE_PATH` and
`IRONRAG_NGINX_TLS_CERTIFICATE_KEY_PATH`), then publish `8443:8443/tcp` and
`8443:8443/udp`. When both files exist, nginx enables HTTP/2, advertises HTTP/3
over QUIC with `Alt-Svc`, and keeps API proxying on HTTP/1.1 so
streaming responses and large snapshot uploads stay stable. Without both files
the image serves HTTP only.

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

`Alt-Svc` advertises the port in the request authority, or 443 when no port is
specified. Publish the same external port for TCP and UDP, mapping both to
container port 8443.

## Reverse-proxy checklist

When TLS terminates in front of the frontend container:

- Disable response buffering (`proxy_buffering off`) on assistant SSE and NDJSON
  routes. Keep request buffering on: disabling it breaks ordinary JSON POSTs.
  The exception is the snapshot upload route
  `/v1/content/libraries/<id>/snapshot`, where both `proxy_buffering off` and
  `proxy_request_buffering off` are required.
- Point upstream at the frontend service; `IRONRAG_API_UPSTREAM` inside the
  container still targets the backend for `/v1/*`.

## Deployment branding

The frontend reads **`/branding.json` before rendering**. The shipped file is
`{}`: omitted settings retain the IronRAG display name and bundled mark. This is
runtime configuration, not a `VITE_*` build variable; the same frontend image
can serve different deployment brands without rebuilding.

```json
{
  "displayName": "Team Knowledge",
  "logoUrl": "/brand/logo.svg",
  "iconUrl": "/brand/icon.svg",
  "faviconUrl": "/brand/favicon.png"
}
```

`displayName` is plain text (1-120 characters after trimming); it also sets the
browser title and Open Graph title. `logoUrl` is the full-size mark, `iconUrl`
the compact mark, and `faviconUrl` the browser icon. An omitted icon uses the
logo; an omitted favicon uses the icon. There is no HTML injection or
operator-supplied CSS. Unknown fields are rejected: branding does **not** change
roles, access controls, or navigation permissions.

Assets must be root-relative paths or absolute HTTP(S) URLs on the **same
origin** (including protocol and port). External and protocol-relative URLs,
embedded credentials, `javascript:`, `data:`, `blob:`, and malformed URLs are
rejected. Serve custom assets from the frontend; its existing CSP stays intact.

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
