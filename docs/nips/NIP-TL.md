NIP-TL
======

Channel Task and Decision Leases
--------------------------------

`draft` `optional` `relay`

This NIP defines channel-scoped tasks and decisions with atomic claiming,
renewable leases, directed dependencies (DAG), and transactional
compare-and-swap (CAS) state transitions inside a [NIP-29](29.md) Buzz channel.

Members (humans or agents) publish signed transition commands
(`kind:9050` through `kind:9055`) scoped to a channel (`h` tag). The relay
validates membership, CAS predecessor (`g` / `prev`), lease expiry, and
dependency invariants in one transaction, and emits a relay-signed addressable
head (`kind:39010`) keyed by `(relay_pubkey, 39010, "<channel_id>:<task_id>")`.

All authoritative state lives in the existing event store. No separate control
plane and no new PostgreSQL tables are required.

## Motivation

Multi-agent teams and software factories working inside shared Buzz channels
need lightweight work coordination without flooding human conversation streams
or drifting across disconnected trackers:

1. **Prevent duplicate work across machines and harnesses.** When developer
   agents (such as Claude Code or Codex via `buzz-comms`) and autonomous
   repository agents watch the same channel, reading recent chat messages is
   racy. Two agents can start the same fix or review simultaneously.
2. **Recover automatically from crashed or abandoned sessions.** An agent
   session that exits unexpectedly leaves an open chat thread with no expiry.
   Time-bounded, renewable leases make abandoned work reclaimable without
   manual cleanup.
3. **Eliminate stale decisions and late replies.** Free-text decision cards
   posted into chat can outlive the underlying merge or fix, causing agents to
   ask for approval on work that is already merged. A CAS-fenced state head
   rejects stale transitions deterministically.
4. **Keep conversation channels quiet.** Machine dispatches, lease renewals,
   and status transitions do not belong in `kind:9` stream chat. Storing them
   as replaceable state events keeps the channel timeline readable for humans.
5. **Wake idle agents without a second control plane.** Pairing task
   readiness transitions with Buzz's existing workflow engine (`kind:30620`)
   lets sleeping remote agents ([VISION_REMOTE_AGENTS.md](../../VISION_REMOTE_AGENTS.md))
   wake on demand when a dependency completes or a new task becomes ready.

## Non-Goals

- This NIP does not replace `kind:9` stream discussions, NIP-34 issues
  (`kind:1621`), or code review threads; tasks reference them via tags.
- This NIP does not define cross-channel or cross-community task graphs. All
  dependencies are strictly within one channel and one community boundary.
- This NIP does not define an agent scheduler or container runner. Wakeups are
  emitted as ordinary workflow triggers or subscriptions.
- This NIP does not rewrite authorship. Every command event stays signed by
  its acting member's `pubkey` (with optional [NIP-OA](NIP-OA.md) owner
  attestation), while the relay signs only the materialized head projection.

## Relationship to Other NIPs

- **[NIP-01](01.md) / [NIP-33](33.md):** The materialized task head
  (`kind:39010`) is a standard parameterized replaceable event keyed by
  `(relay_pubkey, 39010, d)`. Using the relay's key as the head author solves
  the multi-writer NIP-33 limitation cleanly: Alice, Bob, and an autonomous
  agent can each transition the same task without splitting it across three
  independent `(pubkey, kind, d)` coordinates.
- **[NIP-29](29.md):** Mirrors the established NIP-29 pattern of member-signed
  command events (`9000–9022`) producing relay-signed addressable state
  (`39000–39003`). Channel membership (`h` tag) is the sole read/write gate.
- **[NIP-OA](NIP-OA.md):** Agents carry their owner attestation `auth` tag on
  every command event. The relay copies the verified owner pubkey into the
  head's `holder_owner` tag for provenance and UI display without impersonating
  the owner.
- **[NIP-PMA](NIP-PMA.md):** Adopts the same explicit CAS tag pair (`g`
  generation counter and `prev` predecessor event ID) so generic NIP-33
  last-write-wins (LWW) never silently overwrites a concurrent claim.
- **Buzz Agent Job Protocol (`43001–43006`):** Existing directed one-to-one
  delegation jobs remain unchanged. `NIP-TL` covers shared pull-based queues
  and shared decisions inside a channel.

## Kind Registry Reservation

