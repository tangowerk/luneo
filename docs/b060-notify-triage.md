# Notification triage and digest (B-060, 2026-12-08)

Decision (mockup `mockups/notify-digest`, the author left the choice to Claude): B + C + A.

- **B, always sorted by rules** (`notify/triage.rs`): every notification is *need* (people writing:
  `im.*`/`call.*` categories and messengers; failures in the summary: fail/error/crash/fehler …;
  calendar and alarms; critical), *quiet* (media players, `transfer.*`/`presence.*`/`device.*`/
  `network.*`, low urgency, transient, muted by a rule) or *later* (the rest). No AI per
  notification: instant, private, no cost. Quiet ones get no toast and fold into one line at the
  bottom of the feed ("3 quiet · Firefox, Spotify", click or Enter unfolds; closing the panel folds
  again). The feed lists need → later → quiet, newest first within each.
  Override per app: `[[notify.rule]] app = "Slack" triage = "later"`. Off: `[notify] triage = false`.
- **C, "While you were away"** (`notify/digest.rs`): lock, screensaver or screens off start an
  absence; on unlock / input again, if at least `[notify] digest_after` (default 5, 0 = never) unread
  notifications came, a digest row goes on top of the feed (and toasts): counts by class at once,
  then one or two sentences from the active AI provider (one-shot, no tools: `ai/oneshot.rs`;
  claude-code runs `claude -p --tools "" --no-session-persistence`). Without a provider it stays at
  the counts.
- **A, "Summarize"** next to "Clear all" (with a provider and ≥ 2 notifications), also the action
  `notify.summarize`: the same row over every notification in the feed.

Checks: `luneo --json introspect | jq '[.items[]|{id,t:.notif.triage}], .digest'`.
Guest test: `notify-send -a … -c …` through `scripts/guest.sh run`, an OpenAI-style mock provider
(SSE `data:` lines) on localhost in the guest's `[ai.providers]`, `[idle.ac] saver_after_s = 30`
for the away flow (min 30).
