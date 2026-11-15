# Approvals and permissions in OpenBot (CopilotKit/OpenBot)

Read-only analysis, 2026-11-15. Same clones as `skills-openbot.md`.

| Tag | What | Root |
| --- | --- | --- |
| HEAD | `93e1d5d`, version 1.0.3 plus Unreleased. No server source. | `<analysis workspace>/refs/OpenBot` |
| OLD | `b6932d3`, version 0.0.15. Has `server/`. | `<analysis workspace>/refs/OpenBot-b6932d3` |

Paths without a tag are HEAD. "Contract" means `api/` or `shared/`. "OLD server" means source at `b6932d3`. "Docs" and "changelog" describe the closed HEAD server.

## Summary

**The approvals server is entirely closed.** Approvals arrived in 0.1.0 (`CHANGELOG.md:4407-4408`), after OLD. OLD has no approvals module and no approvals table. It has three things that survive at HEAD: per-Bot grants, an administrator's allow/deny policy written in CEL (the Common Expression Language), and an `ask_person` tool. Everything below about asking a person at the moment of use comes from the contract, `docs/approvals.md`, the changelog, constants in `shared/`, and the app. The server files those sources name (`server/src/approvals/policy.ts`, `service.ts`, `store.ts`, `resume-sweep.ts`, `decision-waits.ts`, `toolkit/native-approval.ts`) are not public.

The design at HEAD in one paragraph: a central gate on the server, not the tool's code, decides whether a call runs, is refused, asks, or is handed to the person. An approval belongs to exactly one person, the one on whose authority the run acts, and only that person may answer it. The answers are allow once, allow for this conversation, always allow, or deny. Remembered answers are keyed by Bot, tool, effect, target and account. Grants, boundaries and approvals are separate layers checked in a fixed order.

---

## 1. What can require approval

**Seven controls, in order (contract).** `shared/what-if.ts:102-109` and `api/openapi/approvals.yaml:3949-3959` name them: `grant`, `app_allowlist`, `capabilities`, `network`, `boundaries`, `safety`, `approvals`. The first five refuse. The last two ask a person or hand the action to them. Outcomes are `allowed`, `refused`, `asks`, `hands_off` (`approvals.yaml:3960-3966`).

**What asks, in order, first answer wins (docs, `docs/approvals.md:3-15`).**