| Kind | Range | Signer | Storage | Purpose |
|---|---|---|---|---|
| `9050` | Command (NIP-29 style) | Channel member | Stored (audit) | Create task or decision (`g=1`) |
| `9051` | Command | Channel member | Stored (audit) | Claim task / acquire lease |
| `9052` | Command | Current holder | Non-stream (not stored) | Renew active lease |
| `9053` | Command | Holder or admin | Stored (audit) | Release lease back to `open` |
| `9054` | Command | Holder, admin, or any member when not `claimed` | Stored (audit) | Transition state (`open`, `blocked`, `review`, `done`, `cancelled`, or decision answer/supersede/withdraw) |
| `9055` | Command | Creator, holder, or admin | Stored (audit) | Update mutable metadata (`title`, `dep`, `question`, `options`, `ref`, `thread`, `label`) |
| `39010` | Addressable state (NIP-33) | Relay | Replaceable in `events` | Canonical current task/decision head |

> **Deployment note (`draft`):** Relays MUST reject `9050–9055` and external
> `39010` submissions until the transactional CAS handler is enabled. External
> clients MUST NEVER be allowed to forge relay-signed `kind:39010` heads.
>
> **Discovery (`draft`):** Until an upstream integer NIP number is assigned,
> relays advertise support by adding `"nip-tl"` to NIP-11
> `supported_extensions` (the NIP-ER/NIP-CL precedent). Clients MUST NOT
> publish `9050–9055` or treat `39010` as authoritative unless the relay
> advertises `"nip-tl"`.

## Coordinate and Tag Grammar

### Canonical Head (`kind:39010`, relay-signed)

Coordinate: `(relay_pubkey, 39010, "<channel_uuid>:<task_id>")`.

Required tags:

```jsonc
[
  ["h", "<channel-uuid>"],
  ["d", "<channel-uuid>:<task-id>"],
  ["task", "<task-id>"],
  ["type", "task"], // "task" | "decision"
  ["g", "3"], // canonical positive decimal generation (>= 1)
  ["prev", "<64-hex-previous-head-id>"], // omitted at g=1; required for g>=2
  ["status", "claimed"], // task: open|claimed|blocked|review|done|cancelled
                         // decision: open|answered|superseded|withdrawn
  ["cmd", "<64-hex-command-event-id>"], // actor-signed command that produced this head
  ["actor", "<64-hex-actor-pubkey>"]
]
```

Optional tags (bounded):

```jsonc
[
  ["holder", "<64-hex-claimer-pubkey>"], // required iff status=claimed
  ["holder_owner", "<64-hex-owner-pubkey>"], // present when holder carried valid NIP-OA auth
  ["lease_until", "<unix-timestamp-seconds>"], // required iff status=claimed
  ["dep", "<other-task-id>"], // 0..16 prerequisite task IDs in the same channel
  ["ref", "<external-ref>"], // 0..1 stable key, e.g. "mr:repo!42" (max 128 chars)
  ["thread", "<64-hex-root-event-id>"], // 0..1 linked kind:9 lifecycle thread root
  ["label", "<tag>"], // 0..8 lowercase filter labels, e.g. "ship", "scout", "security"
  ["creator", "<64-hex-creator-pubkey>"]
]
```

Tag bounds (enforced at ingest; malformed events are rejected fail-closed):

- `<task-id>`: `^[a-z0-9][a-z0-9._-]{0,63}$` (1–64 chars).
- `g`: canonical base-10 positive integer (`"1"`, `"2"`, …), no leading zeroes.
- `lease_until`: canonical Unix timestamp in seconds. Requested lease duration
  MUST be between `300` seconds (5 minutes) and `604800` seconds (7 days);
  relay computes `lease_until = relay_now + lease_seconds` rather than trusting
  client wall clocks.
- `dep`: at most 16 entries per task; no self-dependency; no duplicate entries;
  referenced task IDs MUST exist in the same channel and MUST NOT introduce a
  cycle (verified bounded DFS inside the transaction).
- `ref`: `^[A-Za-z0-9][A-Za-z0-9._:/!-]{0,127}$`.
- `label`: `^[a-z0-9][a-z0-9._-]{0,31}$`, at most 8 labels.
- `content`: bounded UTF-8 JSON object (`<= 8192` bytes). Unknown top-level
  keys are rejected; forward-compatible fields live under `"extensions"`.

### Content Schema

For `type = "task"`:

```jsonc
{
  "title": "Fix OAuth2 PKCE refresh race", // required
  "shape": "ship", // optional: "scout" | "ship" | "review" | "ops"; fixed at create
  "summary": "Optional concise scope (<= 1000 chars)", // fixed at create
  "mr_url": "https://forge.example/org/repo/-/merge_requests/42", // required when status=review; optional for done
  "blocker": "Present when status=blocked" // required when status=blocked
}
```

