# Synclock Server & HTTPS Bridge Deployment

Deploying `server/` on Cloudflare Workers gives you both the multiplayer sync API (Durable Objects + R2 + KV) and a permanent HTTPS `bridge.html` endpoint (`https://<worker-url>/bridge.html`) for Deadlock's Escape-menu UI.

## 1. Cloudflare Resources (One-Time Setup)

```bash
cd server
npx wrangler login
npx wrangler r2 bucket create synclock-slices
npx wrangler kv namespace create MOD_INDEX
```

Copy the returned `id` into `server/wrangler.toml` under `[[kv_namespaces]]`.

## 2. Deploy the Worker

```bash
cd server
npm run sync-bridge
npm run typecheck
npm test
npx wrangler deploy
```

Verify both endpoints after deployment:

```bash
curl -fsS https://<your-worker>.workers.dev/health
curl -fsSI https://<your-worker>.workers.dev/bridge.html
```

## 3. Point `synclock-agent` at Your Worker

Set in your Steam Launch Options (or `~/.config/synclock/settings.json`):

```bash
SYNCLOCK_SERVER_URL="https://<your-worker>.workers.dev" \
SYNCLOCK_BRIDGE_URL="https://<your-worker>.workers.dev/bridge.html" \
/path/to/synclock/launcher/synclock-launch.sh %command%
```

## 4. Optional: GitHub Pages Mirror for `bridge.html`

`docs/bridge.html` is kept in sync with `panorama/bridge-page/bridge.html` via `npm run sync-bridge`. Enabling GitHub Pages on `/docs` serves it at `https://<user>.github.io/synclock/bridge.html`, matching `panorama/src/protocol.ts`'s default `DEFAULT_BRIDGE_URL`.
