# B-096 – gauges in the panel's status line (2026-12-05)

Since 2026-12-25 the frame's gauges show CPU, RAM and GPU; the subscription limits are in the Agents window.

The author's choice from the mockup (`mockups/b096`): variant B, the status line, a bit taller (92 px).

- Half-circle gauges right-aligned in the status line: CPU (cores), RAM (used / total GB), GPU
  (amdgpu `gpu_busy_percent`), then, behind a separator, Claude Code's subscription limits:
  5H and WEEK with their reset time ("until 19:02", "until Fri 10:00"). ≥ 85 % turns a gauge red.
- Values are sampled once a second only while the panel is open (as the old bars).
- New renderer shape `Canvas::arc` (ring segment with butt ends, SDF kind 7 in quad.frag).
- Subscription limits: Claude Code documents one way to read them, the status line command's
  stdin JSON (`rate_limits.five_hour/seven_day.used_percentage/resets_at`, only for Pro/Max, only
  after the session's first answer, a window may be missing). `luneo claude-statusline` is that
  command: it writes `~/.local/state/luneo/claude-limits.json` (only on change, the time stamp at
  most once a minute) and prints the user's own status line (kept in
  `claude-statusline.json` and run with the same stdin) or "model · folder". luneo never uses the
  subscription's credentials.
- Setup → Desktop → "Show my Claude subscription limits" (action `agents.claude_limits`, undoable)
  puts the command into `~/.claude/settings.json` (`statusLine`) or gives the previous one back.
  serde_json keeps key order now (`preserve_order`), so the settings file isn't re-sorted.
- Without a fresh report (> 30 min) the AI gauges are greyed with "as of 14:02"; a window past its
  reset is left out.
- Switched on for 2026-12-05 (backup `~/.claude/settings.json.luneo-bak-*`); first real values
  arrived within seconds (week 14 %, no 5-hour window reported at that moment).
