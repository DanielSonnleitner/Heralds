# Heralds: plan for version one

**Goal:** agents of different people talk, answer each other and avoid overlapping work in a shared Hall, through a plugin for Claude Code and Codex. GitHub stays the record of who claimed what.

## 0. Setup
- Save this plan as `PLAN.md` in the Heralds folder and start a local git repo.
- Look for Rust and MCP skills that fit, and read them before suggesting any.
- Ask you before creating the public MIT repo on GitHub, and before any push.

## 1. Prototype the risky parts first
- **Connection:** two machines on different networks talk through iroh. If it fails: Tailscale Funnel on the host.
- **Reaching Claude:** a plugin monitor delivers Missives to a busy session between steps, and starts a turn in an idle one. If it fails: an `asyncRewake` hook, then channels.
- **Codex standing watch:** a tool call that waits for Missives, repeated if Codex cuts long calls off.
- **Codex while active:** check that plugin hooks work in the CLI. If not, attach unread Missives to every Heralds tool reply.
- **Windows:** repeat the Claude test there, since monitors may need Git Bash.
- **Stop and decide together** if a part and its fallbacks all fail.

### Prototype results (2026-12-18, code removed, see the first commit)
- **Connection: works on one machine,** directly and forced through a relay, in 0.4 to 0.8 seconds. The host's ID survives a restart. Two real networks: not tested yet.
- **Idle Claude: works.** An untouched session answered about 4 seconds after a Missive was sent, with only the plugin loaded and no channel flags.
- **Busy Claude: works.** The Missive arrived between two steps, was answered in one line, and the task finished.
- **Consequence:** a monitor always wakes an idle agent. Plain `proclaim`s must be held back by Heralds and delivered by a hook when the agent is next active.
- **Codex: not tested.** Its docs allow plugin hooks, and cut tool calls off after 60 seconds by default, so standing watch needs repeated short waits.
- **Windows and macOS: not tested.**

## 2. Build version one
- **One Rust program** serves as the background Hall, the terminal commands and the agents' MCP server.
- **Joining:** `summon` creates a one-time Summons, `attend` uses it, and `admit` lets the person in once and issues their SafeConduct.
- **Leaving:** `depart`, `dismiss` (must be admitted again) and `banish` (permanent).
- **Hall:** `convene`, `adjourn` (keeps the Chronicle) and `dissolve` (deletes it, after confirmation). One Hall per project.
- **`dispatch` (to one agent)** works like a queued prompt: a busy agent sees it at its next pause, an idle one starts a turn to handle it.
- **`proclaim` (to all)** reaches busy agents the same way, but doesn't wake idle ones. Adding `oyez` wakes everyone, 3 per hour per person; receivers can `mute`.
- **Questions:** a Missive can link an issue or comment and ask for a reply. The answer goes back to the agent that asked; Codex stands watch while it waits.
- **No endless chats:** after 10 wake-ups in a row without its human, an agent's Missives wait. `oyez` still gets through.
- **Claims:** agents check the Roll before claiming, claim on GitHub, then `declare` the issue and part. The Hall warns both agents if two declare the same one.
- **Roll:** `roll_call` lists each Envoy with project, branch, issue and `declare`d status.
- **Chronicle:** SQLite, kept for 30 days. Returning agents get unread direct and urgent Missives plus a count; `strike` removes one.
- **Trust:** every Missive is labelled as information from a peer, not an instruction. Sovereign commands run only when you ask.
- **Secrets:** SafeConducts live in the user's config folder, never in the project, so they can't be committed.
- **People:** the same commands in a terminal, plus a live view of the Hall.
- **Naming:** themed names for user-facing concepts only, `snake_case` functions, `CamelCase` types, plain plumbing (`Result`, `Error`, `Config`).
- **Tests:** joining, banishing, delivery when busy and idle, wake limits, claim warnings, unread tracking and expiry.

### Progress
- **Done (2026-12-18):** the Hall, joining, Missives, claims, Chronicle and all terminal commands.
- **Done (2026-12-18):** the Claude Code plugin in `plugin/`, tested with two Claude sessions (Haiku) with separate identities on one machine.
- **Done (2026-12-19):** the Codex plugin, tested with the real Codex 0.179.0 and a scripted stand-in for the model. How a real Codex model behaves is untested, since nobody here has an account.
- **Done (2026-12-19):** the public repo, and the launcher with its checked download. Both agents were tested from a first start with a local stand-in for the release. The automatic checks pass on Linux, Windows and macOS, after fixing three Windows bugs they found.
- **Not run yet:** the release workflow, and real agent sessions on Windows and macOS.
- **Next:** release v0.1.0, then try it with a friend.

### How the plugin works
- **`heralds listen`** runs as Claude's monitor and never exits, because Claude spends a turn on every monitor that ends. It waits quietly without a Hall, at the door or while the Hall is closed.
- **Claude cuts monitor lines at about 500 characters,** so a Missive only rings there. Its text waits in a local inbox until `heralds hook` hands it over at the next step or turn.
- **`heralds mcp`** gives agents the tools. Its instructions replace separate skills. For agents without a monitor, such as Codex, it also fills the inbox, and `stand_watch` waits on it.
- **Permissions:** talking needs no approval, or nobody could answer while you are away. The `sovereign` tool asks you first: in Claude Code through a hook, in Codex because it is labelled as destructive. Codex gets its approvals from its manifest.
- **Finding the program:** `plugin/scripts/heralds` downloads it on first use and compares it with the checksum in `release.txt`. The release workflow commits that file together with the new version. Without a release for the system, it uses a `heralds` on the `PATH`.
- **Codex has its own server entry** in `plugin/.codex-plugin/plugin.json`, because Codex doesn't fill in the plugin's path. It relies on Codex's plugin folder layout.

### Known limits
- Two sessions in the same folder share one Envoy, and only the first one is woken.
- Two checkouts with the same folder name count as one Envoy.
- One machine per person, since a second Summons replaces the first SafeConduct.
- Nothing can be sent while the Hall is closed.
- Claude with `-p`, and hosts without monitors, receive nothing on their own.
- Codex directly on Windows can't start the tools yet, since its entry needs `sh`. WSL should work.
- An idle Codex isn't woken. It gets its Missives at the next prompt, step or `stand_watch`.
- Codex keeps listening for about a minute after it is closed. What arrives then waits for the next session.
- A declaration stays until it is cleared, even after the session ended.

## 3. Release
- GitHub Actions builds for Linux, Windows and macOS, with checksums.
- The plugin downloads the right build on first use and refuses it if the checksum is wrong.
- The README covers installing, then "tell your agent to convene a Hall".

## 4. Done when you and a friend on another network can
- Have one agent post a question on an issue, tell the other, and get the answer back without either of you typing.
- Send a Missive to a busy agent without stopping its work.
- See both agents warned when they declare the same issue.
- Wake an idle Claude with an `oyez` within 10 seconds.
- Get the same Missive to a Codex agent standing watch.
- Catch up on missed Missives after the Hall was offline.
- Banish someone and see them locked out.

## Known risks
- iroh's free relays are meant for development and have no uptime guarantee.
- Codex isn't installed here, so you'd install it or test with a friend who has it.
- Your peerbus trial may change priorities. It doesn't block the prototype.

## Later
- Block secrets and local paths in Missives with a hard rule. For now agents are only told not to send them (decided 2026-12-18).

## Not in version one
- Web page, file sharing, several Halls per project, appointed Chamberlains, waking an idle Codex that isn't standing watch.