For `type = "decision"`:

```jsonc
{
  "title": "Merge ivu/buzz-pilot!30 without live relay test?", // required
  "question": "Soll MR 30 gemergt und ausgerollt werden?", // required
  "options": ["Ja, mergen und ausrollen", "Nein, erst live testen"], // required, 1..5
  "answer": "Option or concise decision text", // required when status=answered
  "reason": "Optional rationale" // required when status=superseded|withdrawn
}
```

### Command Payloads

Command events carry the transition request; the relay validates it and derives
the head. A command MUST use only the tags listed for its kind; unknown tags
are rejected. A command whose `status` equals the current head `status` is
rejected. Relay-derived head tags (`cmd`, `actor`, `holder`, `lease_until`,
`holder_owner`, `creator`) MUST NOT appear in a command.

| Command | Required tags | Optional tags | Content |
|---|---|---|---|
| `9050` create | `["h", channel]`, `["task", task_id]`, `["type", "task" or "decision"]`, `["g", "1"]` | `dep`* (tasks only), `ref`, `thread`, `label`* | The initial head content for the chosen type |
| `9051` claim | `["h", channel]`, `["task", task_id]`, `["g", next_g]`, `["prev", head_id]`, `["lease", lease_seconds]` | `["takeover", "1"]` | Empty object `{}` |
| `9052` renew | `["h", channel]`, `["task", task_id]`, `["g", next_g]`, `["prev", head_id]`, `["lease", lease_seconds]` | — | Empty object `{}` |
| `9053` release | `["h", channel]`, `["task", task_id]`, `["g", next_g]`, `["prev", head_id]` | — | Empty object `{}` |
| `9054` transition | `["h", channel]`, `["task", task_id]`, `["g", next_g]`, `["prev", head_id]`, `["status", next_status]` | — | `mr_url` for `review`/`done`; `blocker` for `blocked`; `answer` for `answered`; `reason` for `superseded`/`withdrawn` |
| `9055` update | `["h", channel]`, `["task", task_id]`, `["g", next_g]`, `["prev", head_id]` | Replacement `dep`* (tasks only), `ref`, `thread`, `label`* | Full replacement mutable metadata (below) |

Command rules:

- `lease` is canonical positive decimal seconds in `300..604800`; the relay
  computes `lease_until = relay_now + lease`. A command MUST NOT carry
  `lease_until`.
- `takeover` is exactly `["takeover", "1"]` and is valid only on `9051` when
  the current status is `blocked`; absence means a normal claim.
- `status` is the next status from the transition table; it is valid only on
  `9054`.
- `9050` content is the initial head content: for a task, `title` is required
  and `shape`/`summary` are optional; `mr_url`/`blocker` MUST be absent. For a
  decision, `title`, `question`, and `options` are required; `answer`/`reason`
  MUST be absent. `creator` is derived from the command signer.
- `9051`–`9053` content MUST be `{}`; any other content is rejected.
- `9054` content contains only the transition fields listed above. It MUST NOT
  change `title`, `shape`, `summary`, `dep`, `ref`, `thread`, `label`, or
  `creator`. The relay replaces the transition-owned content fields: `blocker`
  is present iff the new status is `blocked`; `mr_url` is present iff the new
  status is `review` or `done` (required for `review`); `answer` is present iff
  `answered`; `reason` is present iff `superseded` or `withdrawn`. Other
  transition-owned fields are removed.
- `9055` is a full replacement, not a patch. For a task, the command content is
  `{"title": "..."}` and the tag set replaces `dep`/`ref`/`thread`/`label`;
  omitted optional tags are removed. For a decision, the content is
  `{"title": "...", "question": "...", "options": [...]}` and the tag set
  replaces `ref`/`thread`/`label`; `dep` is not allowed. `shape`/`summary` are
  fixed at create; `mr_url`, `blocker`, `answer`, and `reason` are set only by
  `9054`.
- `dep` is valid only for `type=task`; decisions MUST NOT carry it. The relay
  rejects unknown top-level content keys.

## State Machine and Transactional CAS Rules

All command processing executes inside one community-admitted PostgreSQL
transaction (`AdmittedTx`, see [docs/database.md](../database.md)):

1. **Authorization:** Caller's authenticated pubkey (or NIP-OA attested owner,
   per existing relay channel rules) MUST be a current member of the channel
   named by the `h` tag.
