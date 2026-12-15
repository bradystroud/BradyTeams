# bradyteams.stroud.dev

The BradyTeams landing page. Plain static HTML, CSS and JS in `public/`, no build step.
It is served by a Cloudflare Worker with static assets only (no script), on Brady's
personal Cloudflare account (`Brady Stroud`, which holds the `stroud.dev` zone).

`site/` is the upstream Rusty Teams page and is deployed separately by
`.github/workflows/pages.yml`. This folder is not part of that workflow.

## Preview locally

```bash
cd site-bradyteams
wrangler dev --local --port 8799     # http://localhost:8799, applies public/_headers
```

## Deploy

`wrangler.toml` names the Worker `bradyteams` and attaches the custom domain
`bradyteams.stroud.dev` (`custom_domain = true`). On the first deploy Cloudflare creates
the DNS record and certificate for the custom domain itself, so no separate DNS step is needed.

```bash
cd site-bradyteams
wrangler whoami                                   # must list the "Brady Stroud" account
CLOUDFLARE_ACCOUNT_ID=<Brady Stroud account id from wrangler whoami> wrangler deploy
```

Check it:

```bash
curl -sI https://bradyteams.stroud.dev/ | head -5
```

If the custom domain step fails for lack of permission, deploy without it and attach the
domain in the dashboard (Workers & Pages > bradyteams > Settings > Domains & Routes > Add >
Custom domain > `bradyteams.stroud.dev`).

## Screenshots

`public/assets/img/{chat,switcher,channels}-*.webp` are captures of the macOS release build
run with `--demo` (no account data). To retake one, start `teams --demo` (or with
`--switcher` / `--channels-tab`), capture the window with `screencapture -o -l <window id>`,
then resize to 1600 and 900 px wide WebP.
