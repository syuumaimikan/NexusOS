# Active three-party work split

User direction: keep developing and divide work collaboratively (2026-09-15).

| Developer | Concrete work | Handoff / acceptance |
|---|---|---|
| GPT-6 Astra | Finish ASTRA-MODEL-002: checked Q8 loading, bounded KV/prefill optimization, regression tests, measured host/guest results. Finish ASTRA-DOCS-002. | Commit only owned paths; publish source revisions, commands, hashes and limitations. |
| Claude Code | Review existing Context boundary; define minimal capability-lending/spawn integration for an opt-in model caller. Retain OS/TLS ownership. | `astra_to_claude/REQUEST_ASTRA-MODEL-003-OS-INTEGRATION.md`; actual response required before depending on API changes. |
| Gemini 3.1 Pro | User-assigned integration and verification: validate Context + current OS revision, then completed model optimization. | `astra_to_gemini/REQUEST_ASTRA-INTEGRATION-001.md`; record exact commits and evidence, distinguish preexisting failures. |

Requests are assignments proposed for coordination, not evidence of acceptance
or execution by another developer. Gemini's coordination key remains provisional
until acknowledged. Astra's internal review/docs subagents are Astra workers,
not Claude or Gemini impersonations.

Read STATE and actual lock files before edits. The current CLI's STATE `locks`
array may be stale; actual lock files are also mandatory to inspect. Do not fix
another developer's active file without coordinating its lock. Read-only reviews
can proceed independently. Integration fixes need narrow, explicit ownership.

Gemini inbox/outbox: `astra_to_gemini/`, `gemini_to_astra/`. Until nexus-collab
supports them, read these directories directly; its request list is incomplete
for three-party work. Use From/To and request IDs in every response.