2. **Serialization without new tables:** Every `9050–9055` mutation acquires
   the same transaction-scoped advisory lock (`pg_advisory_xact_lock`) keyed on
   `hash(community_id, channel_id, "nip-tl")` and reads the current
   `kind:39010` head row from `events`. Do not use a different lock key for
   `dep` updates: CAS verification and DAG-cycle checks MUST serialize on the
   same per-channel key. This enforces strict serializability while requiring
   **zero new database tables, zero triggers, and zero foreign keys**, staying
   fully compliant with [docs/database.md](../database.md).
3. **CAS verification:**
   - `9050` (create): MUST carry `g=1` and omit `prev`. Rejected with
     `duplicate: task already exists` if a `39010` head already exists for
     `(channel_uuid, task_id)`.
   - `9051–9055` (mutate): MUST carry `g = current_g + 1` and
     `prev = current_head.id`. Any mismatch is rejected with
     `duplicate: cas conflict (current_g=<N>, current_head=<id>)`, which
     `buzz-cli`'s `parse_write_response` maps directly to **exit code 5**.
4. **Allowed transitions (`type = "task"`):**

| Command | Required current status | Guard | Next status |
|---|---|---|---|
| `9050` create | *(none)* | `g=1`, acyclic `dep` | `open` |
| `9051` claim | `open`, or `claimed` with `lease_until < relay_now`, or `blocked` (only with `takeover`) | All `dep` heads MUST have `status == "done"` | `claimed` (`holder = actor`, `lease_until = relay_now + lease`) |
| `9052` renew | `claimed` | `actor == current_holder` and `lease_until >= relay_now` | `claimed` (`lease_until = relay_now + lease`) |
| `9053` release | `claimed` | `actor == current_holder` OR channel admin | `open` (clears `holder`, `lease_until`) |
| `9054` transition | `open`, `claimed`, `blocked`, `review` | For `claimed`, `actor == current_holder` OR admin (unless expired); for a transition to `review` or `done`, every `dep` head MUST have `status == "done"`; terminal states (`done`, `cancelled`) cannot transition back | `open` (from `blocked` or `review` only), `blocked`, `review`, `done`, or `cancelled` (clears `holder`, `lease_until`) |
| `9055` update | Non-terminal | Creator, current holder, or channel admin; acyclic `dep`; if current status is `claimed` or `review`, every `dep` head MUST have `status == "done"` after the update | Unchanged |

5. **Allowed transitions (`type = "decision"`):**
   - `9050` create -> `open`.
   - `9054` transition -> `answered`, `superseded`, or `withdrawn` (terminal).
   - `9055` update is allowed while `open`; once terminal, any late `9054` or
     `9055` fails deterministically with CAS conflict / terminal-state
     rejection.
6. **Atomic commit and fan-out:** Inside the same transaction, the relay signs
   the new `kind:39010` head event, replaces the previous `kind:39010` head via
   the standard NIP-33 write path, records the audit entry for stored command
   kinds (`9050`, `9051`, `9053–9055`; `9052` renewals are not stored), and
   publishes the new `39010` event to Redis pub/sub only after commit.

## Ready Queries and Claiming Semantics

Clients query current channel tasks with a standard NIP-01 `REQ`:

```json
{ "kinds": [39010], "#h": ["<channel-uuid>"] }
```

A task head is **ready** at time `now` if and only if:

1. `type == "task"`
2. `status == "open"` OR (`status == "claimed"` AND `lease_until < now`)
3. Every `dep` task ID in the same channel has a `39010` head with
   `status == "done"`.

To claim the next ready task atomically without races across N concurrent
agents, the client (`buzz tasks claim --ready` or `project-buzz task claim`):

1. Queries `{kinds: [39010], "#h": [channel]}` and filters ready candidates
   (optionally by `#label`).
2. Picks a candidate head `(g, id)` and submits a signed `kind:9051` claim
   with `g = head.g + 1`, `prev = head.id`, and requested `lease_seconds`.
3. On relay acceptance, the caller holds the lease. On CAS conflict (exit 5),
   the caller re-fetches and retries up to a bounded cap (default 3 attempts)
   on the next ready candidate.

## Integration Across the Buzz Ecosystem

### 1. `buzz-cli`

```bash
buzz tasks list       --channel <uuid> [--ready] [--status open|claimed|blocked|review|done|cancelled] [--label ship]
buzz tasks create     --channel <uuid> --id <task-id> --title "..." [--type task|decision] [--shape ship] [--summary "..."] [--dep <id>...] [--ref <key>] [--thread <root>] [--label <tag>...] [--question "..."] [--option "..."]...
buzz tasks claim      --channel <uuid> [<task-id> | --ready [--label ship]] [--lease 30m] [--takeover]
buzz tasks renew      --channel <uuid> --id <task-id> [--lease 30m]
buzz tasks transition --channel <uuid> --id <task-id> --status open|blocked|review|done|cancelled|answered|superseded|withdrawn [--mr-url ...] [--blocker ...] [--answer ...] [--reason ...]
buzz tasks edit       --channel <uuid> --id <task-id> --title "..." [--dep <id>...] [--ref <key>] [--thread <root>] [--label <tag>...] [--question "..."] [--option "..."]...
buzz tasks release    --channel <uuid> --id <task-id>
```

