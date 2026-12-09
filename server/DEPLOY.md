# Synclock Server & HTTPS Bridge Deployment

Deploying `server/` on Cloudflare Workers gives you both the multiplayer sync API (Durable Objects + R2 + KV) and the permanent HTTPS `bridge.html` endpoint (`https://synclock.rndaom.com/bridge.html`) for Deadlock's Escape-menu UI.

`server/wrangler.toml` locks `workers_dev = false` and `preview_urls = false`, binding the Worker to a custom domain (`routes = [{ pattern = "synclock.rndaom.com", custom_domain = true }]`). If you deploy a personal fork, replace `synclock.rndaom.com` with your own Cloudflare-managed custom domain (or temporarily set `workers_dev = true` for testing).

## 1. Cloudflare Resources (One-Time Setup)

```bash
cd server
npx wrangler login
npx wrangler r2 bucket create synclock-slices
npx wrangler kv namespace create MOD_INDEX
```

Copy the returned KV namespace `id` into `server/wrangler.toml` under `[[kv_namespaces]]`.

### Configure R2 Lifecycle Rules (Required)

Prevent orphaned multipart parts and interrupted `staging/` assemblies from accumulating in R2 by adding 24-hour (`1` day) lifecycle rules:

```bash
npx wrangler r2 bucket lifecycle add synclock-slices abort-stale-multipart "" \
  --abort-multipart-days 1 \
  --force

npx wrangler r2 bucket lifecycle add synclock-slices expire-staging-objects "staging/" \
  --expire-days 1 \
  --force
```

Verify active lifecycle rules with:

```bash
npx wrangler r2 bucket lifecycle list synclock-slices
```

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
curl -fsS https://synclock.rndaom.com/health
curl -fsSI https://synclock.rndaom.com/bridge.html
```

## 3. Point `synclock-agent` at Your Worker

`synclock-agent` and `panorama/src/protocol.ts` default to `https://synclock.rndaom.com` and `DEFAULT_BRIDGE_URL = "https://synclock.rndaom.com/bridge.html"`. To override for a custom deployment, set in your Steam Launch Options (or `~/.config/synclock/settings.json`):

```bash
SYNCLOCK_SERVER_URL="https://synclock.example.com" \
SYNCLOCK_BRIDGE_URL="https://synclock.example.com/bridge.html" \
/path/to/synclock/launcher/synclock-launch.sh %command%
```

## 4. Optional: GitHub Pages Mirror for `bridge.html`

`docs/bridge.html` is kept in sync with `panorama/bridge-page/bridge.html` via `npm run sync-bridge`. Enabling GitHub Pages on `/docs` provides an optional fallback mirror at `https://<user>.github.io/synclock/bridge.html` if you do not want to serve `bridge.html` from the Worker custom domain.