1. **Kinds of action.** Seven kinds are recognised by name and ask "whatever a person's own switch says": `deleting`, `sending`, `sharing`, `publishing`, `payments`, `credentials`, `security_settings` (`approvals.yaml:2504-2516`). Recognition is by the first verb of an app tool's name, a button's label, a tool its app marks destructive (MCP `destructiveHint`, and the brokers' equivalents), or an email address in a call's recipients (`docs/approvals.md:36-43, 78-95`).
2. **Rules.** The organization's, the person's own, and what the person allowed for this conversation. "The strictest one that matches wins."
3. **Auto-review.** A model reads the action and decides whether it is safe to run without asking. A person may turn it on; the organization may force it (`enforceAutoReview`, `approvals.yaml:3171-3173`). An administrator may add written guidance for the reviewer (`approvals.yaml:1240-1335`).
4. **Extra vigilant.** A per-person switch, off by default, that asks before every change that is not a read (`app/src/components/approvals/ask-first-copy.ts:31-34`; `ApprovalPreferences.enabled`, `approvals.yaml:2782-2784`).

Two exceptions override the list. A task started from a check-in "asks before every change, whatever the above says" (`docs/approvals.md:15`). A password typed into a website is always handed to the person (`docs/approvals.md:47-50`).

**Defaults (docs).** Reads and ordinary changes do not ask. The seven kinds ask. A Bot's own computer is "its scratch space" and does not ask. A folder on the person's own computer asks before every edit or command (`docs/approvals.md:97-107`).

**A rule (contract, `approvals.yaml:2807-2840`).** Four patterns and a behaviour: `botId`, `toolRef`, `effect`, `scope`, each "an exact value, or a pattern where * matches anything, so mcp/gmail/* names every Gmail tool". Behaviours are `allow`, `pre_approved` ("takes it only when the person asked for that exact action in the request"), `ask`, `hand_off` (`approvals.yaml:2525-2532`). A person's rule also carries `account` and `kind` (`approvals.yaml:2883-2892`).

**Where each rule lives and who changes it.**

| Level | What | Who changes it | Contract |
| --- | --- | --- | --- |
| Organization | Per-kind policy: `open` (default), `ask` (allow once and deny only), `hand_off` | Administrator | `approvals.yaml:2517-2524, 3145-3182` |
| Organization | Team rules; they "come ahead of a person's own rules" | Administrator | `approvals.yaml:859-1014` |
| Organization | `customRulesEnabled`, `enforceAutoReview`, `hostCommandsCap` | Administrator | `approvals.yaml:3166-3182` |
| Person | Own rules, `enabled`, `autoReview`, `hostCommands` | The person only; needs the Custom rules permission | `approvals.yaml:258-514` |
| Person and conversation | Conversation grants | The person only | `approvals.yaml:549-596` |
| Bot, tool, app | Not a level of their own. They are fields a rule matches on. | | |

**The policy language (OLD server, and HEAD contract).** CEL is used only for **boundaries**, the administrator's hard allow/deny rules. It never asks; it permits or refuses.

- OLD `server/src/computer/policy.ts:22-35`: a policy is `mode` (`enforce` or `dry-run`), a `deny` list and an `allow` list of CEL expressions. Deny is evaluated first; then any true allow permits; otherwise the action is refused (`policy.ts:293-342`).
- A rule can read `tool.name`, `bot.id`, `actor.id`, `page`, `element`, `key`, `intent`, `file`, `mcp.server`, `mcp.tool`, `mcp.effect`, `command`, and `initiator.kind` / `initiator.id` (OLD `policy.ts:45-174`; same list in `docs/architecture.md:54-71`).
- It fails closed: a broken deny rule denies, a broken allow rule does not permit, a non-boolean result is a broken rule (OLD `policy.ts:234-283`). An absent policy denies everything; the shipped default is `deny: []`, `allow: ["true"]` (`docs/architecture.md:73-79`).
- `dry-run` records what would be refused and lets it through (OLD `policy.ts:24-30`).
- HEAD keeps this as `Boundaries` (`approvals.yaml:3691-3748`), with translate-from-English and replay-over-history endpoints (`approvals.yaml:1637, 1698`).

**Capabilities (contract).** Twelve permission switches such as `useBots`, `customRules`, `ownerApps`, `teamBots`, set per organization, role and directory group (`api/openapi/admin-settings.yaml:1243-1283`).

---

## 2. Who is asked and who may answer

**One person, and only that person (contract).** Every approval lives under `/people/{personId}/approvals`. "Only the person themselves may decide it." (`approvals.yaml:63-71`). Another person's attempt is refused with "Only they can see or answer what their Bots are waiting on." (`approvals.yaml:4612-4630`). The per-Bot waiting list says "nobody else, an administrator included, may read it" (`api/openapi/bots.yaml:1031-1042`).

**Which person.** The one whose authority the run carries.

- A chat turn: the person who sent the message.
- A routine: its creator. "A routine runs as the person who created it, not as the Bot and not as an administrator." (`docs/routines.md:184-187`).
- A hand-off to another Bot: "The second Bot runs as the same person" (`docs/architecture.md:258-259`). A question asked during a hand-off belongs to the conversation of the Bot that handed on (`approvals.yaml:2711-2715`).
- A subagent: it "never waits on the person: an action that needs approval is handed back, and the Bot asks in the conversation" (`CHANGELOG.md:2913-2914`, 0.3.0).

**Self-approval.** The requester is the Bot, not a person. The person approves actions their own run is about to take, so there is no separation between "asker" and "approver". No second person is ever involved in an action approval.

**Administrators** do not answer action approvals. They act through rules and settings, and they decide three other kinds of request: a Bot's use of a shared app account (`approvals.yaml:1979-2130`), a request for an app (`api/openapi/bot-grants.yaml:639-868`), and sharing a learned skill.

**Shared conversations.** A group conversation can hold several Bots and several people (`api/openapi/conversations.yaml:536-542, 579-582`). Each caller has "The caller's own thread in the conversation, which its messages, approvals and reactions name" (`conversations.yaml:1721-1722`), and each Bot has its own thread (`docs/architecture.md:189`). So an approval still belongs to one person, the one whose turn raised it. The public sources say nothing more about approvals in a multi-person group, including whether other members see the card.

**Where the person is reached (changelog).** In the conversation, on the Needs you list, and outside the app: "Its questions and approval requests reach the person who owns the conversation in Slack or Microsoft Teams (through OpenTag), by text message or by push, and the conversation resumes when they answer" (`CHANGELOG.md:4401-4404`, 0.1.0).

**`ask_person` (OLD server).** A tool on every run, "NOT GATED ON A GRANT" (OLD `server/src/agents/escalation.ts:77`). Who "a person" is, is a route the deployment supplies; the shipped route is "the person in this conversation" (OLD `escalation.ts:14-18, 58-60`).

---

## 3. What an approval covers

**The answers (contract, `approvals.yaml:2488-2496`; docs, `docs/approvals.md:19-24`).**

| Answer | Covers | Stored as |
| --- | --- | --- |
| `allow_once` | This call. | Nothing remembered. |
| `allow_conversation` | "the same Bot, the same tool, the same place and the same account" in this conversation. "It doesn't reach another conversation, another Bot or another tool." | A `ConversationGrant`: `threadId`, `botId`, `toolRef`, `effect`, `scope`, `account`, `kind` (`approvals.yaml:2952-2979`); table `approval_conversation_grants` (`CHANGELOG.md:705-707`) |
| `allow_always` | The same action anywhere. | A rule of the person's own, listed in Settings → Approvals |
| `deny` | The Bot is told the person said no. | The decision on the request |
| `handled` | For a hand-off: the person did it themselves. | The decision on the request |

**Revoking.** A conversation grant ends when the person turns it off (`DELETE .../conversation-grants/{id}`, `approvals.yaml:596`) or deletes the conversation. A rule is removed with `deletePersonApprovalRule` (`approvals.yaml:514`). Resetting a Bot deletes "the approvals they gave it" (`bots.yaml:880-884`).

**What invalidates a remembered allow.**

- The organization sets the kind to `ask`: "What members allowed before for that kind stops applying." (`docs/approvals.md:63`).
- A team rule that asks or hands off "beats anything a member allowed, saved or for the conversation"; turning personal rules off turns off conversation answers too (`docs/approvals.md:66-68`).
- A second account: "Once you connect a second account of an app, your own rules that let Bots act on that app without asking stop applying, so Bots ask again for each account." (`CHANGELOG.md:1163-1165`, 1.0.0).
- A check just before the action runs: "The rule that allowed this was removed before it ran." (`shared/approval-outcomes.ts:79-85`).

**An allow does not widen to a sensitive kind.** "An allow reaches a kind of action only when it was given on that kind's card. 'Always allow here' on an ordinary click on a site does not let the Bot press that site's Send or Place your order button" (`docs/approvals.md:29-32`).

**When no standing answer is offered (contract, `shared/standing-rule.ts:21-30`).** For a task started from a check-in, a kind the organization closed, and a hand-off. The server refuses such an answer too (`approvals.yaml:4664-4672`).

---

## 4. Grants versus approvals

**A grant says what a Bot may use at all; an approval is asked at the moment of use, and only for what was granted.**

- OLD server, one call path (`server/src/plugins/store.ts:6863-7190`): grant check (`:6887`), then the boundary policy (`:6999`), then an inspection of the arguments for credential material (`:7085`), then the credential lookup and the call (`:7125`). "The grant is checked first because a tool this Bot was never given should not reach the policy engine, the vault or the network." (OLD `store.ts:6860-6861`). A missing grant row is a refusal (OLD `store.ts:6843-6852`).
- HEAD adds the approval gate after the boundaries (section 1). A grant is `action:<app>:<action>`, `skill:<slug>` or `bot:<id>` (`bot-grants.yaml:251-262`). An administrator grants app actions; a Bot's owner may give an app only where an administrator opened it to owners (`docs/architecture.md:330`).

**Whose account a call uses (contract and docs).** An app's account is `personal`, `shared` or `deployment` (`bot-grants.yaml:1326-1330`).

- **Personal app:** the call uses the account of whoever asked. OLD server: `reachedAsFor(access, actorId)` and the audit field `reachedAs` (OLD `store.ts:846-849, 7021`). A routine uses its creator's.
- **A Bot published to teammates (Team Bot):** for an app an administrator granted, the owner's own account when the owner connected it, "for everyone it is published to, triggers included", otherwise the asker's own "with their consent". An app the owner gave the Bot themselves "always uses the asker's own account, so publishing a Bot never hands teammates the owner's account" (`docs/coworkers.md:67-72`). The contract exposes this as `accountHolder: you | owner` and `asksFirst` (`bot-grants.yaml:1373-1386`).
- **Shared app:** one team account connected by an administrator. Who may use it through each Bot is a separate approval of an audience: `owner`, `people` (named people and groups) or `team`, plus whether runs started by outside input are covered (`approvals.yaml:4292-4327`). "Every call is checked against that, including runs handed on from another Bot, which are judged by what started the first run." If the owner later widens the Bot, shared calls are refused until an administrator approves the wider audience (`docs/plugins/composio.md:511-531`). Making an app Shared also adds a team rule that asks before any write (`composio.md:533-534`).

The public sources do not say who is asked when a teammate's run on a Team Bot uses the owner's account. The contract only guarantees that the approval belongs to one person.

**Credentials** are never part of an approval. The Bot never sees a sign-in; rules and conversation grants are keyed by account so an allow for one account does not cover another.

---

## 5. Mechanics

**Storing and resuming (contract).**

- A run that must wait ends on an AG-UI interrupt whose `metadata` carries the key `openbotWaiting` (`shared/waiting.ts:1-12`). The server raises it for an approval, a question or a sign-in, and "the server answers every one of them itself".
- The browser must never resume such an interrupt. The app drops them before sending the next message, because a replayed interrupt otherwise blocks it with "Thread has 1 pending interrupt(s) not addressed by resume" (`app/src/lib/copilot/server-owned-interrupts.ts:16-36`).
- The stored request has a status: `pending`, then `approved` or `denied`, then `consumed` (started), then `completed` (`approvals.yaml:2497-2503`). It records the Bot, tool, effect, target, thread, tool call id, masked arguments, account, and why it asks: `behaviour`, `source` (`safety`, `team_rule`, `personal_rule`, `auto_review`, `default`, `person_declined`, `conversation`, `task`) and `reason` (`approvals.yaml:2539-2596`).
- "An allowed action runs once and its conversation carries on." If carrying on fails, `left` holds whether the action was done and the answer the Bot never received (`approvals.yaml:2604-2617`).
- A card in the conversation and the row on the Needs you list are the same request, "so a decision made in either place is the one decision" (`app/src/components/approvals/inline-approval.tsx:16-22`).

**What the model is told (contract, `shared/approval-outcomes.ts`).**

- Denied (`:22-23`): "The person declined this action when you asked for their approval, so it was not done. This was their decision, not a policy or a boundary. Do not try this action, or anything equivalent, again in this conversation unless the person asks you to in words; tell them you did not do it because they declined."
- Retried while waiting (`:25-26`): no second request is opened.
- Done by the person (`:52-53`): "Do not repeat it; continue from what they have done."
- Started, outcome unknown (`:58-59`): "It was not repeated. Check whether it happened before asking the person again."
- Sibling calls in the same step (`:67-69`): not run, because "the turn stopped before this step to wait for the person on another step asked for at the same time."
- Withdrawn (`:40-45`): when the person turns asking off or saves a rule that now allows it. The API closes such waiting requests and carries their conversations on (`approvals.yaml:298, 396` descriptions).

The same file maps each sentence to different words for the person (`:92-122`), so a person never reads the instructions written for the model.

**Timeouts and expiry.** None is stated for an action approval or a question. The list returns what waits plus "the recent ones already decided ... up to the last hundred" (`approvals.yaml:15-19`). The only stated limit is the desktop folder chooser: "up to two minutes" (`approvals.yaml:2264` description; OLD `server/src/host-access/broker.ts:45, 156`).

**Needs you (contract).** `listBotAttention` returns, per Bot, "its questions, approvals, stalled handoffs, check-in items and tasks waiting on them" (`bots.yaml:1031-1042`). A Bot's own approval, choice and form cards count too (`shared/decision-tools.ts:1-17`). Notification kinds are `reply`, `question`, `approval`, `attention` (`api/openapi/notifications.yaml:939-941`). There is no realtime event for approvals in `api/asyncapi.yaml`.

**Audit events (contract, `shared/audit-words.ts:191-197`).** `approval.evaluated`, `approval.person_decided`, `approval.withdrawn`, `approval.rule_changed`, `approval.rules_translated`, `approval.guidance_changed`, `approval.settings_changed`. A person's denial is recorded as the action's own refusal (`computer.action_refused` or `mcp.call_rejected`) (`CHANGELOG.md:1670-1672`). Every row carries whose authority the run used and what started it: `person`, `deployment`, `routine`, `responsibility`, `memory` or `handoff`, signed into the run (`docs/architecture.md:103-131`). OLD wrote the decision before the call and the outcome after it (OLD `store.ts:6858-6861, 7110-7123`).

**Telling the model who asks (contract).** Bots are told the platform asks, "So do not ask them first, in words or with an approval card of your own: take the step, and they are asked once, by OpenBot." (`shared/bot-prompt.ts:417-428`). A destructive tool's description gets a note saying the same (`:802-803`). A remote Bot is told its own tools "are not covered: ask before one of those does something that cannot be undone" (`:440-447`).

---

## 6. History

| Version | Line | What changed and why |
| --- | --- | --- |
| 0.0.5 | 7444-7452 | Boundaries can be replayed over history before saving. "A boundary was written blind ... and learned what it actually matches from the refusals it produced in production." |
| 0.0.6 | 6785-6792 | Dry-run did not record refused connector calls, so "A rule about `mcp.server` ... looked inert, and enforcing it started refusing Bots with nothing in the trail to have warned anybody." |
| 0.0.11 | 5443-5452 | Rules can read what started a run, because "`actor.id` cannot tell a scheduled run at three in the morning from the same person typing." |
| 0.1.0 | 4407-4408 | "Approvals become one personal flow across the browser, connected apps, shell, files, the host and remote Bots, with custom rules, auto-review and host command modes". |
| 0.2.0 | 4001-4006 | Desktop: "Always allow in this folder" now covers only read-only commands; a command that can change files "shows the prompt every time". |
| 0.2.0 | 4045-4051 | Shared app accounts, approved per Bot and "checked on every call". |
| 0.3.0 | 2739-2742 | Default flipped: "**Ordinary changes run without asking.**" |
| 0.3.0 | 2787-2791 | **Tightening.** Deleting, sending, sharing and posting ask "whatever Ask before making changes, a rule or Auto-review says. The card offers Allow once or Deny: Always allow is not offered, and the server refuses one." Saved Always-allow rules for these stopped applying (`:2550-2552`). |
| 0.3.0 | 3593-3608 | False positives in name matching: "A CRM note about a customer's purchase orders, or a source field reading 'Business Wire', was stopped as moving money". Refunds "used to pass straight through". |
| 0.3.0 | 3679-3684 | The card "used to appear only on the Bots page, while the conversation showed the call still running." |
| 0.3.3 | 1691-1699 | Archive and app-marked destructive tools ask. "**You're asked once.** ... a Bot no longer asks you itself first." |
| 0.3.4 | 1536-1541 | After an answer, "a second approval was never shown while the Bot was run again and could reply without it." |
| 1.0.0 | 1161-1165 | Approvals and rules are per account. |
| 1.0.1 | 910-918 | **Reversal.** "Approving every message in a back-and-forth on Slack was tiring, and sending, deleting, sharing and posting offered only Allow once and Deny. Those cards now offer **Allow for this conversation** and **Always allow here** too, and paying and account-setting changes now ask with the same four answers instead of being handed to you." `docs/approvals.md:52-54` adds: "OpenBot opens these by default; closing them is the organization's call." |
| 1.0.1 | 937-942 | Shipped Bots asked too often; they now "ask only when a wrong guess would be hard to undo or only you know the answer". |
| Unreleased | 221-225 | Sibling calls that ran while one waited were reported as not run, so the Bot "did them again: a Google Sheet ended up with each new tab twice". |

---

## 7. For our framework

### Take

1. **Keep grants and approvals as separate layers, checked in a fixed order.** A grant decides whether the agent may use the tool at all; an approval is asked only for a granted call. An approval then can never widen access, and "why was this refused" has one answer per layer.
2. **Move the decision to one gate, with the tool's own declaration as an input.** OpenBot decides from facts about the call: read or write, destructive or not, target, account. A gate is what lets a remembered answer or a rule match a later call; a decision buried in each tool's code cannot be remembered or overridden uniformly.
3. **Classify effect fail-closed.** Anything not positively known to be a read is a write (OLD `policy.ts:129-131`). This fits our default that connector tools ask.
4. **Offer three scopes: once, this thread, always.** OpenBot removed the remembered answers for sensitive actions in 0.3.0 and restored them in 1.0.1 because repeated approval was "tiring". Build the thread scope first; it is cheap to revoke and ends with the thread.
5. **Key a remembered answer narrowly.** Person, agent, tool, effect, target and account. Include the account, since OpenBot had to add it later, and never let an allow given for an ordinary action cover a sensitive one.
6. **One accountable person per run answers.** OpenBot's rule is that only the person whose authority the run carries may answer. For threads with several people this is a clearer default than "anyone the application lets through", because the approval spends that person's accounts.
7. **Treat use of the owner's connector account by someone else as its own permission.** OpenBot models it as an audience per agent and app (owner only, named people, everyone, and outside input separately), checked on every call and judged by what started the first run across hand-offs. Default to owner only. This is the part of OpenBot closest to our installed-instance owner.
8. **Record what started the run, not only who it acts as.** A scheduled run acts as its owner with nobody watching; rules and audit need to tell the two apart.
9. **Resume on the server, exactly once.** Store the request with a status, re-check just before running, run once, and if the outcome is unknown do not repeat it. Mark the interrupt so no client tries to resume it.
10. **Answer every tool call of the step when one waits.** Report what the siblings actually did. OpenBot shipped duplicated writes from getting this wrong.
11. **Write the outcome sentences once, for the model, and separately for people.** The denial sentence says whose decision it was and forbids equivalent retries; a policy refusal reads differently.
12. **Tell the model that the platform asks.** Otherwise the agent asks in words first and the person is asked twice.
13. **Withdraw waiting requests** when a new rule or setting makes them unnecessary, and tell the model why.
14. **An audit table from the start.** Decision, who decided, which rule or scope allowed it, whose credential was used, what started the run. Write the decision before acting and the outcome after.

### Avoid

1. **Recognising sensitive actions by words in tool names and button labels.** OpenBot's docs list what it misses, and three releases fixed false positives and gaps. Prefer declared facts: MCP annotations, the tool author's declaration, and ask-by-default for connector writes.
2. **Shipping "always ask, no remembered answer" as the default.** It was reversed within a few releases. Make it something an administrator can turn on per kind.
3. **Many overlapping switches.** OpenBot has kinds, team rules, personal rules, conversation grants, auto-review, Extra vigilant, task mode, boundaries, capabilities and allowlists, and needed a "What would happen" screen to explain an outcome. Start with grant, one rule shape, and three scopes.
4. **A model as the approver.** Auto-review needs guidance checks, replays and a safety layer in front of it, and it is not deterministic.
5. **A general expression language for rules at the start.** OLD needed neutral values for every field because an unbound name throws and fails closed, plus custom string functions and handling for non-boolean results. OpenBot's own approval rules are four patterns and a behaviour; that is enough.
6. **Showing the request somewhere other than where the call is.** It must appear in the thread at the tool call, and also in a per-person list.
7. **Tools that bypass the gate.** A remote Bot's own tools are outside OpenBot's gate, so it is told to ask by itself. Every tool path in our core, including tools registered from Python, should pass the same gate.
8. **Waiting forever with one possible answerer.** OpenBot states no expiry and no delegate for an approval. With several people in a thread and one accountable person, decide what happens when that person never answers.
