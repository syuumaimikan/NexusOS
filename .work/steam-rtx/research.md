# Steam / RTX implementation research (2026-11-19)

## Steam authentication boundary
- Valve documents `GetAuthTicketForWebApi` as a game/app session-ticket API for authenticating with a service; it is not a generic Steam account login API. Its response is asynchronous.
  Source: https://partner.steamgames.com/doc/api/ISteamUser
- Valve's `AuthenticateUserTicket` Web API requires a publisher key and explicitly says it must only be called from a secure server, never directly from a client.
  Source: https://partner.steamgames.com/doc/webapi/ISteamUserAuth
- Valve documents Steam OpenID 2.0 for third-party sites to link/identify an account. This is distinct from signing the official Steam desktop client into Steamworks.
  Source: https://partner.steamgames.com/doc/features/auth
- Therefore do not add password collection, hard-coded account identities, `BLoggedOn=true`, or client-embedded publisher keys. Any account identity shown by NexusOS must result from a verified Valve flow, not the current in-memory mock.

## NVIDIA hardware boundary
- The open-kernel README URL was queried, but its response did not yield readable requirement text in this session; do not cite it as verified evidence.
  Source: https://download.nvidia.com/XFree86/Linux-x86_64/595.58.03/README/kernel_open.html
- NVIDIA's GSP guide describes GSP firmware as an integral component of the modern driver path; GSP boot requires cooperating firmware, RM and userspace components.
  Source: https://download.nvidia.com/XFree86/Linux-x86_64/595.80/README/gsp.html
- NexusOS code currently prepares firmware/boot buffers but explicitly does not enable AMD-Vi, authenticate the WPR, boot GSP, or submit graphics. Treat all of that as not accelerated until verified on a physical RTX 5060; QEMU CPU/software/VirtIO tests do not qualify.

## Source URLs consulted
- https://partner.steamgames.com/doc/api/ISteamUser
- https://partner.steamgames.com/doc/webapi/ISteamUserAuth
- https://partner.steamgames.com/doc/features/auth
- https://download.nvidia.com/XFree86/Linux-x86_64/595.58.03/README/kernel_open.html
- https://download.nvidia.com/XFree86/Linux-x86_64/595.80/README/gsp.html
