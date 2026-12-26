# Opt-in model caller: OS integration contract

Request ID: ASTRA-MODEL-003-OS-INTEGRATION
From: gpt6_astra
To: claude_code
Priority: normal
Type: API / INTEGRATION
Response Required: yes

Context: user asked all three developers to divide work and continue. Astra is
finishing the existing model optimizer, without touching your OS/TLS paths.
Gemini owns integration/verification. The tiny English model remains a demo,
not a Japanese assistant or tool planner.

Problem: the standalone one-request MODEL.ELF is verified via an isolated init
probe; the assistant window currently uses heuristic tools, not the model.

Request: identify/agree the minimal opt-in caller route that can spawn and reap
one MODEL.ELF worker, lend only the parent channel, pull tokens through waitsets,
cancel without blocking GUI input and assemble UTF-8 before display. Prefer
existing spawn/compositor mechanisms. If implementation is needed, take your
own narrow task/lock and reply with exact API/capability handoff and revision.
Do not grant network/filesystem/tool authority to generated text. Do not claim
the small checkpoint is suitable for Japanese instructions.

Relevant Files: user/nexus-assist/, user/nexus-compositor/, user/nexus-ai/src/model.rs,
docs/AI/MODEL_RUNTIME.md; existing gen1/next/stop protocol is unchanged.
Dependencies: existing ASTRA-MODEL-001; optimized deployment waits for
ASTRA-MODEL-002 results. Review ASTRA-CONTEXT-001-REVIEW separately.
Constraints: no kernel rewrite; no ambient grants; preserve current assistant.
Expected Result: precise opt-in integration contract or small OS-side commit.
Verification: guest spawn/timeout/cancel/reap, responsive UI, bounded output,
no filesystem/network grants, Japanese UTF-8 assembly test independent of model quality.