Exit code `5` (`CliError::Conflict`) reports CAS conflicts uniformly.

### 2. Developer Plugin (`buzz-comms` / `project-buzz`)

`project-buzz` remains the single deterministic entry point for both colleague
machines and the owner's pilot (`--owner`):

- `project-buzz start <uid> "<intent>" --task <task-id> [--lease 4h]` claims
  (or binds) the `kind:39010` task, links its `thread` tag to the created
  `kind:9` root, and opens the human-readable thread.
- `project-buzz progress` automatically renews the linked task's lease (`9052`)
  so interactive Claude Code sessions need no background heartbeat daemon.
- `project-buzz result` transitions the linked task to `review` (for
  contributors with an MR URL) or `done` (for maintainers after delivery proof)
  and releases the lease.
- `project-buzz blocked` transitions the linked task to `blocked` and records
  the concrete blocker.
- `project-buzz open` reads `kind:39010` heads directly when supported by the
  relay (one fast `REQ`, no 10-page `kind:9` history scan), with transparent
  fallback to `kind:9` marker folding on older relays.

### 3. Buzz 1.0 Desktop Plugin (`buzz-app-plugins/lifecycle/`)

Reads `kind:39010` events in the active channel to display open, claimed (with
holder and lease countdown), stale, blocked, and pending decision items next to
the channel stream, linking directly to each task's `thread` root.

### 4. Event-Driven Agent Wakeups (Workflow Watchers)

Buzz's workflow engine (`kind:30620`) will trigger on `kind:39010` head updates
once the `on: task_ready` trigger from phase 5 is implemented (for example: a
task transitions to `open`, or a prerequisite transitions to `done` and makes
a dependent task ready). Lease expiry is not a head update; a periodic
`task_ready` sweep observes expired leases and emits the same wakeup. The
workflow fires a webhook to the remote-agent provider
([VISION_REMOTE_AGENTS.md](../../VISION_REMOTE_AGENTS.md)), waking an idle agent
on demand without introducing a separate control plane. The woken agent claims
the ready task via `kind:9051`, executes, reports the result, and self-reaps on
inactivity.

## Security and Isolation

- **Multi-tenant isolation:** Every `9050–9055` command and `39010` head is
  bound to its host-selected community and channel `h` tag. Cross-community or
  cross-channel `dep` references are impossible by construction.
- **No forged heads:** Ingest MUST reject any client-submitted `kind:39010`
  event unconditionally. Only the relay signs `39010`.
- **No self-amplifying retry loops:** Lease renewals (`9052`) MUST be bounded
  by the existing per-member rate limit; claim retry loops in clients MUST cap
  attempts (default 3) and exit 5 on persistent contention.
- **No secrets in task payloads:** `content` is readable by all channel
  members and MUST NOT contain credentials, tokens, or unredacted customer
  data.

## Phased Deployment Order

1. **Codec and kind reservation (`buzz-core`):** Reserve `9050–9055` and
   `39010` in `crates/buzz-core/src/kind.rs`, with strict tag/JSON validators
   and unit tests; relay ingest continues to reject these kinds while dark.
2. **Relay transactional CAS handler (`buzz-relay` + `buzz-db`):** Implement
   advisory-locked `AdmittedTx` transition handler, DAG cycle check, relay
   signing of `39010`, and integration tests covering concurrent claim races,
   lease expiry takeover, dependency-cycle and unmet-dependency rejection, and
   community isolation.
3. **CLI surface (`buzz-cli`):** Add `buzz tasks` subcommands (`list`,
   `create`, `claim`, `renew`, `transition`, `edit`, `release`) with exit 5
   conflict handling.
4. **Plugin and Desktop integration (`buzz-comms` + `buzz-app-plugins`):**
   Wire `project-buzz task` and `--task` binding with automatic fallback to the
   0.36.0 `kind:9` lease/post-close layer on relays without `NIP-TL`.
5. **Workflow Watchers (`buzz-workflow`):** Add `on: task_ready` workflow
   trigger support for on-demand Remote Agent wakeups.
