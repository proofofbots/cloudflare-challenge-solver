# Vendored: cloudflare-challenge-solver

- Upstream: https://github.com/proofofbots/cloudflare-challenge-solver
- Commit: `0b945bd23be7e58b98a63042a469407f40f82a1b` (2026-12-08)
- `images/` and `.git/` were removed from this copy; `src/`, `profiles/`, `data/` are kept as-is
  because the mac profile is compiled in with `include_str!` relative to the crate root.
- Upstream ships **no license file**. This copy exists only to build `cf-solve` for EasyProxy
  (Docker builder stage `cfbuild`, Windows `cf_solver/cf-solve.exe`); it is not distributed separately.
- Local patch: `src/bin/cf-solve.rs` understands `--json`. On success it prints one JSON line with
  status/url/body/cleared/user_agent/cookies/exit to stdout; on failure it prints `{"error": ...}`
  to stderr. Without the flag the CLI behaves exactly as upstream.
- Local patch (embedded prototype): `--embedded` solves an in-page Turnstile widget on a normal
  page instead of only a top-level Cloudflare challenge page. It runs the page's own scripts,
  loads all frames as real documents, clicks the widget checkbox when one appears, allows every
  host through the transport allowlist (`*`), and returns `turnstile_token` (page's
  `cf-turnstile-response` value) plus `captured` page responses (fetch/XHR bodies) in the
  outcome/JSON. Script fetches follow same-site redirects (Turnstile `api.js` answers 302).
  Parser-inserted scripts run in document order (per-realm slot queue in `impls/scripts.rs`),
  and embedded mode reuses a live frame realm for a repeated iframe URL instead of leaking a
  new one per watchdog retry. Without the flag, behavior is unchanged. Needs `CF_HEAP_MB=512`
  on ad-heavy player pages.
