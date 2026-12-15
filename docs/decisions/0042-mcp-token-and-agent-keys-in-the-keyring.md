---
status: proposed
date: 2026-12-15
superseded-by:
---

# ADR 0042: The MCP token and agent API keys live in the OS keyring

## Context

The bearer token of the local MCP server and the API keys of chat agents (OpenAI-compatible, Anthropic) were plain values in the cache database. The database is a private file, but a backup or a copied data folder carries all of it. Google refresh tokens and CalDAV passwords already live in the OS keyring (ADR 0019).

Two things had to be decided: what happens on a system without a keyring, and when the keyring is read. On macOS each read of an entry that another build of the app wrote can show a permission prompt, and a build without a developer signature is "another build" after every rebuild.

## Decision

- `Store::secret`, `set_secret` and `delete_secret` (`crates/store/src/secrets.rs`) keep a named secret in the keyring. The database holds a random namespace and the list of names, so the entries of two orgs or two accounts never collide and a sign-out can find them (`Store::secret_entries`). A database in memory (demo, tests) keeps its secrets in memory.
- The MCP token is the secret `mcp.token`, an agent's key `agent.<id>.api_key`. A value still in the database moves to the keyring at start (token) or when the agent settings are loaded (keys). It leaves the database only after the keyring write succeeded.
- Without a keyring the value stays in the database, and a new one is written there, as before. The alternative, a new token at every start, would break every MCP client that was set up with the old one. Every start tries the keyring again.
- The token is read from the keyring when it is first needed (the server starts, the MCP settings page is shown, an agent CLI is set up), not at every start. An agent key is read once per run when the agent settings load, and only for agents that have one.
- Sign-out removes these entries with the calendar secrets and retries the same way (ADR 0029).

## Consequences

- A copy of the database no longer contains the token or the keys, where a keyring exists. The old value may remain in unused database pages until SQLite reuses them.
- The token is still written, in plain text, into the config file of every agent CLI the user sets the server up in. That is how those clients read it.
- On macOS a rebuilt, unsigned app asks for permission once per entry the first time it reads it. With the MCP server off and no chat agent with a key, nothing is read.
- An agent key the keyring does not give (locked, permission denied) is empty for that run. It is not removed: only removing the agent removes its key.
- The Google OAuth client secret (ADR 0024) is in the keyring already and is not removed by a sign-out.
